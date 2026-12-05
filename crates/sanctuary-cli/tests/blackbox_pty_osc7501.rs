#![forbid(unsafe_code)]
//! Black-box E2E tests that drive the real `haligward-sanctuary` binary over
//! real PTYs: bidirectional OSC 7501, SIGWINCH propagation, bounded
//! scrollback, the detach chord, and Tier-1 `wait` vs Tier-2 paste delivery.

use serde_json::Value;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

type R<T = ()> = Result<T, Box<dyn std::error::Error>>;

const BIN: &str = env!("CARGO_BIN_EXE_haligward-sanctuary");
const OSC: &[u8] = b"\x1b]7501;";
const CLEAR: &[u8] = b"\x1b]7501;state=clear\x1b\\";

/// Native child for the OSC 7501 test. Waits for a go-file so the wake hook is
/// registered first, then emits hostile and valid frames, then serves stdin.
const OSC_CHILD: &str = r#"import base64, os, sys, termios, time
a = termios.tcgetattr(0); a[3] &= ~termios.ECHO; termios.tcsetattr(0, termios.TCSANOW, a)
w = lambda b: os.write(1, b)
osc = lambda p: b"\x1b]7501;" + p.encode() + b"\x1b\\"
b64 = lambda s: base64.b64encode(s.encode()).decode()
BAD = "state=blocked:kind=permission:app=childagent"
SENT = "state=working:progress=55:app=childagent:title=%s:msg=%s" % (b64("Build Pipeline"), b64("Compiling step 2"))
while not os.path.exists(sys.argv[1]): time.sleep(0.02)
w(b"CHILD-START\n")
for c in osc("?") + osc("state=working:progress=10:app=childagent"):
    w(bytes([c])); time.sleep(0.002)
w(osc(BAD + ":msg=" + "QUFB" * 1100))
w(osc(BAD + ":" + ":".join("x%d=1234567890" % i for i in range(300))))
w(osc(BAD + ":msg=@@not-base64@@"))
w(osc(BAD + ":title=" + b64("\x1b[31mred")))
w(osc(BAD + ":title=" + b64("evil" + chr(0x202e) + "txt")))
w(b"\x1bPq\x1b]7501;" + BAD.encode() + b"\x07\x1b\\")
s = osc(SENT); n = len(s) // 3
for part in (s[:n], s[n:2 * n], s[2 * n:]):
    w(part); time.sleep(0.03)
w(b"CHILD-SENTINEL\n")
pongs = 0
while True:
    line = sys.stdin.buffer.readline()
    if not line: break
    cmd = line.strip()
    if b"7501;?:states=" in cmd: w(b"CAPS-REPLY\n")
    elif cmd == b"block": w(osc(BAD) + b"BLOCKED-ACK\n")
    elif cmd == b"clear": w(osc("state=clear") + b"CLEARED-ACK\n")
    elif cmd == b"ping":
        pongs += 1; w(osc(SENT) + b"PONG-%d\n" % pongs)
"#;

/// Foreground parent serves stdin; a forked separate-PGID child reports its
/// `TIOCGWINSZ` on every SIGWINCH (the BUG-003 shape).
const WINCH_CHILD: &str = r#"import fcntl, os, signal, struct, sys, termios, time
a = termios.tcgetattr(0); a[3] &= ~termios.ECHO; termios.tcsetattr(0, termios.TCSANOW, a)
def ws():
    r, c, _, _ = struct.unpack("HHHH", fcntl.ioctl(0, termios.TIOCGWINSZ, b"\0" * 8)); return b"%dx%d" % (r, c)
if os.fork() == 0:
    os.setpgrp()
    signal.signal(signal.SIGWINCH, lambda *_: os.write(1, b"REDRAW " + ws() + b"\n"))
    os.write(1, b"NESTED-READY sep=%d %s\n" % (os.getpgrp() != os.getpgid(os.getppid()), ws()))
    while True: time.sleep(10)
while True:
    line = sys.stdin.buffer.readline()
    if not line: break
    cmd = line.rstrip(b"\n")
    if cmd == b"flood":
        for i in range(1, 3001): os.write(1, b"LINE-%05d %s\n" % (i, b"x" * 40))
        os.write(1, b"FLOOD-DONE\n")
    elif cmd.startswith(b"gs"): os.write(1, b"GS-COUNT=%d\n" % cmd.count(b"\x1d"))
"#;

/// Agent-like prompt (`❯ `) that reports whether each line arrived as a
/// bracketed paste.
const TIER_CHILD: &str = r#"import os, sys, termios
a = termios.tcgetattr(0); a[3] &= ~termios.ECHO; termios.tcsetattr(0, termios.TCSANOW, a)
os.write(1, "TIER-READY\n❯ ".encode())
while True:
    line = sys.stdin.buffer.readline()
    if not line: break
    body = line.rstrip(b"\r\n")
    ok = body.startswith(b"\x1b[200~") and body.endswith(b"\x1b[201~")
    os.write(1, b"\nGOT-PASTE bracketed=%d text=%s\n" % (ok, body.replace(b"\x1b", b"<ESC>")) + "❯ ".encode())
"#;

fn cli(home: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(BIN);
    for (key, _) in std::env::vars_os() {
        let k = key.to_string_lossy();
        if ["HALIGWARD_", "ARCHON_", "CURATOR_", "SANCTUARY_"]
            .iter()
            .any(|p| k.starts_with(p))
        {
            c.env_remove(&key);
        }
    }
    c.env("PATH", "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin")
        .env("HOME", home)
        .env("TMPDIR", "/tmp")
        .stdin(Stdio::null())
        .args(args)
        .arg("--home")
        .arg(home);
    c
}

fn run_json(home: &Path, args: &[&str]) -> R<Value> {
    let out = cli(home, args).output()?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("{args:?} failed ({}): {err}", out.status).into());
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}

fn status(home: &Path, exec: &str) -> R<Value> {
    run_json(home, &["status", "--execution", exec])
}

fn observe(home: &Path, exec: &str) -> R<Vec<u8>> {
    let out = cli(home, &["observe", "--execution", exec]).output()?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("observe {exec} failed ({}): {err}", out.status).into());
    }
    let resp: sanctuary_wire::Response = serde_json::from_slice(&out.stdout)?;
    Ok(resp.runner.map(|r| r.data.to_vec()).unwrap_or_default())
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

fn has(hay: &[u8], needle: &[u8]) -> bool {
    find(hay, needle).is_some()
}

fn count(hay: &[u8], needle: &[u8]) -> usize {
    hay.windows(needle.len().max(1))
        .filter(|w| *w == needle)
        .count()
}

/// Drops DCS strings (`ESC P … ESC \`): a terminal treats their bytes as
/// opaque payload, so a DCS-smuggled `ESC ] 7501` inside them is inert. An
/// unterminated DCS is kept, so this can only make leak checks stricter.
fn strip_dcs(mut b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    while let Some(i) = find(b, b"\x1bP") {
        out.extend_from_slice(&b[..i]);
        match find(&b[i + 2..], b"\x1b\\") {
            Some(end) => b = &b[i + 2 + end + 2..],
            None => {
                out.extend_from_slice(&b[i..]);
                return out;
            }
        }
    }
    out.extend_from_slice(b);
    out
}

fn poll<T>(what: &str, secs: u64, mut f: impl FnMut() -> R<Option<T>>) -> R<T> {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        if let Some(v) = f()? {
            return Ok(v);
        }
        if Instant::now() >= deadline {
            return Err(format!("timed out waiting for {what}").into());
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}

fn wait_exit(child: &mut Child) -> R<ExitStatus> {
    poll("process exit", 10, || Ok(child.try_wait()?))
}

fn queue_empty(st: &Value) -> bool {
    st["state"]["pending_interactive"]
        .as_array()
        .is_none_or(Vec::is_empty)
}

fn events(bytes: &[u8]) -> Vec<sanctuary_wire::Osc7501Event> {
    sanctuary_wire::Osc7501StreamParser::new().feed_vec(bytes)
}

/// Stops the detached host on every exit path, with PID kill fallback if stop fails.
struct Session<'a> {
    home: &'a Path,
    exec: &'static str,
    host_pid: Option<i64>,
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        let stopped = cli(self.home, &["stop", "--execution", self.exec])
            .output()
            .is_ok_and(|o| o.status.success());
        if !stopped
            && let Some(pid) = self.host_pid
            && let Ok(raw) = i32::try_from(pid)
            && raw > 1
        {
            let _ = nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(raw),
                nix::sys::signal::Signal::SIGKILL,
            );
        }
    }
}

fn start<'a>(home: &'a Path, exec: &'static str, extra: &[&str], cmd: &str) -> R<Session<'a>> {
    let mut args = vec!["start", "--execution", exec, "--mode", "interactive"];
    args.extend(["--interactive-backend", "native", "--fresh", "--detach"]);
    args.extend(extra);
    args.extend(["--cmd", cmd]);
    let out = cli(home, &args).output()?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("start {exec} failed: {err}").into());
    }
    let host_pid = serde_json::from_slice::<Value>(&out.stdout)
        .ok()
        .and_then(|v| v["host_pid"].as_i64());
    Ok(Session { home, exec, host_pid })
}

/// Drains a stream on its own thread. On macOS this must run concurrently
/// with the writer: XNU discards unread PTY bytes on the last slave close.
struct Capture {
    buf: Arc<Mutex<Vec<u8>>>,
    reader: Option<JoinHandle<()>>,
}

impl Capture {
    fn spawn(mut src: impl Read + Send + 'static) -> Self {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&buf);
        let reader = std::thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            while let Ok(n @ 1..) = src.read(&mut chunk) {
                match sink.lock() {
                    Ok(mut b) => b.extend_from_slice(&chunk[..n]),
                    Err(_) => break,
                }
            }
        });
        Self {
            buf,
            reader: Some(reader),
        }
    }

    fn bytes(&self) -> Vec<u8> {
        self.buf.lock().map(|b| b.clone()).unwrap_or_default()
    }

    fn wait_for(&self, needle: &str) -> R {
        poll(needle, 15, || Ok(has(&self.bytes(), needle.as_bytes()).then_some(())))
    }

    fn finish(&mut self) -> Vec<u8> {
        if let Some(r) = self.reader.take() {
            let _ = r.join();
        }
        self.bytes()
    }
}

/// A running `attach` client; killed on drop if the test bails out early.
struct Attach {
    child: Child,
    stdin: ChildStdin,
    out: Capture,
    master: Option<OwnedFd>,
}

impl Drop for Attach {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Attach {
    /// `tty = Some((rows, cols))` puts attach stdout on a fresh PTY slave;
    /// `None` uses a plain pipe (non-TTY stdout). Stdin is always a pipe.
    fn start(home: &Path, exec: &str, mode: &str, tty: Option<(u16, u16)>) -> R<Self> {
        let flag = format!("--osc7501={mode}");
        let mut cmd = cli(home, &["attach", "--execution", exec, &flag]);
        cmd.stdin(Stdio::piped()).stderr(Stdio::null());
        let mut pty_master = None;
        if let Some((ws_row, ws_col)) = tty {
            let ws = nix::pty::Winsize {
                ws_row,
                ws_col,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            let pty = nix::pty::openpty(Some(&ws), None)?;
            cmd.stdout(Stdio::from(pty.slave));
            pty_master = Some(pty.master);
        } else {
            cmd.stdout(Stdio::piped());
        }
        let mut child = cmd.spawn()?;
        // Close our slave copy so the master reports EOF once attach exits.
        drop(cmd);
        let stdin = child.stdin.take().ok_or("attach stdin")?;
        let (out, master) = match pty_master {
            Some(m) => (Capture::spawn(std::fs::File::from(m.try_clone()?)), Some(m)),
            None => (Capture::spawn(child.stdout.take().ok_or("attach stdout")?), None),
        };
        Ok(Self {
            child,
            stdin,
            out,
            master,
        })
    }

    fn send(&mut self, bytes: &[u8]) -> R {
        self.stdin.write_all(bytes)?;
        Ok(self.stdin.flush()?)
    }

    /// Sends the `ctrl-] d` chord with stdin still open; returns all output.
    fn detach(&mut self) -> R<Vec<u8>> {
        self.send(b"\x1dd")?;
        let st = wait_exit(&mut self.child)?;
        self.master = None;
        let out = self.out.finish();
        if !st.success() {
            return Err(format!("attach exited with {st}").into());
        }
        Ok(out)
    }
}

/// Every `state.json` under `home` must exist and never persist the volatile
/// child `program_status`.
fn assert_state_json_clean(home: &Path) -> R {
    let (mut stack, mut seen) = (vec![home.to_path_buf()], 0);
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir)? {
            let p = entry?.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.file_name().is_some_and(|n| n == "state.json") {
                seen += 1;
                let text = std::fs::read_to_string(&p)?;
                assert!(!text.contains("\"program_status\""), "{}: {text}", p.display());
            }
        }
    }
    assert!(seen > 0, "no state.json under {}", home.display());
    Ok(())
}

fn tempdir() -> R<tempfile::TempDir> {
    Ok(tempfile::Builder::new().prefix("sbbp-").tempdir_in("/tmp")?)
}

// Claim: inbound, the host ingests only well-formed OSC 7501 (fragmented
// frames reassemble; oversized, malformed-Base64, ESC/bidi-text and
// DCS-smuggled frames never take effect: no blocked edge fires the hook)
// and keeps `program_status` out of `state.json`. Outbound, `attach` strips
// every child frame and the `?` query; with OSC enabled it emits only
// `app=sanctuary` badges, follows the live child `blocked` transition, and
// ends with `state=clear`; `auto` on a pipe and `off` on a PTY emit none.
// Limit: one hostile sample per class, one execution, macOS/Unix PTYs only.
#[test]
fn e2e_bidirectional_osc7501_outbound_modes_and_inbound_bounds() -> R {
    use sanctuary_wire::{Osc7501Event as Ev, Osc7501Kind, Osc7501State};
    const EXEC: &str = "osc-e2e";
    // Checker control: a live frame counts, a DCS-wrapped one does not.
    let sample = b"a\x1bPq\x1b]7501;state=idle\x07\x1b\\b\x1b]7501;state=clear\x1b\\";
    assert_eq!(count(&strip_dcs(sample), OSC), 1);
    assert_eq!(count(sample, OSC), 2);

    let tmp = tempdir()?;
    let home = tmp.path();
    let (go, fired, script) = (home.join("go"), home.join("fired"), home.join("osc.py"));
    std::fs::write(&script, OSC_CHILD)?;
    let cmd = format!("exec python3 -u {} {}", script.display(), go.display());
    let _session = start(home, EXEC, &[], &cmd)?;
    let hook_cmd = format!("printf %s \"$HALIGWARD_WAKE_EVENT\" > {}", fired.display());
    let on = ["--on", "intervention_needed", "--command", hook_cmd.as_str()];
    let mut hook_args = vec!["hooks", "add", "--execution", EXEC, "--id", "e2e-wake"];
    hook_args.extend(on);
    run_json(home, &hook_args)?;
    std::fs::write(&go, b"")?;

    let ps = poll("sentinel program_status", 15, || {
        let st = status(home, EXEC)?;
        let done = st.pointer("/state/program_status/progress").and_then(Value::as_u64) == Some(55);
        Ok(done.then(|| st["state"]["program_status"].clone()))
    })?;
    assert_eq!(ps["state"], "working", "{ps}");
    assert_eq!(ps["title"], "Build Pipeline", "{ps}");
    assert_eq!(ps["msg"], "Compiling step 2", "{ps}");
    assert_eq!(ps["app"], "childagent", "{ps}");
    assert!(ps.get("kind").is_none(), "{ps}");
    std::thread::sleep(Duration::from_millis(500));
    let st = status(home, EXEC)?;
    let fired_count = |st: &Value| st["state"]["wake_hooks"][0]["fired_count"].as_i64();
    assert_eq!(fired_count(&st).unwrap_or(0), 0, "hostile blocked frame accepted: {st}");
    assert!(!fired.exists(), "hostile blocked frame fired the wake hook");
    assert_state_json_clean(home)?;

    // Real PTY stdout, `auto`: badges on, child frames stripped, live blocked.
    let mut a = Attach::start(home, EXEC, "auto", Some((24, 80)))?;
    a.out.wait_for("CHILD-SENTINEL")?;
    a.send(b"\nblock\n")?;
    a.out.wait_for("CAPS-REPLY")?;
    a.out.wait_for("BLOCKED-ACK")?;
    let (event, st) = poll("intervention_needed hook committed", 15, || {
        let Some(ev) = std::fs::read_to_string(&fired).ok().filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        let st = status(home, EXEC)?;
        let committed = fired_count(&st) == Some(1)
            && st["state"]["wake_hooks"][0]["last_trigger_key"]
                .as_str()
                .is_some_and(|k| k.starts_with("osc7501:blocked:"));
        Ok(committed.then_some((ev, st)))
    })?;
    assert_eq!(event, "intervention_needed", "{st}");
    let blocked = format!("\x1b]7501;state=blocked:kind=permission:app=sanctuary:id={EXEC}\x1b\\");
    a.out.wait_for(&blocked)?;
    let live = strip_dcs(&a.detach()?);
    assert!(has(&live, format!("app=sanctuary:id={EXEC}").as_bytes()));
    assert!(!has(&live, b"app=childagent") && !has(&live, b"\x1b]7501;?"));
    let evs = events(&live);
    for ev in &evs {
        let Ev::Report(r) = ev else {
            return Err(format!("query leaked: {evs:?}").into());
        };
        assert!(r.app == "sanctuary" || r.state == Osc7501State::Clear, "{evs:?}");
    }
    assert!(evs.iter().any(|e| matches!(e, Ev::Report(r)
        if r.state == Osc7501State::Blocked && r.kind == Some(Osc7501Kind::Permission))));
    assert_eq!(evs.last(), events(CLEAR).last(), "missing final clear: {evs:?}");

    // `off` on a real PTY and `auto` on a pipe: zero OSC 7501 bytes, even
    // while the child emits a fresh frame during the attach.
    for (pong, mode, tty) in [("PONG-1", "off", Some((24, 80))), ("PONG-2", "auto", None)] {
        let mut a = Attach::start(home, EXEC, mode, tty)?;
        a.out.wait_for("CHILD-SENTINEL")?;
        a.send(b"ping\n")?;
        a.out.wait_for(pong)?;
        let out = strip_dcs(&a.detach()?);
        assert!(has(&out, pong.as_bytes()));
        assert_eq!(count(&out, OSC), 0, "{mode}: {:?}", String::from_utf8_lossy(&out));
    }

    // Piped stdout, `on`: forced badges, inbound child `state=clear` clears
    // status, and SIGTERM to attach still guarantees outbound `state=clear`.
    let mut a = Attach::start(home, EXEC, "on", None)?;
    a.out.wait_for("PONG-2")?;
    a.send(b"clear\n")?;
    a.out.wait_for("CLEARED-ACK")?;
    poll("inbound state=clear clears program_status", 15, || {
        Ok(status(home, EXEC)?["state"]["program_status"].is_null().then_some(()))
    })?;
    let on = strip_dcs(&a.detach()?);
    assert!(has(&on, format!("app=sanctuary:id={EXEC}").as_bytes()));
    assert!(!has(&on, b"app=childagent"));
    assert!(on.ends_with(CLEAR), "{:?}", String::from_utf8_lossy(&on));

    // SIGTERM path: attach --osc7501=on must emit final `state=clear` before exit.
    let mut a = Attach::start(home, EXEC, "on", None)?;
    a.out.wait_for("CLEARED-ACK")?;
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(i32::try_from(a.child.id())?),
        nix::sys::signal::Signal::SIGTERM,
    )?;
    let _ = wait_exit(&mut a.child)?;
    a.master = None;
    let sig_out = strip_dcs(&a.out.finish());
    assert!(sig_out.ends_with(CLEAR), "SIGTERM missing clear: {:?}", String::from_utf8_lossy(&sig_out));
    assert_state_json_clean(home)
}

// Claim: through the real CLI on an outer PTY, (a) live TIOCSWINSZ+SIGWINCH
// reaches a nested separate-PGID child (45x201 then 55x210); (c) a doubled
// prefix forwards one 0x1d byte without detaching and `ctrl-] d` detaches
// while the session stays alive; (b) `--scrollback-lines 100` keeps the re-attach
// replay bounded with the newest lines retained and the oldest evicted;
// (d) a subscribed `wait` (default `--timeout 0`) wins over Tier-2 paste and
// exits 0, and without a waiter `enqueue` falls back to a bracketed paste
// into a ready `❯ ` prompt. Limit: single sizes and messages per path.
#[test]
fn e2e_native_pty_sigwinch_scrollback_detach_and_tier1_vs_tier2_delivery() -> R {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;
    const EXEC: &str = "winch-e2e";
    const TIER: &str = "tier-e2e";
    let tmp = tempdir()?;
    let home = tmp.path();
    let (winch, tier) = (home.join("winch.py"), home.join("tier.py"));
    std::fs::write(&winch, WINCH_CHILD)?;
    std::fs::write(&tier, TIER_CHILD)?;
    let cmd = format!("exec python3 -u {}", winch.display());
    let _session = start(home, EXEC, &["--scrollback-lines", "100"], &cmd)?;
    poll("nested child", 15, || {
        Ok(has(&observe(home, EXEC)?, b"NESTED-READY sep=1").then_some(()))
    })?;

    // (a) Initial attach size, then a live outer-terminal resize.
    let mut a = Attach::start(home, EXEC, "off", Some((45, 201)))?;
    a.out.wait_for("REDRAW 45x201")?;
    let master = a.master.as_ref().ok_or("pty master")?;
    let ws = rustix::termios::Winsize {
        ws_row: 55,
        ws_col: 210,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    rustix::termios::tcsetwinsize(master, ws)?;
    kill(Pid::from_raw(i32::try_from(a.child.id())?), Signal::SIGWINCH)?;
    a.out.wait_for("REDRAW 55x210")?;

    // (c) Doubled prefix is a literal byte, not a detach.
    a.send(b"gs\x1d\x1dz\n")?;
    a.out.wait_for("GS-COUNT=1")?;
    assert!(a.child.try_wait()?.is_none(), "doubled prefix detached");

    // (b) Flood > 100 KiB, then detach with `ctrl-] d`.
    a.send(b"flood\n")?;
    a.out.wait_for("FLOOD-DONE")?;
    let live = a.detach()?;
    assert!(has(&live, b"LINE-00001 ") && has(&live, b"LINE-03000 "));
    let st = status(home, EXEC)?;
    let pid = st["state"]["runner_pid"].as_i64().ok_or("runner_pid")?;
    kill(Pid::from_raw(i32::try_from(pid)?), None)?;
    // Replay is read through a fresh `attach`: native `observe` is tracked
    // separately (BUG-008) for rings exceeding one 64 KiB frame. With
    // `--scrollback-lines 100`, scrollback enforces the 64 KiB floor ceiling.
    let mut a = Attach::start(home, EXEC, "off", None)?;
    a.out.wait_for("FLOOD-DONE")?;
    let replay = a.detach()?;
    assert!(replay.len() <= 68 * 1024, "replay {} B exceeded 64 KiB floor + banner slack", replay.len());
    assert!(has(&replay, b"LINE-03000 ") && has(&replay, b"FLOOD-DONE"));
    assert!(!has(&replay, b"LINE-00001 "), "oldest line survived eviction");

    // (d) Tier-1 waiter takes precedence over a ready Tier-2 prompt.
    let cmd = format!("exec python3 -u {}", tier.display());
    let _tier = start(home, TIER, &[], &cmd)?;
    poll("tier prompt", 15, || {
        Ok(has(&observe(home, TIER)?, b"TIER-READY").then_some(()))
    })?;
    struct Reap(Child);
    impl Drop for Reap {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut waiter = Reap(
        cli(home, &["wait", "--execution", TIER, "--format", "text"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?,
    );
    let subscribers = |st: &Value| st["state"]["wait_subscribers"].as_i64().unwrap_or(0);
    poll("wait subscriber", 15, || {
        Ok((subscribers(&status(home, TIER)?) >= 1).then_some(()))
    })?;
    run_json(home, &["enqueue", "--execution", TIER, "--id", "t1", "--prompt", "tier1-msg"])?;
    let code = wait_exit(&mut waiter.0)?;
    let mut text = String::new();
    waiter.0.stdout.take().ok_or("wait stdout")?.read_to_string(&mut text)?;
    assert_eq!(code.code(), Some(0), "wait: {text}");
    assert!(text.contains("tier1-msg"), "wait: {text}");
    poll("tier-1 ack", 15, || {
        let st = status(home, TIER)?;
        Ok((subscribers(&st) == 0 && queue_empty(&st)).then_some(()))
    })?;
    assert!(!has(&observe(home, TIER)?, b"tier1-msg"), "tier-1 prompt also pasted");

    // Without a waiter, `enqueue` falls back to a Tier-2 bracketed paste.
    run_json(home, &["enqueue", "--execution", TIER, "--id", "t2", "--prompt", "tier2-msg"])?;
    let pasted = b"GOT-PASTE bracketed=1 text=<ESC>[200~tier2-msg<ESC>[201~";
    poll("tier-2 paste", 20, || {
        Ok(has(&observe(home, TIER)?, pasted).then_some(()))
    })?;
    poll("tier-2 drain", 15, || Ok(queue_empty(&status(home, TIER)?).then_some(())))?;
    Ok(())
}
