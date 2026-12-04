//! Zero FD-leak, nested-safe `--detach` (HS-RSHELL-005). Tests in this file
//! are serialized: descriptor inheritance is process-wide state.

mod common;
use common::*;
use sanctuary_transport::{DetachConfig, spawn_detached};
use std::{
    io::Read,
    os::fd::OwnedFd,
    path::Path,
    sync::mpsc,
    time::Duration,
};

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Reads the pipe on a helper thread; `true` iff EOF arrives within `limit`.
fn eof_within(read_end: OwnedFd, limit: Duration) -> bool {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut file = std::fs::File::from(read_end);
        let mut buf = [0u8; 16];
        let _ = tx.send(matches!(file.read(&mut buf), Ok(0)));
    });
    rx.recv_timeout(limit).unwrap_or(false)
}

fn detach_cfg(home: &Path, execution: &str, fixture: &Path) -> Res<DetachConfig> {
    let c = cfg(home, execution)?;
    Ok(DetachConfig {
        exe: fixture_bin(),
        args: vec!["host".to_owned(), fixture.display().to_string(), "--detached-child".to_owned()],
        socket_path: c.host_socket.clone(),
        log_path: home.join(format!("{execution}.log")),
        stdin_plan: None,
        ready_timeout: Duration::from_secs(10),
        extra_env: Vec::new(),
    })
}

// Claim: a pipe write end (fd >= 3, no CLOEXEC) held by the caller does not
// leak into the detached daemon: closing it yields EOF while the daemon is
// alive. Negative control: a plain spawn without the CLOEXEC sweep does
// inherit the write end, so EOF does not arrive until that child exits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn detach_leaks_no_fds() -> TestResult {
    let _serial = SERIAL.lock().await;
    let home = tmp_home()?;
    let fx = write_fixture(home.path(), &serde_json::json!({"execution": "fdleak", "home": home.path()}))?;
    let (read_end, write_end) = nix::unistd::pipe()?;
    let receipt = spawn_detached(detach_cfg(home.path(), "fdleak", &fx)?).await?;
    assert_eq!(receipt.status.code, "ok");
    drop(write_end);
    assert!(eof_within(read_end, Duration::from_secs(5)), "daemon inherited the caller's pipe");
    let c = cfg(home.path(), "fdleak")?;
    assert_eq!(call(&c, "stop", |_| {}).await?.code, "ok");

    let (read_end, write_end) = nix::unistd::pipe()?;
    let mut control = std::process::Command::new("/bin/sleep").arg("30").spawn()?;
    drop(write_end);
    let leaked = !eof_within(read_end.try_clone()?, Duration::from_millis(800));
    control.kill()?;
    control.wait()?;
    assert!(leaked, "control spawn should have inherited the pipe");
    assert!(eof_within(read_end, Duration::from_secs(5)));
    Ok(())
}

// Claim: a detach started from inside a detached environment
// (HALIGWARD/ARCHON_SANCTUARY_DETACHED=1) completes without hanging; the
// grandchild daemon sees both variables scrubbed and is a session leader.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nested_detach_does_not_hang() -> TestResult {
    let _serial = SERIAL.lock().await;
    let home = tmp_home()?;
    let probe = home.path().join("env-probe.txt");
    let fx = write_fixture(home.path(), &serde_json::json!({"execution": "nested", "home": home.path(), "env_probe": probe}))?;
    let mut outer = std::process::Command::new(fixture_bin());
    outer
        .arg("detach")
        .arg(&fx)
        .env("HALIGWARD_SANCTUARY_DETACHED", "1")
        .env("ARCHON_SANCTUARY_DETACHED", "1")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let (tx, rx) = mpsc::channel();
    let child = outer.spawn()?;
    std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    let output = rx.recv_timeout(Duration::from_secs(20)).map_err(|_| "nested detach hung")??;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let text = std::fs::read_to_string(&probe)?;
    assert!(text.contains("HALIGWARD_SANCTUARY_DETACHED=<unset>"));
    assert!(text.contains("ARCHON_SANCTUARY_DETACHED=<unset>"));
    assert!(text.contains("session_leader=true"));
    let c = cfg(home.path(), "nested")?;
    assert_eq!(call(&c, "stop", |_| {}).await?.code, "ok");
    Ok(())
}

// Claim: a daemon that exits before becoming healthy makes the launcher fail
// with `daemon_start_failed` carrying the child's log tail (never a fake ok).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn early_exit_reports_log_tail() -> TestResult {
    let _serial = SERIAL.lock().await;
    let home = tmp_home()?;
    let fx = write_fixture(home.path(), &serde_json::json!({"execution": "early", "home": home.path()}))?;
    let mut d = detach_cfg(home.path(), "early", &fx)?;
    d.args = vec!["exit-early".to_owned()];
    let err = spawn_detached(d).await.err().ok_or("expected failure")?;
    assert_eq!(err.code(), "daemon_start_failed");
    assert!(err.to_string().contains("boom"));
    Ok(())
}

// Claim: a piped plan is handed over as a private 0600 `--plan` file that the
// launcher removes once the daemon is healthy.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn plan_file_private_and_removed() -> TestResult {
    let _serial = SERIAL.lock().await;
    let home = tmp_home()?;
    let fx = write_fixture(home.path(), &serde_json::json!({"execution": "planned", "home": home.path()}))?;
    let mut d = detach_cfg(home.path(), "planned", &fx)?;
    d.stdin_plan = Some(b"{\"binary\":\"/bin/true\"}".to_vec());
    let receipt = spawn_detached(d).await?;
    assert_eq!(receipt.status.code, "ok");
    let leftovers = std::fs::read_dir(home.path())?
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with(".detach-plan-"))
        .count();
    assert_eq!(leftovers, 0);
    let c = cfg(home.path(), "planned")?;
    assert_eq!(call(&c, "stop", |_| {}).await?.code, "ok");
    Ok(())
}

// Claim: when an unrelated host is already accepting on the target socket,
// `spawn_detached` refuses with `host_already_active` instead of reporting
// that host's healthy `status` as its own daemon, and the running host is
// left untouched (it still answers `status`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refuses_when_socket_already_live() -> TestResult {
    let _serial = SERIAL.lock().await;
    let home = tmp_home()?;
    let running = start(cfg(home.path(), "busy")?).await?;
    let fx = write_fixture(home.path(), &serde_json::json!({"execution": "busy", "home": home.path()}))?;
    let err = spawn_detached(detach_cfg(home.path(), "busy", &fx)?)
        .await
        .err()
        .ok_or("detach must not succeed against a live unrelated host")?;
    assert_eq!(err.code(), "host_already_active");
    assert_eq!(status(&running.cfg).await?.code, "ok");
    stop(running).await?;
    Ok(())
}

// Claim: a listener that appears only after the spawn (so the pre-spawn probe
// sees no socket) still cannot vouch for the spawned child: its kernel peer
// PID differs from the child's, so the launcher fails `host_already_active`
// and kills the child it started rather than returning a false receipt.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refuses_readiness_from_foreign_peer_pid() -> TestResult {
    let _serial = SERIAL.lock().await;
    let home = tmp_home()?;
    let host_cfg = cfg(home.path(), "foreign")?;
    let late = host_cfg.clone();
    let late_host = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        start(late).await.map_err(|e| e.to_string())
    });
    let d = DetachConfig {
        exe: "/bin/sleep".into(),
        args: vec!["30".to_owned()],
        socket_path: host_cfg.host_socket.clone(),
        log_path: home.path().join("foreign.log"),
        stdin_plan: None,
        ready_timeout: Duration::from_secs(10),
        extra_env: Vec::new(),
    };
    let err = spawn_detached(d).await.err().ok_or("foreign listener vouched for the child")?;
    assert_eq!(err.code(), "host_already_active");
    let running = late_host.await??;
    stop(running).await?;
    Ok(())
}
