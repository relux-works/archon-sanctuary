//! Fleet operations: list, doctor, up (dry-run), runtime-provider/v1.

mod common;
use common::*;
use sanctuary_transport::{DoctorOptions, UpOptions, list_sessions, run_doctor, run_up, runtime_provider_call};
use std::{os::unix::fs::PermissionsExt, time::Duration};

// Claim: list reports every session with state and marks only live hosts as
// alive; `active_only` filters out the stopped one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn list_sessions_reports_liveness() -> TestResult {
    let home = tmp_home()?;
    let live = start(cfg(home.path(), "alive")?).await?;
    let gone = start(cfg(home.path(), "gone")?).await?;
    stop(gone).await?;
    let all = list_sessions(home.path(), false, Duration::from_secs(2)).await?;
    assert_eq!(all.len(), 2);
    assert!(all.iter().any(|s| s.execution == "alive" && s.host_alive));
    assert!(all.iter().any(|s| s.execution == "gone" && !s.host_alive));
    let active = list_sessions(home.path(), true, Duration::from_secs(2)).await?;
    assert_eq!(active.iter().map(|s| s.execution.as_str()).collect::<Vec<_>>(), vec!["alive"]);
    stop(live).await?;
    Ok(())
}

// Claim: doctor flags a stale socket, corrupt state.json, a broken symlink
// and a WakeHook without a target, reports unhealthy, and reports zero
// findings for the healthy live session (control).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn doctor_findings() -> TestResult {
    let home = tmp_home()?;
    let live = start(cfg(home.path(), "healthy")?).await?;
    let stale = start(cfg(home.path(), "stale")?).await?;
    let h = sanctuary_wire::WakeHook { id: "lost".to_owned(), events: sanctuary_wire::GoSlice::from(vec!["goal_stalled".to_owned()]), target_execution: "nobody".to_owned(), ..Default::default() };
    assert_eq!(call(&stale.cfg, "hook.add", |r| r.hook = Some(h)).await?.code, "ok");
    let stale_sock = stale.cfg.host_socket.clone();
    stop(stale).await?;
    drop(std::os::unix::net::UnixListener::bind(&stale_sock)?);
    let corrupt = home.path().join("sessions").join("corrupt");
    std::fs::create_dir_all(&corrupt)?;
    std::fs::set_permissions(&corrupt, std::fs::Permissions::from_mode(0o700))?;
    std::fs::write(corrupt.join("state.json"), "{not json")?;
    std::os::unix::fs::symlink(home.path().join("missing-target"), corrupt.join("dangling"))?;
    let report = run_doctor(DoctorOptions {
        home_dir: home.path().to_path_buf(),
        execution: None,
        active_only: false,
        check_clis: false,
        timeout: Duration::from_secs(2),
        runtime_provider: None,
    })
    .await?;
    let codes: Vec<(&str, &str)> = report.findings.iter().map(|f| (f.code.as_str(), f.execution.as_str())).collect();
    assert!(codes.contains(&("stale_host_socket", "stale")), "{codes:?}");
    assert!(codes.contains(&("wakehook_missing_target", "stale")), "{codes:?}");
    assert!(codes.contains(&("corrupt_state_json", "corrupt")), "{codes:?}");
    assert!(codes.contains(&("broken_symlink", "corrupt")), "{codes:?}");
    assert!(!report.healthy);
    let healthy = report.sessions.iter().find(|s| s.execution == "healthy").ok_or("missing session")?;
    assert!(healthy.host_alive);
    assert_eq!(healthy.finding_count, 0);
    stop(live).await?;
    Ok(())
}

fn up(home: &std::path::Path) -> UpOptions {
    UpOptions {
        home_dir: home.to_path_buf(),
        seats: Vec::new(),
        all: false,
        tag: None,
        backend: None,
        restart: false,
        dry_run: true,
        timeout: Duration::from_millis(300),
        runtime_provider: Some("fixture-provider".to_owned()),
    }
}

// Claim: `up --dry-run` plans argv (no shell string from launch.json) for
// matching seats, honours `--tag`, rejects ambiguous selectors and reports a
// seat/directory mismatch as an error instead of starting it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn up_dry_run_plans_seats() -> TestResult {
    let home = tmp_home()?;
    for (dir, seat, tag) in [("alpha", "alpha", "core"), ("beta", "beta", "edge"), ("gamma", "not-gamma", "core")] {
        let d = home.path().join("sessions").join(dir);
        std::fs::create_dir_all(&d)?;
        std::fs::write(d.join("launch.json"), serde_json::json!({"version": "1", "seat": seat, "harness": "codex", "tags": [tag]}).to_string())?;
    }
    let mut ambiguous = up(home.path());
    ambiguous.all = true;
    ambiguous.seats = vec!["alpha".to_owned()];
    assert_eq!(run_up(ambiguous).await.err().map(|e| e.code().to_owned()).as_deref(), Some("invalid_request"));
    let mut tagged = up(home.path());
    tagged.tag = Some("core".to_owned());
    let plan = run_up(tagged).await?;
    let alpha = plan.iter().find(|r| r.seat == "alpha").ok_or("alpha not planned")?;
    assert_eq!(alpha.action, "dry_run");
    assert!(alpha.message.contains("--execution alpha") && alpha.message.contains(" up alpha --once"));
    assert!(plan.iter().all(|r| r.seat != "beta"));
    assert!(plan.iter().any(|r| r.seat == "gamma" && !r.ok && r.code == "invalid_seat_launch_spec"));
    Ok(())
}

// Claim: runtime-provider/v1 accepts a JSON response, refuses one above
// 256 KiB, maps a non-zero exit to `runtime_provider_failed` and a missing
// binary to `runtime_provider_unavailable`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn runtime_provider_bounds() -> TestResult {
    let home = tmp_home()?;
    let script = |name: &str, body: &str| -> Res<String> {
        let p = home.path().join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n"))?;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700))?;
        Ok(p.display().to_string())
    };
    let ok = script("ok.sh", "printf '{\"schema\":\"runtime-provider/v1\",\"ok\":true}'")?;
    let big = script("big.sh", "head -c 300000 /dev/zero | tr '\\000' 'a'")?;
    let bad = script("bad.sh", "exit 4")?;
    let t = Duration::from_secs(10);
    let v = runtime_provider_call(&ok, &["drift".to_owned()], t).await?;
    assert_eq!(v["ok"], serde_json::json!(true));
    assert_eq!(runtime_provider_call(&big, &[], t).await.err().map(|e| e.code().to_owned()).as_deref(), Some("runtime_provider_invalid_response"));
    assert_eq!(runtime_provider_call(&bad, &[], t).await.err().map(|e| e.code().to_owned()).as_deref(), Some("runtime_provider_failed"));
    let missing = home.path().join("nope").display().to_string();
    assert_eq!(runtime_provider_call(&missing, &[], t).await.err().map(|e| e.code().to_owned()).as_deref(), Some("runtime_provider_unavailable"));
    Ok(())
}
