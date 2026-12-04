use crate::{
    CliError, EXECUTION_ENV, Result,
    args::Flags,
    commands::{emit, enum_flag, home, provider},
    first_env,
    terminal::DetachFilter,
};
use sanctuary_store as store;
use sanctuary_transport::{self as transport, DetachConfig, HostConfig, SocketAcl};
use sanctuary_wire::*;
use std::{
    io::{IsTerminal, Read},
    path::{Path, PathBuf},
    time::Duration,
};

pub(crate) fn flags(args: &[String]) -> Result<Flags> {
    let flags = Flags::parse(
        args,
        "home socket socket-group socket-mode runner state execution session supervisor supervisor-socket adapter mode interactive-backend scrollback-lines scroll-mode detach-key cmd tmux-session runner-pid access listen unstuck-config notice-mode codex-policy input-state vendor model reasoning io-timeout native-release workspace poll-interval plan stop-signal runtime-provider",
        "auto-supervisor-hook detach fresh __detached-child",
    )?;
    flags.no_positionals()?;
    Ok(flags)
}
pub(crate) fn config(command: &str, f: &Flags, plan: Option<RunnerPlan>) -> Result<HostConfig> {
    let execution = f.string("execution");
    if execution.is_empty() {
        return Err(CliError::args("invalid_execution"));
    }
    let home = home(f);
    let paths = store::resolve_session_paths(
        Some(&home),
        &execution,
        f.get("state").map(Path::new),
        f.get("runner").map(Path::new),
        f.get("socket").map(Path::new),
    )?;
    store::validate_socket_path(&paths.host_socket).map_err(|e| CliError::args(e.to_string()))?;
    store::validate_socket_path(&paths.runner_socket).map_err(|e| CliError::args(e.to_string()))?;
    let global = store::load_global_config(&home)?;
    let mode = enum_flag::<WireMode>(f.value("mode", "headless"), "unsupported_mode")?;
    let backend = if let Some(raw) = f.optional("interactive-backend") {
        enum_flag(&raw, "unsupported_interactive_backend")?
    } else if f.optional("tmux-session").is_some() {
        WireInteractiveBackend::Tmux
    } else {
        global.features.interactive_backend.unwrap_or_default()
    };
    let adapter = f.optional("adapter").unwrap_or_else(|| {
        if mode == WireMode::Interactive
            && backend == WireInteractiveBackend::Native
            && f.optional("cmd").is_some()
        {
            "json-fixture".into()
        } else {
            String::new()
        }
    });
    if ![
        "json-fixture",
        "line-fixture",
        "codex",
        "claude",
        "claude-stream-json",
    ]
    .contains(&adapter.as_str())
    {
        return Err(CliError::args("unsupported_adapter"));
    }
    let notice_mode = f.value("notice-mode", "synthetic");
    if !["synthetic", "work-reference"].contains(&notice_mode)
        || notice_mode == "work-reference" && adapter != "codex"
    {
        return Err(CliError::args("unsupported_notice_mode"));
    }
    if notice_mode == "work-reference" && f.value("codex-policy", "") != "yolo"
        || notice_mode != "work-reference" && f.optional("codex-policy").is_some()
    {
        return Err(CliError::args("unsupported_codex_policy"));
    }
    let protocol = !matches!(adapter.as_str(), "json-fixture" | "line-fixture");
    if protocol && f.optional("input-state").is_some() {
        return Err(CliError::args("synthetic_input_state_not_allowed"));
    }
    if !protocol && f.optional("native-release").is_some() {
        return Err(CliError::args("native_release_requires_protocol_adapter"));
    }
    let input_state = f
        .optional("input-state")
        .map(|s| enum_flag::<WireInputState>(&s, "invalid_input_state"))
        .transpose()?
        .or(if protocol {
            None
        } else {
            Some(WireInputState::Idle)
        });
    let socket_mode = u32::from_str_radix(f.value("socket-mode", "0600"), 8)
        .map_err(|_| CliError::args("invalid_socket_mode"))?;
    if ![0o600, 0o660].contains(&socket_mode) {
        return Err(CliError::args("invalid_socket_mode"));
    }
    let socket_group = f.optional("socket-group");
    if socket_mode == 0o660 && socket_group.is_none() {
        return Err(CliError::args("socket_group_required"));
    }
    let scrollback_lines = match f.number("scrollback-lines", 0)? {
        0 => global.features.interactive_scrollback_lines,
        n => n,
    };
    if !(100..=500_000).contains(&scrollback_lines) {
        return Err(CliError::args("unsupported_interactive_scrollback_lines"));
    }
    let scroll_mode = f
        .optional("scroll-mode")
        .map(|s| enum_flag(&s, "unsupported_interactive_scroll_mode"))
        .transpose()?
        .or(global.features.interactive_scroll_mode)
        .unwrap_or_default();
    let detach_key = f
        .value("detach-key", &global.features.interactive_detach_key)
        .to_owned();
    DetachFilter::new(&detach_key)?;
    let access_mode = f
        .optional("access")
        .map(|s| enum_flag(&s, "unsupported_access_mode"))
        .transpose()?
        .unwrap_or(global.default_access);
    if sanctuary_core::access_rank(access_mode.into())
        > sanctuary_core::access_rank(global.max_access.into())
    {
        return Err(CliError::args("access_exceeds_global_ceiling"));
    }
    let runner_pid = f.number("runner-pid", 0)?;
    if runner_pid < 0 {
        return Err(CliError::args("invalid_runner_pid"));
    }
    let io_timeout = f.duration("io-timeout", "2s")?;
    let poll_interval = f.duration("poll-interval", "25ms")?;
    if io_timeout.is_zero() || io_timeout > Duration::from_secs(60) || poll_interval.is_zero() {
        return Err(CliError::args("invalid_timeout"));
    }
    let stop_signal = f.value("stop-signal", "term");
    if !["none", "term"].contains(&stop_signal) {
        return Err(CliError::args("invalid_stop_signal"));
    }
    let workspace = f
        .optional("workspace")
        .map(PathBuf::from)
        .map_or_else(std::env::current_dir, Ok)?;
    if !workspace.is_absolute() {
        return Err(CliError::args("invalid_workspace"));
    }
    let selection = Selection {
        vendor: f.value("vendor", "default").into(),
        model: f.value("model", "default").into(),
        reasoning: f.value("reasoning", "default").into(),
    };
    validate_selection(&selection).map_err(|e| CliError::args(e.to_string()))?;
    let supervisor = f
        .get("supervisor")
        .map(str::to_owned)
        .unwrap_or_else(|| first_env(EXECUTION_ENV));
    let runtime_provider = if needs_provider_bridge(f) {
        Some(std::env::current_exe()?.to_string_lossy().into_owned())
    } else {
        provider(f)
    };
    Ok(HostConfig {
        execution,
        home_dir: home,
        state_dir: paths.state_dir,
        host_socket: paths.host_socket,
        runner_socket: paths.runner_socket,
        socket_acl: SocketAcl {
            socket_mode,
            socket_group,
        },
        adapter,
        mode,
        interactive_backend: backend,
        scrollback_lines,
        scroll_mode,
        detach_key,
        cmd: f.optional("cmd"),
        tmux_session: f.optional("tmux-session"),
        runner_pid: (runner_pid > 0).then_some(runner_pid),
        access_mode,
        tls_listen: f.optional("listen"),
        unstuck_config: f.optional("unstuck-config").map(PathBuf::from),
        notice_mode: notice_mode.into(),
        selection,
        input_state,
        io_timeout,
        poll_interval,
        stop_signal: stop_signal.into(),
        workspace,
        supervisor: (!supervisor.is_empty()).then_some(supervisor),
        supervisor_socket: f.optional("supervisor-socket").map(PathBuf::from),
        auto_supervisor_hook: f.boolean("auto-supervisor-hook", true),
        fresh: f.boolean("fresh", false),
        plan,
        spawn_runner: command == "start",
        runtime_provider,
    })
}
pub(crate) fn needs_provider_bridge(f: &Flags) -> bool {
    f.optional("native-release").is_some() || f.optional("codex-policy").is_some()
}
fn read_plan(f: &Flags, cfg: &HostConfig) -> Result<(Option<RunnerPlan>, Option<Vec<u8>>)> {
    if !cfg.spawn_runner {
        return Ok((None, None));
    }
    if f.optional("plan").is_none()
        && cfg.mode == WireMode::Interactive
        && cfg.interactive_backend == WireInteractiveBackend::Native
        && cfg.cmd.is_some()
    {
        // Keep the control runner alive independently of the native PTY,
        // matching Go's useNopRunner path. No stdin read is needed here.
        return Ok((
            Some(RunnerPlan {
                binary: std::env::current_exe()?.to_string_lossy().into_owned(),
                args: vec!["__nop-runner".into()].into(),
                cwd: cfg.workspace.to_string_lossy().into_owned(),
                env: Vec::<String>::new().into(),
            }),
            None,
        ));
    }
    let input: Box<dyn Read> = if let Some(path) = f.optional("plan") {
        Box::new(std::fs::File::open(path)?)
    } else {
        if std::io::stdin().is_terminal() {
            return Err(CliError::args(
                "invalid_fixture_plan: --plan or piped JSON required",
            ));
        }
        Box::new(std::io::stdin())
    };
    let mut raw = Vec::new();
    input
        .take(MAX_FRAME_BYTES as u64 + 1)
        .read_to_end(&mut raw)?;
    if raw.len() > MAX_FRAME_BYTES {
        return Err(CliError::args("frame_too_large"));
    }
    let plan: RunnerPlan =
        serde_json::from_slice(&raw).map_err(|_| CliError::args("invalid_fixture_plan"))?;
    if plan.binary.is_empty() || !Path::new(&plan.cwd).is_absolute() {
        return Err(CliError::args("invalid_fixture_plan"));
    }
    let stdin_plan = (!f.has("plan")).then_some(raw);
    Ok((Some(plan), stdin_plan))
}
pub(crate) async fn run(command: &str, args: &[String]) -> Result<u8> {
    let f = flags(args)?;
    let detached_child = f.boolean("__detached-child", false);
    if detached_child {
        transport::prepare_detached_child_process()?;
    }
    if command == "serve"
        && f.string("execution").is_empty()
        && f.string("socket").is_empty()
        && f.string("state").is_empty()
    {
        let home = home(&f);
        if let Some(access) = f.optional("access") {
            let mut cfg = store::load_global_config(&home)?;
            cfg.default_access = enum_flag(&access, "unsupported_access_mode")?;
            store::save_global_config(&home, &cfg)?;
        }
        transport::run_supervise_daemon(home, Duration::from_millis(500)).await?;
        return Ok(0);
    }
    let mut cfg = config(command, &f, None)?;
    let (plan, stdin_plan) = read_plan(&f, &cfg)?;
    cfg.plan = plan;
    if f.boolean("detach", false) && !detached_child {
        let mut child_args = vec![command.to_owned()];
        child_args.extend_from_slice(args);
        child_args.push("--__detached-child=true".into());
        let receipt = transport::spawn_detached(DetachConfig {
            exe: std::env::current_exe()?,
            args: child_args,
            socket_path: cfg.host_socket.clone(),
            log_path: cfg.state_dir.join("host.log"),
            stdin_plan,
            ready_timeout: Duration::from_secs(5),
            extra_env: Vec::new(),
        })
        .await?;
        if receipt.status.code != "ok" {
            return Err(CliError::runtime(format!(
                "daemon_start_failed: {}",
                receipt.status.code
            )));
        }
        emit(
            &serde_json::json!({"code":"ok","detached":true,"execution":cfg.execution,"host_pid":receipt.host_pid,"interactive_backend":cfg.interactive_backend,"socket":receipt.socket}),
        )?;
    } else {
        let _bridge = if needs_provider_bridge(&f) {
            let (dir, path) = crate::bootstrap::provider_bridge(&f)?;
            cfg.runtime_provider = Some(path);
            Some(dir)
        } else {
            None
        };
        transport::run_host(cfg).await?;
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_command_uses_nop_plan_without_reading_stdin() -> Result<()> {
        let home = tempfile::Builder::new()
            .prefix("scli-")
            .tempdir_in("/tmp")?;
        let args = vec![
            "--home".into(),
            home.path().to_string_lossy().into_owned(),
            "--execution=native".into(),
            "--mode=interactive".into(),
            "--cmd=/bin/cat".into(),
        ];
        let flags = flags(&args)?;
        let cfg = config("start", &flags, None)?;
        let (plan, stdin_plan) = read_plan(&flags, &cfg)?;
        let plan = plan.ok_or_else(|| CliError::runtime("missing native control plan"))?;
        assert_eq!(plan.args.as_slice(), &["__nop-runner"]);
        assert_eq!(plan.cwd, cfg.workspace.to_string_lossy());
        assert!(stdin_plan.is_none());
        Ok(())
    }
}
