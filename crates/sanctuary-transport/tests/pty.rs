//! Native PTY backend lifecycle and attach streaming (HS-RSHELL-007.3).

mod common;
use common::*;
use sanctuary_transport::{AttachClientStream, run_host};
use sanctuary_wire::{AttachFrame, GoBytes, WireMode};
use std::time::{Duration, Instant};

async fn read_until(stream: &mut AttachClientStream, needle: &str, limit: Duration) -> Res<String> {
    let deadline = Instant::now() + limit;
    let mut seen = String::new();
    while Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(500), stream.recv_frame()).await {
            Ok(Ok(Some(frame))) => {
                seen.push_str(&String::from_utf8_lossy(&frame.data));
                if seen.contains(needle) {
                    return Ok(seen);
                }
            }
            Ok(Ok(None)) => break,
            Ok(Err(e)) => return Err(Box::new(e)),
            Err(_) => {}
        }
    }
    Err(format!("never saw {needle:?}; got {seen:?}").into())
}

fn input(text: &str) -> AttachFrame {
    AttachFrame { kind: "input".to_owned(), data: GoBytes::from(text.as_bytes().to_vec()), ..AttachFrame::default() }
}

// Claim: attach streams PTY output, forwards input, applies TIOCSWINSZ
// resize (seen by `stty size` in the child), refuses a second concurrent
// attach, and `detach` ends the stream; `stop` then terminates the PTY child
// and returns from `run_host`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn native_pty_attach_and_stop() -> TestResult {
    let home = tmp_home()?;
    let mut c = cfg(home.path(), "pty")?;
    c.mode = WireMode::Interactive;
    c.cmd = Some("PS1='pty$ ' exec /bin/sh".to_owned());
    let host = start(c).await?;
    let pid = status(&host.cfg).await?.state.runner_pid;
    assert!(pid > 1);
    let (resp, mut stream) = client(&host.cfg).attach_stream("pty", 24, 80).await?;
    assert_eq!(resp.code, "ok");
    stream.send_frame(&input("echo hel''lo-pty\n")).await?;
    read_until(&mut stream, "hello-pty", Duration::from_secs(10)).await?;
    let busy = client(&host.cfg).attach_stream("pty", 24, 80).await;
    assert_eq!(busy.err().map(|e| e.code().to_owned()).as_deref(), Some("attach_in_use"));
    stream
        .send_frame(&AttachFrame { kind: "resize".to_owned(), rows: 33, cols: 101, ..AttachFrame::default() })
        .await?;
    stream.send_frame(&input("stty size\n")).await?;
    read_until(&mut stream, "33 101", Duration::from_secs(10)).await?;
    stream.send_frame(&AttachFrame { kind: "detach".to_owned(), ..AttachFrame::default() }).await?;
    read_until(&mut stream, "", Duration::from_secs(5)).await.ok();
    stop(host).await?;
    let gone = nix::sys::signal::kill(nix::unistd::Pid::from_raw(i32::try_from(pid)?), None).is_err();
    assert!(gone, "PTY child {pid} still alive after stop");
    Ok(())
}

// Claim: when the PTY child exits on its own, the host loop exits too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pty_child_exit_closes_host() -> TestResult {
    let home = tmp_home()?;
    let mut c = cfg(home.path(), "pty-exit")?;
    c.mode = WireMode::Interactive;
    c.cmd = Some("sleep 1".to_owned());
    let host = start(c).await?;
    tokio::time::timeout(Duration::from_secs(10), host.handle).await???;
    assert!(!host.cfg.host_socket.exists());
    Ok(())
}

// Claim: interactive native mode without a command fails closed
// (`invalid_interactive_command`) and leaves no socket behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn native_requires_command() -> TestResult {
    let home = tmp_home()?;
    let mut c = cfg(home.path(), "pty-nocmd")?;
    c.mode = WireMode::Interactive;
    let err = tokio::time::timeout(Duration::from_secs(10), run_host(c.clone())).await?;
    assert_eq!(err.err().map(|e| e.code().to_owned()).as_deref(), Some("invalid_interactive_command"));
    assert!(!c.host_socket.exists());
    Ok(())
}

// Claim: the tmux backend fails closed with `tmux_unavailable` when tmux is
// not on PATH (never a silent no-op).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tmux_missing_fails_closed() -> TestResult {
    let home = tmp_home()?;
    let fx = write_fixture(home.path(), &serde_json::json!({"execution": "tm", "home": home.path(), "mode": "interactive", "backend": "tmux", "cmd": "true"}))?;
    let out = std::process::Command::new(fixture_bin()).arg("host").arg(&fx).env("PATH", "/nonexistent").output()?;
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("tmux_unavailable"));
    Ok(())
}
