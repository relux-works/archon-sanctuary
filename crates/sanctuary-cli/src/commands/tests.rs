use super::*;
use crate::{
    bootstrap::driver_args,
    duration::{duration, parse_go_duration},
    first_env_with,
    terminal::{DetachFilter, OutputCoalescer, ScrollModeFilter},
};
use std::time::Instant;
fn argv(words: &[&str]) -> Vec<String> {
    words.iter().map(|s| s.to_string()).collect()
}
fn tmp() -> std::io::Result<tempfile::TempDir> {
    tempfile::Builder::new().prefix("scli-").tempdir_in("/tmp")
}

#[test]
fn go_flags_alias_order_and_boolean_values() -> Result<()> {
    let f = Flags::parse(
        &argv(&[
            "-execution=a",
            "--session",
            "b",
            "-urgent",
            "--auto-supervisor-hook=false",
            "--step=x",
            "-step",
            "y",
        ]),
        "execution session step",
        "urgent auto-supervisor-hook",
    )?;
    assert_eq!(f.string("execution"), "b");
    assert!(f.boolean("urgent", false));
    assert!(!f.boolean("auto-supervisor-hook", true));
    assert_eq!(f.all("step"), &["x", "y"]);
    for args in [
        &["--bad"][..],
        &["---execution=x"],
        &["--execution"],
        &["--urgent=maybe"],
    ] {
        assert!(Flags::parse(&argv(args), "execution", "urgent").is_err());
    }
    assert_eq!(
        Flags::parse(&argv(&["--", "-literal"]), "", "")?.positional,
        vec!["-literal"]
    );
    Ok(())
}
#[test]
fn go_durations_are_exact_and_bounded() -> Result<()> {
    for (input, nanos) in [
        ("0", 0),
        ("500ms", 500_000_000),
        ("1h30m", 5_400_000_000_000),
        ("1m30s", 90_000_000_000),
        (".5s", 500_000_000),
        ("1.s", 1_000_000_000),
        ("1ns", 1),
        ("1us", 1000),
        ("1µs", 1000),
        ("1μs", 1000),
        ("-1s", -1_000_000_000),
        ("+1.5ms", 1_500_000),
        ("9223372036854775807ns", i64::MAX),
        ("-9223372036854775808ns", i64::MIN),
    ] {
        assert_eq!(parse_go_duration(input)?, nanos, "{input}");
    }
    for bad in [
        "",
        "1",
        "1d",
        "1..2s",
        ".s",
        "1m 30s",
        " 1s",
        "NaNs",
        "9223372036854775808ns",
        "1e3s",
    ] {
        assert!(parse_go_duration(bad).is_err(), "{bad}");
    }
    assert!(duration("-1s").is_err());
    assert!(reminder_seconds("500ms").is_err());
    assert_eq!(reminder_seconds("0")?, 0);
    assert_eq!(reminder_seconds("1.5s")?, 1);
    Ok(())
}
#[test]
fn compat_precedence_ignores_empty_values() {
    let values = [
        ("HALIGWARD_SESSION_EXECUTION", "  "),
        ("ARCHON_SESSION_EXECUTION", " old "),
        ("CURATOR_SESSION_EXECUTION", "older"),
    ];
    let lookup = |key: &str| {
        values
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.to_string())
    };
    assert_eq!(first_env_with(EXECUTION_ENV, lookup), "old");
    assert_eq!(
        first_env_with(EXECUTION_ENV, |_| Some("current".into())),
        "current"
    );
    assert_eq!(first_env_with(EXECUTION_ENV, |_| None), "");
    assert_eq!(
        first_env_with(SELF_TOKEN_ENV, |key| key
            .starts_with("CURATOR")
            .then(|| "legacy-token".into())),
        "legacy-token"
    );
}
#[test]
fn request_shapes_defaults_and_subcommands() -> Result<()> {
    let (_, req) = rpc_request("send", &argv(&["--interrupt", "--prompt", "text"]))?;
    assert_eq!(req.op, "enqueue");
    assert!(req.notice.urgent && req.notice.interrupt);
    assert!(req.notice.id.starts_with("msg-"));
    let (_, req) = rpc_request(
        "goal",
        &argv(&[
            "set",
            "-step",
            "one::check::arg",
            "--step=two",
            "--self-token",
            "t",
        ]),
    )?;
    let goal = req.goal.ok_or_else(|| CliError::args("missing goal"))?;
    assert_eq!(goal.steps.len(), 2);
    assert_eq!(goal.steps[0].check_cmd, "check::arg");
    assert_eq!(goal.grace_ms, 500);
    assert_eq!(req.self_token, "t");
    let (_, req) = rpc_request(
        "hooks",
        &argv(&["add", "--notify-socket=/tmp/target", "--repeatable=false"]),
    )?;
    let hook = req.hook.ok_or_else(|| CliError::args("missing hook"))?;
    assert!(hook.once);
    assert_eq!(hook.target_socket, "/tmp/target");
    assert_eq!(
        hook.events.as_slice(),
        &["intervention_needed", "goal_stalled", "goal_completed"]
    );
    for command in ["goal", "hooks", "reminders", "model"] {
        assert!(rpc_request(command, &argv(&["nonsense"])).is_err());
    }
    for duration in ["500ms", "-1s"] {
        assert!(rpc_request("reminders", &argv(&["add", "--every", duration])).is_err());
    }
    assert!(rpc_request("status", &argv(&["--urgent"])).is_err());
    assert!(rpc_request("goal", &argv(&["status", "--objective=x"])).is_err());
    assert_eq!(
        rpc_request("goal", &argv(&["complete"]))?.1.op,
        "goal.advance"
    );
    assert!(rpc_request("switch-mode", &argv(&["--mode=bad"])).is_err());
    assert_eq!(
        rpc_request(
            "switch-mode",
            &argv(&["--mode=interactive", "--interactive-backend=native"])
        )?
        .1
        .interactive_backend,
        "native"
    );
    assert_eq!(
        rpc_request("hold", &argv(&["--execution=demo"]))?.1.op,
        "hold"
    );
    assert_eq!(
        rpc_request("release", &argv(&["--execution=demo"]))?.1.op,
        "release"
    );
    assert!(rpc_request("hold", &argv(&["--urgent"])).is_err());
    Ok(())
}
#[test]
fn features_round_trip_and_private_config() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tmp()?;
    let h = tmp.path().to_string_lossy();
    let flags = |parts: &[&str]| {
        let mut a = argv(parts);
        a.extend(argv(&["--home", &h]));
        Flags::parse(&a, "home", "")
    };
    assert_eq!(
        features("list", &flags(&[])?)?["features"]["interactive_backend"],
        "native"
    );
    assert_eq!(
        features("set", &flags(&["interactive_backend", "tmux"])?)?["value"],
        "tmux"
    );
    assert_eq!(
        features("get", &flags(&["interactive_backend"])?)?["value"],
        "tmux"
    );
    assert_eq!(
        features("set", &flags(&["wake_hooks", "false"])?)?["value"],
        false
    );
    assert!(features("set", &flags(&["interactive_backend", "bogus"])?).is_err());
    assert!(
        flags(&["interactive_scrollback_lines", "-1"])
            .and_then(|f| features("set", &f))
            .is_err()
    );
    assert!(features("get", &flags(&["missing"])?).is_err());
    assert_eq!(
        std::fs::metadata(tmp.path().join("config.json"))?
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    Ok(())
}
#[test]
fn wait_contract_and_doctor_findings() -> Result<()> {
    let state = State {
        execution: "x".into(),
        ..Default::default()
    };
    let (exit, text) = wait_output(
        WaitResult::Timeout {
            state: state.clone(),
        },
        "json",
    )?;
    assert_eq!(exit, 124);
    assert_eq!(serde_json::from_str::<Value>(&text)?["items"], json!([]));
    let (exit, text) = wait_output(
        WaitResult::Delivered {
            state: state.clone(),
            delivery: WaitDelivery {
                delivery_id: "d".into(),
                items: vec![InteractiveQueueItem {
                    prompt: "notice".into(),
                    urgent: true,
                    source: "goal".into(),
                    ..Default::default()
                }]
                .into(),
                combined: "notice".into(),
            },
        },
        "text",
    )?;
    assert_eq!(exit, 0);
    assert_eq!(text, "[URGENT] [goal] notice\n");
    assert_eq!(
        wait_output(WaitResult::Timeout { state }, "bad")
            .err()
            .map(|e| e.exit),
        Some(2)
    );
    assert_eq!(
        CliError::from(transport::TransportError::coded("host_unavailable", "test")).exit,
        1
    );
    assert_eq!(doctor_exit(&DoctorReport::default(), true), 0);
    let report = DoctorReport {
        warn_count: 1,
        ..Default::default()
    };
    assert_eq!(doctor_exit(&report, false), 0);
    assert_eq!(doctor_exit(&report, true), 1);
    assert_eq!(
        doctor_exit(
            &DoctorReport {
                error_count: 1,
                ..Default::default()
            },
            false
        ),
        1
    );
    Ok(())
}
#[test]
fn guide_and_inspect_include_delivery_and_backend_contracts() {
    let text = render_guide(None, "seat");
    for s in [
        "seat",
        "Tier 1",
        "Tier 2",
        "--urgent",
        "--interrupt",
        "wait",
        "native",
    ] {
        assert!(text.contains(s), "{s}");
    }
    let view = inspection(
        &Response {
            code: "ok".into(),
            state: State {
                execution: "seat".into(),
                ..Default::default()
            },
            ..Default::default()
        },
        &store::default_global_config().features,
    );
    for key in [
        "code",
        "execution",
        "mode",
        "interactive_backend",
        "interactive_scrollback_lines",
        "interactive_scroll_mode",
        "interactive_detach_key",
        "tmux_session",
        "native_session",
        "access_mode",
        "runner_pid",
        "wait_subscribers",
        "pending_interactive_count",
        "frozen",
        "features",
        "state",
    ] {
        assert!(view.get(key).is_some(), "{key}");
    }
}
#[test]
fn rules_builder_preserves_full_schema() -> Result<()> {
    let f = Flags::parse(
        &argv(&[
            "--id=r",
            "--match=error.*",
            "--action=keys",
            "--payload=Enter",
            "--notify-supervisor",
            "--match-when-modal",
            "--suggested-action=review",
        ]),
        "id match action payload suggested-action",
        "notify-supervisor match-when-modal",
    )?;
    let r = rule_from_flags(&f)?;
    assert_eq!(
        (r.harness.as_str(), r.cooldown_ms, r.max_retries),
        ("*", 5000, 3)
    );
    assert!(r.notify_supervisor && r.match_when_modal);
    assert_eq!(r.suggested_action, "review");
    assert!(rule_from_flags(&Flags::default()).is_err());
    Ok(())
}
#[tokio::test]
async fn list_and_cli_errors_are_isolated() -> Result<()> {
    let tmp = tmp()?;
    let h = tmp.path().to_string_lossy();
    assert_eq!(
        run(&argv(&[
            "list",
            "--home",
            &h,
            "--active",
            "--timeout=500ms"
        ]))
        .await?,
        0
    );
    assert_eq!(
        run(&argv(&["doctor", "--home", &h, "--timeout=-1s"]))
            .await
            .err()
            .map(|e| e.exit),
        Some(2)
    );
    assert_eq!(
        run(&argv(&[
            "wait",
            "--home",
            &h,
            "--execution=x",
            "--format=bad"
        ]))
        .await
        .err()
        .map(|e| e.exit),
        Some(2)
    );
    // Invalid args are checked before any attempt to use transport.
    assert_eq!(
        run(&argv(&[
            "reminders",
            "add",
            "--home",
            &h,
            "--execution=x",
            "--after=500ms"
        ]))
        .await
        .err()
        .map(|e| e.exit),
        Some(2)
    );
    Ok(())
}
#[test]
fn host_flags_and_provider_bridge() -> Result<()> {
    let tmp = tmp()?;
    let h = tmp.path().to_string_lossy();
    let f = host::flags(&argv(&[
        "-home",
        &h,
        "-execution=x",
        "--adapter=json-fixture",
        "--auto-supervisor-hook=false",
        "--socket-mode=0660",
        "--socket-group=staff",
        "--mode=interactive",
        "--cmd=cat",
        "--runtime-provider=/tmp/mock",
    ]))?;
    let cfg = host::config("start", &f, None)?;
    assert!(!cfg.auto_supervisor_hook);
    assert_eq!(cfg.input_state, Some(WireInputState::Idle));
    assert_eq!(cfg.socket_acl.socket_mode, 0o660);
    assert!(cfg.spawn_runner);
    assert!(
        host::config(
            "start",
            &host::flags(&argv(&[
                "--home",
                &h,
                "--execution=x",
                "--adapter=json-fixture",
                "--socket-mode=0660"
            ]))?,
            None
        )
        .is_err()
    );
    let out = driver_args(
        &argv(&[
            "driver",
            "--driver",
            "codex",
            "--config",
            r#"{"Workspace":"/tmp"}"#,
        ]),
        "1.2",
        "yolo",
    )?;
    let cfg: Value = serde_json::from_str(&out[4])?;
    assert_eq!(cfg["NativeRelease"], "1.2");
    assert_eq!(cfg["Workspace"], "/tmp");
    assert_eq!(&out[5..], &["--permission-policy", "yolo"]);
    Ok(())
}
#[test]
fn scroll_filter_handles_every_chunk_boundary_and_mixed_modes() {
    let input=b"hi\x1b[?1049;25;1000hthere\x1b[?47l\x1b[?1002;1003;1005;1006;1007;1015;1016l\x1b[31mred\x1b[?2004h\x1b[?2026hframe\x1b[?2026l";
    let want = b"hi\x1b[?25hthere\x1b[31mred\x1b[?2004h\x1b[?2026hframe\x1b[?2026l";
    for split in 0..=input.len() {
        let mut filter = ScrollModeFilter::new(WireScrollMode::Native);
        let mut out = filter.filter(&input[..split]);
        out.extend(filter.filter(&input[split..]));
        out.extend(filter.flush());
        assert_eq!(out, want, "split={split}");
    }
    let mut pass = ScrollModeFilter::new(WireScrollMode::Passthrough);
    assert_eq!(pass.filter(input), input);
    let mut f = ScrollModeFilter::new(WireScrollMode::Native);
    let title = b"\x1b]title \x1b[?1049h\x07";
    assert_eq!(f.filter(title), title);
}
#[test]
fn detach_cross_chunk_prefix_literal_and_disable() -> Result<()> {
    let mut f = DetachFilter::new("ctrl-] d")?;
    assert_eq!(f.filter(b"a\x1d"), (b"a".to_vec(), false));
    assert_eq!(f.filter(b"\x1d"), (vec![0x1d], false));
    assert_eq!(f.filter(b"\x1dx"), (b"\x1dx".to_vec(), false));
    assert_eq!(f.filter(b"\x1ddignored"), (vec![], true));
    assert_eq!(
        DetachFilter::new("none")?.filter(b"\x1dd"),
        (b"\x1dd".to_vec(), false)
    );
    assert_eq!(
        DetachFilter::new("ctrl-p ctrl-q")?.filter(b"\x10\x11"),
        (vec![], true)
    );
    for invalid in ["x", "ctrl-! d", "ctrl-a d extra"] {
        assert!(DetachFilter::new(invalid).is_err());
    }
    Ok(())
}
#[test]
fn coalescer_atomic_dec2026_deadline_and_burst() {
    let t = Instant::now();
    let mut c = OutputCoalescer::default();
    assert_eq!(c.push(b"key", t), b"key");
    assert!(c.push(b"a", t).is_empty());
    assert!(c.push(b"b", t).is_empty());
    assert_eq!(c.tick(t + Duration::from_millis(16)), b"ab");
    let t = t + Duration::from_secs(1);
    let frame = b"\x1b[?2026hdraw\x1b[?2026l";
    for split in 1..frame.len() {
        let mut c = OutputCoalescer::default();
        assert!(c.push(&frame[..split], t).is_empty());
        assert_eq!(c.push(&frame[split..], t), frame);
    }
    let mut c = OutputCoalescer::default();
    assert!(c.push(b"\x1b[?2026hnever ends", t).is_empty());
    assert!(c.tick(t + Duration::from_millis(47)).is_empty());
    assert_eq!(
        c.tick(t + Duration::from_millis(48)),
        b"\x1b[?2026hnever ends"
    );
    let mut c = OutputCoalescer::default();
    let mut large = b"\x1b[?2026h".to_vec();
    large.resize(256 * 1024, b'x');
    assert_eq!(c.push(&large, t), large);
}

#[test]
fn wait_separates_io_timeout_from_wait_deadline() -> Result<()> {
    let home = tempfile::Builder::new().prefix("scli-w-").tempdir_in("/tmp")?;
    let home_str = home.path().to_str().ok_or_else(|| CliError::args("utf8"))?;
    let args = |extra: &[&str]| -> Vec<String> {
        let mut out = vec![
            "--execution".to_owned(),
            "demo".to_owned(),
            "--home".to_owned(),
            home_str.to_owned(),
        ];
        out.extend(extra.iter().map(|s| (*s).to_owned()));
        out
    };
    let f_default = Flags::parse(&args(&[]), "home execution session socket timeout format", "")?;
    let (c_default, d_default) = wait_client_and_deadline(&f_default)?;
    assert_eq!(d_default, Duration::ZERO);
    assert_eq!(c_default.timeout(), Duration::from_secs(5));

    let f_short = Flags::parse(
        &args(&["--timeout", "50ms"]),
        "home execution session socket timeout format",
        "",
    )?;
    let (c_short, d_short) = wait_client_and_deadline(&f_short)?;
    assert_eq!(d_short, Duration::from_millis(50));
    assert_eq!(c_short.timeout(), Duration::from_secs(5));
    Ok(())
}
