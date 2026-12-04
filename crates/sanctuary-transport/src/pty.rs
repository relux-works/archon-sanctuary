//! Native PTY multiplexer backend (`SPEC-006`): `openpty`, bounded scrollback,
//! VT screen capture, live attach broadcast, `TIOCSWINSZ` resize, Tier-2 atomic
//! bracketed paste and a clean `stop()` that terminates the PTY child.
//!
//! The child runs in its own process group with the PTY slave as stdio. Safe
//! Rust offers no `TIOCSCTTY` between fork and exec, so the slave is not the
//! child's controlling terminal; resize is therefore also signalled to the
//! child's process group with an explicit `SIGWINCH`.

use crate::{TransportError, util::coded, vt::Screen};
use nix::{
    fcntl::{FcntlArg, FdFlag, fcntl},
    pty::{OpenptyResult, Winsize, openpty},
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use std::{
    collections::VecDeque,
    io::{Read, Write},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::process::CommandExt,
    },
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex, MutexGuard, mpsc},
    time::Duration,
};
use tokio::sync::{broadcast, watch};

pub(crate) const MIN_SCROLLBACK_BYTES: usize = 64 * 1024;
pub(crate) const MAX_SCROLLBACK_BYTES: usize = 16 * 1024 * 1024;

pub(crate) fn scrollback_bytes(lines: i64) -> usize {
    let lines = usize::try_from(lines.max(0)).unwrap_or(usize::MAX);
    lines
        .saturating_mul(256)
        .clamp(MIN_SCROLLBACK_BYTES, MAX_SCROLLBACK_BYTES)
}

/// Start specification for an interactive workload.
#[derive(Clone, Debug, Default)]
pub(crate) struct StartSpec {
    pub command: Vec<String>,
    pub env: Vec<(String, String)>,
    pub workdir: PathBuf,
    pub rows: u16,
    pub cols: u16,
    pub scrollback_lines: i64,
}

struct Ring {
    data: VecDeque<u8>,
    cap: usize,
}

impl Ring {
    fn push(&mut self, bytes: &[u8]) {
        if bytes.len() >= self.cap {
            self.data.clear();
            self.data.extend(&bytes[bytes.len() - self.cap..]);
            return;
        }
        let overflow = (self.data.len() + bytes.len()).saturating_sub(self.cap);
        self.data.drain(..overflow);
        self.data.extend(bytes);
    }
}

/// `openpty` followed immediately by `FD_CLOEXEC` on BOTH descriptors
/// (`SPEC-006` §5): `openpty(3)` returns inheritable fds, so without this the
/// workload (and any concurrently spawned process) would inherit the master
/// and the original slave above fd 2. The child still gets the slave as its
/// stdio because `dup2` onto 0/1/2 clears close-on-exec on the copies.
pub(crate) fn open_pty_cloexec(size: &Winsize) -> Result<OpenptyResult, TransportError> {
    let pty = openpty(Some(size), None)
        .map_err(|e| TransportError::coded("native_start_failed", e.to_string()))?;
    for fd in [pty.master.as_raw_fd(), pty.slave.as_raw_fd()] {
        fcntl(fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))
            .map_err(|e| TransportError::coded("native_start_failed", e.to_string()))?;
    }
    Ok(pty)
}

pub(crate) struct NativeSession {
    pid: i64,
    input: Mutex<Option<mpsc::Sender<Vec<u8>>>>,
    resize_fd: OwnedFd,
    scrollback: Mutex<Ring>,
    screen: Mutex<Screen>,
    output: broadcast::Sender<Vec<u8>>,
    exited_tx: watch::Sender<bool>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl NativeSession {
    pub(crate) fn start(spec: &StartSpec) -> Result<Arc<Self>, TransportError> {
        let program = spec
            .command
            .first()
            .ok_or_else(|| coded("invalid_interactive_command"))?;
        let rows = if spec.rows == 0 { 40 } else { spec.rows };
        let cols = if spec.cols == 0 { 120 } else { spec.cols };
        let size = Winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let pty = open_pty_cloexec(&size)?;
        let slave = pty.slave;
        let io_err = |e: std::io::Error| TransportError::coded("native_start_failed", e.to_string());
        let mut command = std::process::Command::new(program);
        command
            .args(&spec.command[1..])
            .env_clear()
            .envs(spec.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdin(Stdio::from(slave.try_clone().map_err(io_err)?))
            .stdout(Stdio::from(slave.try_clone().map_err(io_err)?))
            .stderr(Stdio::from(slave))
            .process_group(0);
        if !spec.workdir.as_os_str().is_empty() {
            command.current_dir(&spec.workdir);
        }
        let mut child = command.spawn().map_err(io_err)?;
        // The parent's slave copies are owned by `command` and released with it.
        drop(command);
        let pid = i64::from(child.id());
        let master = std::fs::File::from(pty.master);
        let mut reader = master.try_clone().map_err(io_err)?;
        let mut writer = master.try_clone().map_err(io_err)?;
        let resize_fd = OwnedFd::from(master);
        let (output, _) = broadcast::channel(1024);
        let (exited_tx, _) = watch::channel(false);
        let (input_tx, input_rx) = mpsc::channel::<Vec<u8>>();
        let session = Arc::new(Self {
            pid,
            input: Mutex::new(Some(input_tx)),
            resize_fd,
            scrollback: Mutex::new(Ring {
                data: VecDeque::new(),
                cap: scrollback_bytes(spec.scrollback_lines),
            }),
            screen: Mutex::new(Screen::new(rows, cols)),
            output,
            exited_tx,
        });
        let reader_session = Arc::downgrade(&session);
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 4096];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let Some(session) = reader_session.upgrade() else {
                            break;
                        };
                        let chunk = buf[..n].to_vec();
                        lock(&session.scrollback).push(&chunk);
                        lock(&session.screen).feed(&chunk);
                        let _ = session.output.send(chunk);
                    }
                }
            }
        });
        std::thread::spawn(move || {
            while let Ok(data) = input_rx.recv() {
                if writer.write_all(&data).and_then(|()| writer.flush()).is_err() {
                    break;
                }
            }
        });
        let waiter_session = Arc::downgrade(&session);
        std::thread::spawn(move || {
            let _ = child.wait();
            if let Some(session) = waiter_session.upgrade() {
                // Give the reader a moment to drain the final output burst.
                std::thread::sleep(Duration::from_millis(50));
                let _ = session.exited_tx.send(true);
            }
        });
        Ok(session)
    }

    pub(crate) fn pid(&self) -> i64 {
        self.pid
    }

    pub(crate) fn is_alive(&self) -> bool {
        !*self.exited_tx.borrow()
    }

    pub(crate) fn exited(&self) -> watch::Receiver<bool> {
        self.exited_tx.subscribe()
    }

    pub(crate) fn subscribe(&self) -> broadcast::Receiver<Vec<u8>> {
        self.output.subscribe()
    }

    pub(crate) fn replay(&self) -> Vec<u8> {
        lock(&self.scrollback).data.iter().copied().collect()
    }

    pub(crate) fn capture_screen(&self) -> String {
        lock(&self.screen).text()
    }

    pub(crate) fn write_input(&self, data: &[u8]) -> Result<(), TransportError> {
        if data.is_empty() {
            return Ok(());
        }
        match lock(&self.input).as_ref() {
            Some(tx) if self.is_alive() => tx
                .send(data.to_vec())
                .map_err(|_| coded("native_session_closed")),
            _ => Err(coded("native_session_closed")),
        }
    }

    /// `TIOCSWINSZ` on the master plus `SIGWINCH` to the child's process group.
    pub(crate) fn resize(&self, rows: u16, cols: u16) -> Result<(), TransportError> {
        if rows == 0 || cols == 0 {
            return Err(coded("invalid_window_size"));
        }
        let size = rustix::termios::Winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        rustix::termios::tcsetwinsize(&self.resize_fd, size)
            .map_err(|e| TransportError::coded("resize_failed", e.to_string()))?;
        lock(&self.screen).resize(rows, cols);
        self.signal_group(Signal::SIGWINCH);
        Ok(())
    }

    fn signal_group(&self, signal: Signal) {
        if !self.is_alive() || self.pid <= 1 {
            return;
        }
        if let Ok(raw) = i32::try_from(self.pid) {
            let _ = killpg(Pid::from_raw(raw), signal);
        }
    }

    /// Tier-2 atomic bracketed paste followed by a submitting carriage return.
    pub(crate) async fn paste(&self, text: &str) -> Result<(), TransportError> {
        let trimmed = text.trim_end_matches('\n');
        if !trimmed.is_empty() {
            let mut data = b"\x1b[200~".to_vec();
            data.extend_from_slice(trimmed.as_bytes());
            data.extend_from_slice(b"\x1b[201~");
            self.write_input(&data)?;
            let settle = (150 + trimmed.len() as u64 / 40).min(450);
            tokio::time::sleep(Duration::from_millis(settle)).await;
        }
        self.write_input(b"\r")
    }

    pub(crate) fn send_keys(&self, payload: &str) -> Result<(), TransportError> {
        self.write_input(&translate_keys(payload))
    }

    /// Terminates the PTY child: SIGHUP+SIGTERM to its group, then SIGKILL.
    pub(crate) async fn stop(&self, grace: Duration) -> Result<(), TransportError> {
        let mut exited = self.exited();
        if *exited.borrow() {
            return Ok(());
        }
        self.signal_group(Signal::SIGHUP);
        self.signal_group(Signal::SIGTERM);
        if tokio::time::timeout(grace, exited.wait_for(|e| *e))
            .await
            .is_err()
        {
            self.signal_group(Signal::SIGKILL);
            if tokio::time::timeout(grace, exited.wait_for(|e| *e))
                .await
                .is_err()
            {
                return Err(coded("native_stop_failed"));
            }
        }
        lock(&self.input).take();
        Ok(())
    }
}

/// Translates control-key tokens (`<Down>`, `<Esc>`, `<C-c>`, ...) into bytes;
/// a trailing newline submits with a carriage return.
pub(crate) fn translate_keys(payload: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = payload;
    while !rest.is_empty() {
        if rest.starts_with('<')
            && let Some(end) = rest.find('>') {
                let token = rest[1..end].to_ascii_lowercase();
                let bytes: Option<&[u8]> = match token.as_str() {
                    "down" => Some(b"\x1b[B"),
                    "up" => Some(b"\x1b[A"),
                    "left" => Some(b"\x1b[D"),
                    "right" => Some(b"\x1b[C"),
                    "enter" | "cr" => Some(b"\r"),
                    "esc" | "escape" => Some(b"\x1b"),
                    "tab" => Some(b"\t"),
                    "c-c" | "ctrl-c" => Some(b"\x03"),
                    "c-u" | "ctrl-u" => Some(b"\x15"),
                    "c-d" | "ctrl-d" => Some(b"\x04"),
                    _ => None,
                };
                if let Some(bytes) = bytes {
                    out.extend_from_slice(bytes);
                    rest = &rest[end + 1..];
                    continue;
                }
            }
        let mut chars = rest.chars();
        if let Some(ch) = chars.next() {
            if ch == '\n' {
                out.push(b'\r');
            } else {
                let mut buf = [0u8; 4];
                out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
            }
        }
        rest = chars.as_str();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lists every fd >= 3 that is a terminal, as seen by a `/bin/sh` child.
    const SCAN: &str = "[ -t 0 ] && echo STDIN-IS-TTY; \
        for f in /dev/fd/*; do n=${f##*/}; \
        if [ \"$n\" -ge 3 ] 2>/dev/null && [ -t \"$n\" ]; then echo TTYFD:$n; fi; done; \
        echo FDSCAN-DONE";

    fn winsize() -> Winsize {
        Winsize {
            ws_row: 24,
            ws_col: 200,
            ws_xpixel: 0,
            ws_ypixel: 0,
        }
    }

    // Claim: both descriptors returned by `open_pty_cloexec` carry
    // FD_CLOEXEC, and a NativeSession workload sees zero inherited terminal
    // fds >= 3 while its stdin is the PTY slave (positive control that the
    // scan detects terminals at all). Negative control: the same scan in a
    // child spawned while a raw `openpty` pair (no CLOEXEC) is open does
    // report leaked terminal fds, so the detector can fail.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pty_child_inherits_no_pty_fds() -> Result<(), Box<dyn std::error::Error>> {
        let pty = open_pty_cloexec(&winsize())?;
        for fd in [pty.master.as_raw_fd(), pty.slave.as_raw_fd()] {
            let flags = FdFlag::from_bits_truncate(fcntl(fd, FcntlArg::F_GETFD)?);
            assert!(flags.contains(FdFlag::FD_CLOEXEC), "fd {fd} lacks FD_CLOEXEC");
        }
        drop(pty);

        let spec = StartSpec {
            command: vec!["/bin/sh".to_owned(), "-c".to_owned(), SCAN.to_owned()],
            rows: 24,
            cols: 200,
            scrollback_lines: 1000,
            ..StartSpec::default()
        };
        let session = NativeSession::start(&spec)?;
        let mut exited = session.exited();
        tokio::time::timeout(Duration::from_secs(10), exited.wait_for(|e| *e)).await??;
        let out = String::from_utf8_lossy(&session.replay()).into_owned();
        assert!(out.contains("FDSCAN-DONE"), "scan incomplete: {out:?}");
        assert!(out.contains("STDIN-IS-TTY"), "scan cannot see the slave: {out:?}");
        assert!(!out.contains("TTYFD:"), "PTY fds leaked into the child: {out:?}");

        let raw = openpty(Some(&winsize()), None)?;
        let control = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(SCAN)
            .stdin(Stdio::null())
            .output()?;
        drop(raw);
        let text = String::from_utf8_lossy(&control.stdout);
        assert!(text.contains("FDSCAN-DONE"));
        assert!(text.contains("TTYFD:"), "control spawn should inherit raw openpty fds: {text:?}");
        Ok(())
    }
}
