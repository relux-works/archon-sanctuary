//! Inbound `OSC 7501` native PTY ingestion, WakeHook dispatch, fail-closed
//! spoofing/DoS rejection, and capability query tests (`SPEC-012`, `CONF-008`:
//! `OSC-V06`, `OSC-V07`, `OSC-V08`).

mod common;
use common::*;
use sanctuary_wire::{
    AttachFrame, Osc7501Kind, Osc7501State, WakeHook, WireInputState, WireMode, osc7501,
};
use std::time::{Duration, Instant};

// OSC-V06: a native PTY child emitting OSC 7501 drives `status.program_status`
// (without ever writing `program_status` to `state.json` on disk), drives
// `input_state` (`Busy`/`Idle`, without screen-scraping clobber), fires
// `intervention_needed` WakeHook on `blocked` (deduping repeated reports AND
// rate-limiting A/B alternation floods with quoted untrusted child text), and
// supports subtree `clear:id=<parent>`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn osc_v06_inbound_pty_drives_state_and_wakehook_with_dedupe() -> TestResult {
    let home = tmp_home()?;
    let hook_log = home.path().join("hook.log");
    let script_path = home.path().join("agent_osc.py");
    let script = r#"import base64, sys, time

def emit(body):
    sys.stdout.write(f"\x1b]7501;{body}\x1b\\")
    sys.stdout.flush()

def wait_cmd():
    line = sys.stdin.readline()
    return line.strip() if line else ""

# Wait for harness trigger so WakeHook is registered first
emit("state=working:progress=35:app=claude:id=team/task")
while True:
    cmd = wait_cmd()
    if not cmd or cmd == "quit":
        break
    if cmd == "blocked":
        msg1 = base64.b64encode(b"Allow running tests?").decode()
        msg2 = base64.b64encode(b"Alternate flood prompt").decode()
        # Emit identical blocked report TWICE, then alternate working/blocked
        # rapidly — edge-only + 5s rate limit must fire WakeHook ONCE only!
        emit(f"state=blocked:kind=permission:app=claude:id=team/task:msg={msg1}")
        time.sleep(0.05)
        emit(f"state=blocked:kind=permission:app=claude:id=team/task:msg={msg1}")
        time.sleep(0.05)
        emit("state=working:app=claude:id=team/task")
        time.sleep(0.05)
        emit(f"state=blocked:kind=permission:app=claude:id=team/task:msg={msg2}")
        time.sleep(0.05)
        emit(f"state=blocked:kind=permission:app=claude:id=team/task:msg={msg1}")
    elif cmd == "done":
        msg = base64.b64encode(b"All checks green").decode()
        emit(f"state=done:app=claude:id=team/task:msg={msg}")
    elif cmd == "clear-other":
        emit("state=clear:id=other")
    elif cmd == "clear-parent":
        emit("state=clear:id=team")
"#;
    std::fs::write(&script_path, script)?;

    let mut c = cfg(home.path(), "osc-in")?;
    c.mode = WireMode::Interactive;
    c.cmd = Some(format!("exec python3 -u {}", script_path.display()));
    let host = start(c).await?;

    // Register repeatable intervention_needed WakeHook writing to hook_log.
    let hook_cmd = format!(
        "printf '%s\\n' \"$HALIGWARD_WAKE_EVENT|$HALIGWARD_WAKE_MESSAGE\" >> {}",
        hook_log.display()
    );
    let add = call(&host.cfg, "hook.add", |r| {
        r.hook = Some(WakeHook {
            id: "osc-int".to_owned(),
            events: vec!["intervention_needed".to_owned()].into(),
            command: hook_cmd,
            ..WakeHook::default()
        });
    })
    .await?;
    assert_eq!(add.code, "ok");

    // 1. Initial `working:progress=35` drives program_status + input_state=Busy.
    let st = wait_state(&host.cfg, Duration::from_secs(10), |s| {
        s.program_status.as_ref().is_some_and(|p| {
            p.state == Osc7501State::Working
                && p.progress == Some(35)
                && p.app == "claude"
                && p.id == "team/task"
        })
    })
    .await?;
    assert_eq!(st.input_state, Some(WireInputState::Busy));
    // Go strict-decode compatibility: state.json on disk must NEVER carry program_status.
    let on_disk = std::fs::read_to_string(host.cfg.state_dir.join("state.json"))?;
    assert!(
        !on_disk.contains("program_status"),
        "state.json must omit transient program_status: {on_disk}"
    );

    // Attach briefly to send stdin triggers to the Python agent script.
    let (resp, mut stream) = client(&host.cfg).attach_stream("osc-in", 24, 80).await?;
    assert_eq!(resp.code, "ok");

    // 2. Trigger `blocked` flood (duplicate + rapid A/B alternation).
    stream
        .send_frame(&AttachFrame {
            kind: "input".to_owned(),
            data: b"blocked\n".to_vec().into(),
            ..AttachFrame::default()
        })
        .await?;
    let st_blocked = wait_state(&host.cfg, Duration::from_secs(10), |s| {
        s.program_status.as_ref().is_some_and(|p| {
            p.state == Osc7501State::Blocked
                && p.kind == Some(Osc7501Kind::Permission)
                && p.msg == "Allow running tests?"
        })
    })
    .await?;
    assert_eq!(st_blocked.input_state, Some(WireInputState::Busy));

    // Wait for WakeHook file write and verify dedupe + flood protection (fired ONCE!).
    let hook_deadline = Instant::now() + Duration::from_secs(10);
    while !hook_log.exists() && Instant::now() < hook_deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(400)).await;
    let hook_text = std::fs::read_to_string(&hook_log)?;
    let lines: Vec<&str> = hook_text.lines().collect();
    assert_eq!(
        lines.len(),
        1,
        "OSC 7501 blocked dedupe + rate-limit must fire ONCE: {lines:?}"
    );
    assert!(lines[0].contains("intervention_needed"));
    assert!(lines[0].contains("kind=permission"));
    assert!(lines[0].contains("untrusted_child_text=\"Allow running tests?\""));

    // 3. Trigger `done` -> input_state transitions to Idle and stays Idle across ticks.
    stream
        .send_frame(&AttachFrame {
            kind: "input".to_owned(),
            data: b"done\n".to_vec().into(),
            ..AttachFrame::default()
        })
        .await?;
    let st_done = wait_state(&host.cfg, Duration::from_secs(10), |s| {
        s.program_status
            .as_ref()
            .is_some_and(|p| p.state == Osc7501State::Done && p.msg == "All checks green")
            && s.input_state == Some(WireInputState::Idle)
    })
    .await?;
    assert_eq!(st_done.input_state, Some(WireInputState::Idle));
    // Wait > 2x poll_interval (100ms) and verify tick() does NOT clobber Idle back to Busy.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        status(&host.cfg).await?.state.input_state,
        Some(WireInputState::Idle)
    );

    // 4. Subtree clear: `clear:id=other` keeps `team/task`; `clear:id=team` clears it.
    stream
        .send_frame(&AttachFrame {
            kind: "input".to_owned(),
            data: b"clear-other\n".to_vec().into(),
            ..AttachFrame::default()
        })
        .await?;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        status(&host.cfg)
            .await?
            .state
            .program_status
            .as_ref()
            .map(|p| p.id.as_str()),
        Some("team/task")
    );
    stream
        .send_frame(&AttachFrame {
            kind: "input".to_owned(),
            data: b"clear-parent\n".to_vec().into(),
            ..AttachFrame::default()
        })
        .await?;
    wait_state(&host.cfg, Duration::from_secs(10), |s| {
        s.program_status.is_none()
    })
    .await?;

    stream
        .send_frame(&AttachFrame {
            kind: "detach".to_owned(),
            ..AttachFrame::default()
        })
        .await?;
    drop(stream);
    stop(host).await?;
    Ok(())
}

// OSC-V07: malformed, oversized (>4096 B), DCS-embedded, and control-char/bidi-
// injected OSC 7501 frames are dropped fail-closed without mutating
// `program_status` or corrupting normal PTY output (verified deterministically
// with a trailing valid sentinel frame).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn osc_v07_malformed_and_oversized_frames_discarded_safely() -> TestResult {
    let home = tmp_home()?;
    let script_path = home.path().join("bad_osc.py");
    let script = r#"import base64, sys, time
sys.stdout.write("BEFORE-BAD\n")
# 1. Oversized (> 4096 B) containing a nested OSC before terminator
sys.stdout.write("\x1b]7501;state=error:pad=" + ("A" * 4100) + "\x1b]7501;state=error:app=nested\x07\x1b\\")
# 2. Invalid base64 & partial padding
sys.stdout.write("\x1b]7501;state=blocked:kind=auth:msg=!!!invalid!!!\x1b\\")
sys.stdout.write("\x1b]7501;state=blocked:kind=auth:msg=TQ=\x1b\\")
# 3. Control byte (ESC) and bidi override inside base64 msg
esc_msg = base64.b64encode(b"hi\x1b]0;pwn\x07").decode()
sys.stdout.write(f"\x1b]7501;state=blocked:kind=question:msg={esc_msg}\x1b\\")
bidi_msg = base64.b64encode("hi\u202erev".encode()).decode()
sys.stdout.write(f"\x1b]7501;state=blocked:kind=question:msg={bidi_msg}\x1b\\")
# 4. OSC 7501 smuggled inside a DCS string (must be ignored!)
sys.stdout.write("\x1bPtmux;\x1b]7501;state=error:app=dcs\x07\x1b\\")
sys.stdout.write("AFTER-BAD\n")
# 5. Deterministic trailing sentinel proving parser processed everything above
sys.stdout.write("\x1b]7501;state=idle:app=sentinel\x1b\\")
sys.stdout.flush()
time.sleep(10)
"#;
    std::fs::write(&script_path, script)?;

    let mut c = cfg(home.path(), "osc-bad")?;
    c.mode = WireMode::Interactive;
    c.cmd = Some(format!("exec python3 -u {}", script_path.display()));
    let host = start(c).await?;

    // Wait for deterministic trailing sentinel: proves every malformed/DCS frame
    // ahead of it was processed and dropped without leaving error/blocked state.
    let st = wait_state(&host.cfg, Duration::from_secs(10), |s| {
        s.program_status
            .as_ref()
            .is_some_and(|p| p.state == Osc7501State::Idle && p.app == "sentinel")
    })
    .await?;
    assert_eq!(st.input_state, Some(WireInputState::Idle));

    let obs = call(&host.cfg, "observe", |_| {}).await?;
    let text = obs
        .runner
        .map(|r| String::from_utf8_lossy(&r.data).into_owned())
        .unwrap_or_default();
    assert!(
        text.contains("BEFORE-BAD") && text.contains("AFTER-BAD"),
        "normal PTY output must pass through intact: {text:?}"
    );
    stop(host).await?;
    Ok(())
}

// OSC-V08: Sanctuary is the sole OSC 7501 capability responder for its native
// PTY child (both detached and while attached, since attach strips child OSC
// 7501), and bounds reply admission to O(1) even under a raw-mode query flood.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn osc_v08_capability_query_single_responder_and_bounded_burst() -> TestResult {
    let home = tmp_home()?;
    let script_path = home.path().join("query_osc.py");
    let script = r#"import os, select, sys, time, tty

# Put stdin in raw mode so capability reply bytes arrive immediately without CR/LF.
tty.setraw(0)
sys.stdout.write("\x1b]7501;?\x1b\\")
sys.stdout.flush()
buf = b""
r, _, _ = select.select([0], [], [], 3.0)
if r:
    buf = os.read(0, 512)
if b"states=idle,working,done,blocked,error" in buf:
    sys.stdout.write("QUERY-REPLY-OK\r\n")
else:
    sys.stdout.write(f"QUERY-REPLY-MISSING:{buf!r}\r\n")
sys.stdout.flush()

# Wait for 'P' trigger while attached -> host STILL replies as sole responder.
while True:
    r, _, _ = select.select([0], [], [], 5.0)
    if not r:
        break
    chunk = os.read(0, 64)
    if b"P" in chunk:
        sys.stdout.write("\x1b]7501;?\x1b\\")
        sys.stdout.flush()
        r2, _, _ = select.select([0], [], [], 3.0)
        got = os.read(0, 512) if r2 else b""
        if b"states=idle,working,done,blocked,error" in got:
            sys.stdout.write("ATTACHED-REPLY-OK\r\n")
        else:
            sys.stdout.write(f"ATTACHED-REPLY-MISSING:{got!r}\r\n")
        # Flood 50 queries without reading stdin, then report working to prove
        # the host never stalls or drops reports under query flood.
        for _ in range(50):
            sys.stdout.write("\x1b]7501;?\x1b\\")
        sys.stdout.write("\x1b]7501;state=working:app=floodok\x1b\\")
        sys.stdout.flush()
        # Keep the child alive until the test stops the host so early PTY exit
        # cannot race final wait_state/stop RPCs (select on stdin would return
        # immediately because the 50 capability replies are already buffered).
        time.sleep(5.0)
        break
"#;
    std::fs::write(&script_path, script)?;

    let mut c = cfg(home.path(), "osc-q")?;
    c.mode = WireMode::Interactive;
    c.cmd = Some(format!("exec python3 -u {}", script_path.display()));
    let host = start(c).await?;

    // Detached: host answers OSC 7501 ; ? automatically.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut got_reply = false;
    while Instant::now() < deadline {
        let obs = call(&host.cfg, "observe", |_| {}).await?;
        let text = obs
            .runner
            .map(|r| String::from_utf8_lossy(&r.data).into_owned())
            .unwrap_or_default();
        if text.contains("QUERY-REPLY-OK") {
            got_reply = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        got_reply,
        "detached PTY child did not receive canonical OSC 7501 capability reply ({})",
        osc7501::CAPABILITY_REPLY.len()
    );

    // Attached: host remains the sole responder (attach strips child OSC 7501).
    let (resp, mut stream) = client(&host.cfg).attach_stream("osc-q", 24, 80).await?;
    assert_eq!(resp.code, "ok");
    stream
        .send_frame(&AttachFrame {
            kind: "input".to_owned(),
            data: b"P".to_vec().into(),
            ..AttachFrame::default()
        })
        .await?;

    let mut seen = String::new();
    let d2 = Instant::now() + Duration::from_secs(5);
    while Instant::now() < d2 && !seen.contains("ATTACHED-REPLY-OK") {
        if let Ok(Ok(Some(f))) =
            tokio::time::timeout(Duration::from_millis(500), stream.recv_frame()).await
        {
            seen.push_str(&String::from_utf8_lossy(&f.data));
        }
    }
    assert!(
        seen.contains("ATTACHED-REPLY-OK"),
        "attached PTY child must receive sole host capability reply; got {seen:?}"
    );
    // Verify post-flood report is still ingested cleanly.
    wait_state(&host.cfg, Duration::from_secs(10), |s| {
        s.program_status
            .as_ref()
            .is_some_and(|p| p.state == Osc7501State::Working && p.app == "floodok")
    })
    .await?;
    let _ = stream
        .send_frame(&AttachFrame {
            kind: "detach".to_owned(),
            ..AttachFrame::default()
        })
        .await;
    drop(stream);
    stop(host).await?;
    Ok(())
}
