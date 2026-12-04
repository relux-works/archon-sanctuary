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

// Regression test for BUG-003 (P0-A): when a TUI workload (wrapped by a parent
// process that places the TUI in a separate PGID) is already running at the
// default 40x120 size, attaching at 45x201 must immediately trigger SIGWINCH
// and stream the 45x201 redraw without dropping bytes; subsequent live resize
// frames AND same-size re-attach must also deliver SIGWINCH + updated winsize.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn attach_resizes_running_nested_pgid_tui_on_initial_and_live_resize() -> TestResult {
    let home = tmp_home()?;
    let script_path = home.path().join("nested_tui.py");
    let script = r#"import fcntl, os, signal, struct, sys, termios, time

def winsize():
    buf = fcntl.ioctl(0, termios.TIOCGWINSZ, b'\x00' * 8)
    r, c, _, _ = struct.unpack('HHHH', buf)
    return r, c

pid = os.fork()
if pid == 0:
    os.setpgrp()
    fd = os.open('/dev/tty', os.O_RDONLY)
    os.close(fd)
    count = [0]
    def on_winch(_sig, _frame):
        count[0] += 1
        r, c = winsize()
        sys.stdout.write(f'REDRAW#{count[0]}:{r}x{c}\n')
        sys.stdout.flush()
    signal.signal(signal.SIGWINCH, on_winch)
    r, c = winsize()
    sys.stdout.write(f'READY:{r}x{c}\n')
    sys.stdout.flush()
    while True:
        time.sleep(10)
else:
    os.waitpid(pid, 0)
"#;
    std::fs::write(&script_path, script)?;

    let mut c = cfg(home.path(), "pty-winch")?;
    c.mode = WireMode::Interactive;
    c.cmd = Some(format!("exec python3 -u {}", script_path.display()));
    let host = start(c).await?;

    // Wait until the nested TUI child is up and running at the default 40x120.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut ready = false;
    while Instant::now() < deadline {
        let obs = call(&host.cfg, "observe", |_| {}).await?;
        let text = obs
            .runner
            .map(|r| String::from_utf8_lossy(&r.data).into_owned())
            .unwrap_or_default();
        if text.contains("READY:40x120") {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(ready, "nested TUI never became READY:40x120");

    // Initial attach at 45x201 must trigger SIGWINCH and deliver the redraw
    // exactly once across replay + live output (zero drops, zero duplicates).
    let (resp, mut stream) = client(&host.cfg).attach_stream("pty-winch", 45, 201).await?;
    assert_eq!(resp.code, "ok");
    let seen1 = read_until(&mut stream, "REDRAW#1:45x201", Duration::from_secs(10)).await?;
    assert_eq!(
        seen1.matches("READY:40x120").count(),
        1,
        "READY marker should appear exactly once: {seen1:?}"
    );
    assert_eq!(
        seen1.matches("REDRAW#1:45x201").count(),
        1,
        "REDRAW#1 marker should appear exactly once: {seen1:?}"
    );

    // Live resize frame to 55x180 must trigger a second redraw.
    stream
        .send_frame(&AttachFrame {
            kind: "resize".to_owned(),
            rows: 55,
            cols: 180,
            ..AttachFrame::default()
        })
        .await?;
    read_until(&mut stream, "REDRAW#2:55x180", Duration::from_secs(10)).await?;

    // Detach cleanly, then re-attach at the SAME 55x180 size (verifies explicit
    // SIGWINCH delivery even when XNU TIOCSWINSZ sees an unchanged size).
    stream
        .send_frame(&AttachFrame {
            kind: "detach".to_owned(),
            ..AttachFrame::default()
        })
        .await?;
    let _ = read_until(&mut stream, "", Duration::from_secs(2)).await;
    drop(stream);

    // Wait briefly for server AttachGuard to release attach_active.
    let mut stream2 = None;
    let reattach_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < reattach_deadline {
        match client(&host.cfg).attach_stream("pty-winch", 55, 180).await {
            Ok((r, s)) if r.code == "ok" => {
                stream2 = Some(s);
                break;
            }
            _ => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    }
    let mut stream2 = stream2.ok_or("re-attach failed")?;
    read_until(&mut stream2, "REDRAW#3:55x180", Duration::from_secs(10)).await?;
    stream2
        .send_frame(&AttachFrame {
            kind: "detach".to_owned(),
            ..AttachFrame::default()
        })
        .await?;
    drop(stream2);
    stop(host).await?;
    Ok(())
}
