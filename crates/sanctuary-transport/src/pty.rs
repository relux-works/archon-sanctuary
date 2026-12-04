//! Native PTY multiplexer backend (`SPEC-006`): controlling-TTY PTY spawn
//! (`setsid` + `TIOCSCTTY` + `FD_CLOEXEC` via `pty-process`), bounded
//! scrollback, VT screen capture, live attach broadcast, `TIOCSWINSZ` +
//! foreground/descendant `SIGWINCH` resize, Tier-2 atomic bracketed paste, and
//! a clean `stop()` that terminates the full PTY process tree.

use crate::{TransportError, util::coded, vt::Screen};
use nix::{
    sys::signal::{Signal, kill, killpg},
    unistd::Pid,
};
use sanctuary_wire::{Osc7501Event, Osc7501StreamParser, osc7501};
use std::{
    collections::{BTreeSet, VecDeque},
    io::{Read, Write},
    os::fd::OwnedFd,
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};
use tokio::sync::{Notify, broadcast, watch};

pub(crate) const MIN_SCROLLBACK_BYTES: usize = 64 * 1024;
pub(crate) const MAX_SCROLLBACK_BYTES: usize = 16 * 1024 * 1024;
/// Bounded per-session inbound OSC 7501 event queue (drop oldest under flood).
const MAX_OSC_EVENTS: usize = 32;
/// Upper bounds on client-supplied PTY dimensions so an untrusted attach frame
/// (e.g. `65535x65535`) cannot trigger unbounded VT `Screen` allocation.
pub(crate) const MAX_PTY_ROWS: u16 = 500;
pub(crate) const MAX_PTY_COLS: u16 = 1000;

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

/// Opens a controlling-TTY PTY master/slave pair with `FD_CLOEXEC` set on both
/// descriptors (`SPEC-006` §5). `pty-process` sets `FD_CLOEXEC` on the master
/// and opens the slave via `OpenOptions` (which sets `O_CLOEXEC` on Unix).
pub(crate) fn open_pty_cloexec(
    rows: u16,
    cols: u16,
) -> Result<(pty_process::blocking::Pty, pty_process::blocking::Pts), TransportError> {
    let pty_err =
        |e: pty_process::Error| TransportError::coded("native_start_failed", e.to_string());
    let (pty, pts) = pty_process::blocking::open().map_err(pty_err)?;
    pty.resize(pty_process::Size::new(rows, cols))
        .map_err(pty_err)?;
    Ok((pty, pts))
}

#[derive(Default, Clone)]
struct SignalTargets {
    pgids: BTreeSet<i32>,
    pids: BTreeSet<i32>,
}

impl SignalTargets {
    fn is_empty(&self) -> bool {
        self.pgids.is_empty() && self.pids.is_empty()
    }

    /// Sends `signal` only to targets that still belong to `root_sid` (or are
    /// live when `trust_root` is true), preventing signals from hitting a
    /// recycled numeric PGID/PID after leader exit.
    fn send_verified(&self, signal: Signal, root_sid: i32, trust_root: bool) {
        let self_pid = i32::try_from(std::process::id()).unwrap_or(0);
        let self_pgid = nix::unistd::getpgrp().as_raw();
        let expected_sid = Pid::from_raw(root_sid);
        for &pgid in &self.pgids {
            if pgid <= 1 || pgid == self_pgid {
                continue;
            }
            if !trust_root && nix::unistd::getsid(Some(Pid::from_raw(pgid))) != Ok(expected_sid) {
                continue;
            }
            let _ = killpg(Pid::from_raw(pgid), signal);
        }
        for &pid in &self.pids {
            if pid <= 1 || pid == self_pid {
                continue;
            }
            if !trust_root && nix::unistd::getsid(Some(Pid::from_raw(pid))) != Ok(expected_sid) {
                continue;
            }
            let _ = kill(Pid::from_raw(pid), signal);
        }
    }
}

enum PtyInput {
    Bytes(Vec<u8>),
    QueryReply,
}

pub(crate) struct NativeSession {
    pid: i64,
    alive: AtomicBool,
    query_reply_pending: Arc<AtomicBool>,
    input: Mutex<Option<mpsc::Sender<PtyInput>>>,
    resize_fd: OwnedFd,
    scrollback: Mutex<Ring>,
    screen: Mutex<Screen>,
    output: broadcast::Sender<Vec<u8>>,
    exited_tx: watch::Sender<bool>,
    reader_done_tx: watch::Sender<bool>,
    osc_events: Mutex<VecDeque<Osc7501Event>>,
    osc_notify: Arc<Notify>,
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
        let rows = if spec.rows == 0 {
            40
        } else {
            spec.rows.min(MAX_PTY_ROWS)
        };
        let cols = if spec.cols == 0 {
            120
        } else {
            spec.cols.min(MAX_PTY_COLS)
        };
        let (pty, pts) = open_pty_cloexec(rows, cols)?;
        let io_err = |e: std::io::Error| TransportError::coded("native_start_failed", e.to_string());
        let pty_err =
            |e: pty_process::Error| TransportError::coded("native_start_failed", e.to_string());
        let mut std_cmd = std::process::Command::new(program);
        std_cmd
            .args(&spec.command[1..])
            .env_clear()
            .envs(spec.env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        if !spec.workdir.as_os_str().is_empty() {
            std_cmd.current_dir(&spec.workdir);
        }
        let command = pty_process::blocking::Command::from(std_cmd);
        let mut child = command.spawn(pts).map_err(pty_err)?;
        let pid = i64::from(child.id());
        let master_fd: OwnedFd = pty.into();
        let master = std::fs::File::from(master_fd);
        let mut reader = master.try_clone().map_err(io_err)?;
        let mut writer = master.try_clone().map_err(io_err)?;
        let resize_fd = OwnedFd::from(master);
        let (output, _) = broadcast::channel(1024);
        let (exited_tx, _) = watch::channel(false);
        let (reader_done_tx, _) = watch::channel(false);
        let (input_tx, input_rx) = mpsc::channel::<PtyInput>();
        let query_reply_pending = Arc::new(AtomicBool::new(false));
        let session = Arc::new(Self {
            pid,
            alive: AtomicBool::new(true),
            query_reply_pending: query_reply_pending.clone(),
            input: Mutex::new(Some(input_tx)),
            resize_fd,
            scrollback: Mutex::new(Ring {
                data: VecDeque::new(),
                cap: scrollback_bytes(spec.scrollback_lines),
            }),
            screen: Mutex::new(Screen::new(rows, cols)),
            output,
            exited_tx,
            reader_done_tx,
            osc_events: Mutex::new(VecDeque::new()),
            osc_notify: Arc::new(Notify::new()),
        });
        let reader_session = Arc::downgrade(&session);
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 4096];
            let mut osc_parser = Osc7501StreamParser::new();
            let mut parsed = Vec::new();
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => {
                        if let Some(session) = reader_session.upgrade() {
                            let _ = session.reader_done_tx.send_replace(true);
                            session.osc_notify.notify_one();
                        }
                        break;
                    }
                    Ok(n) => {
                        let Some(session) = reader_session.upgrade() else {
                            break;
                        };
                        let chunk = buf[..n].to_vec();
                        lock(&session.screen).feed(&chunk);
                        {
                            let mut sb = lock(&session.scrollback);
                            sb.push(&chunk);
                            let _ = session.output.send(chunk.clone());
                        }
                        osc_parser.feed(&chunk, &mut parsed);
                        if !parsed.is_empty() {
                            let mut reply_query = false;
                            let mut had_report = false;
                            {
                                let mut q = lock(&session.osc_events);
                                for ev in parsed.drain(..) {
                                    if matches!(ev, Osc7501Event::Query) {
                                        reply_query = true;
                                        continue;
                                    }
                                    if q.len() >= MAX_OSC_EVENTS {
                                        q.pop_front();
                                    }
                                    q.push_back(ev);
                                    had_report = true;
                                }
                            }
                            if reply_query {
                                session.enqueue_query_reply();
                            }
                            if had_report {
                                session.osc_notify.notify_one();
                            }
                        }
                    }
                }
            }
        });
        std::thread::spawn(move || {
            while let Ok(item) = input_rx.recv() {
                let res = match item {
                    PtyInput::Bytes(data) => {
                        writer.write_all(&data).and_then(|()| writer.flush())
                    }
                    PtyInput::QueryReply => {
                        let r = writer
                            .write_all(osc7501::CAPABILITY_REPLY.as_bytes())
                            .and_then(|()| writer.flush());
                        query_reply_pending.store(false, Ordering::Release);
                        r
                    }
                };
                if res.is_err() {
                    query_reply_pending.store(false, Ordering::Release);
                    break;
                }
            }
        });
        let waiter_session = Arc::downgrade(&session);
        std::thread::spawn(move || {
            let _ = child.wait();
            if let Some(session) = waiter_session.upgrade() {
                // Mark dead immediately after reaping so subsequent resize/stop
                // calls never signal a recycled PID during the 50ms output drain.
                session.alive.store(false, Ordering::Release);
                // Give the reader a moment to drain the final output burst.
                std::thread::sleep(Duration::from_millis(50));
                // `send_replace` persists the exit even when zero receivers exist.
                let _ = session.exited_tx.send_replace(true);
            }
        });
        Ok(session)
    }

    pub(crate) fn pid(&self) -> i64 {
        self.pid
    }

    pub(crate) fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire) && !*self.exited_tx.borrow()
    }

    pub(crate) fn exited(&self) -> watch::Receiver<bool> {
        self.exited_tx.subscribe()
    }

    pub(crate) fn reader_done(&self) -> watch::Receiver<bool> {
        self.reader_done_tx.subscribe()
    }

    pub(crate) fn osc_notify(&self) -> Arc<Notify> {
        self.osc_notify.clone()
    }

    pub(crate) fn drain_osc_events(&self) -> Vec<Osc7501Event> {
        let mut q = lock(&self.osc_events);
        q.drain(..).collect()
    }

    /// Bounded single-slot capability query reply admission: at most ONE
    /// `QueryReply` can be in flight at any time so a child flooding
    /// `ESC ] 7501 ; ? ESC \` without reading stdin can never grow memory
    /// unboundedly.
    fn enqueue_query_reply(&self) {
        if self.query_reply_pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let sent = match lock(&self.input).as_ref() {
            Some(tx) if self.is_alive() => tx.send(PtyInput::QueryReply).is_ok(),
            _ => false,
        };
        if !sent {
            self.query_reply_pending.store(false, Ordering::Release);
        }
    }

    /// Atomically captures scrollback replay and subscribes to subsequent live
    /// output so post-attach resize redraws are neither dropped nor duplicated.
    pub(crate) fn attach_snapshot(&self) -> (Vec<u8>, broadcast::Receiver<Vec<u8>>) {
        let sb = lock(&self.scrollback);
        (sb.data.iter().copied().collect(), self.output.subscribe())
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
                .send(PtyInput::Bytes(data.to_vec()))
                .map_err(|_| coded("native_session_closed")),
            _ => Err(coded("native_session_closed")),
        }
    }

    /// `TIOCSWINSZ` on the master plus explicit `SIGWINCH` delivery to the
    /// controlling-TTY foreground PGID, the session leader PGID, and any
    /// descendant process groups spawned by wrapper commands.
    pub(crate) fn resize(&self, rows: u16, cols: u16) -> Result<(), TransportError> {
        if rows == 0 || cols == 0 || rows > MAX_PTY_ROWS || cols > MAX_PTY_COLS {
            return Err(coded("invalid_window_size"));
        }
        let size = rustix::termios::Winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        {
            // Hold `screen` across `tcsetwinsize` + `screen.resize` so the
            // reader thread cannot parse the immediate kernel-triggered
            // SIGWINCH redraw under the stale dimensions.
            let mut screen = lock(&self.screen);
            rustix::termios::tcsetwinsize(&self.resize_fd, size)
                .map_err(|e| TransportError::coded("resize_failed", e.to_string()))?;
            screen.resize(rows, cols);
        }
        self.signal_tree(Signal::SIGWINCH);
        Ok(())
    }

    pub(crate) fn signal_winch(&self) {
        self.signal_tree(Signal::SIGWINCH);
    }

    fn collect_signal_targets(&self) -> Result<SignalTargets, String> {
        let fg = if self.is_alive() {
            rustix::termios::tcgetpgrp(&self.resize_fd).ok()
        } else {
            None
        };
        collect_targets_from_parts(self.pid, self.is_alive(), fg)
    }

    fn signal_tree(&self, signal: Signal) {
        let Ok(root_sid) = i32::try_from(self.pid) else {
            return;
        };
        if root_sid <= 1 {
            return;
        }
        let alive = self.is_alive();
        match self.collect_signal_targets() {
            Ok(targets) => targets.send_verified(signal, root_sid, alive),
            Err(_) => {
                // Fallback when `ps` is unavailable: still signal foreground +
                // root PGID while the session leader is alive.
                let mut fallback = SignalTargets::default();
                let self_pgid = nix::unistd::getpgrp().as_raw();
                if alive {
                    if let Ok(fg) = rustix::termios::tcgetpgrp(&self.resize_fd) {
                        let raw = fg.as_raw_nonzero().get();
                        if raw > 1 && raw != self_pgid {
                            fallback.pgids.insert(raw);
                        }
                    }
                    if root_sid != self_pgid {
                        fallback.pgids.insert(root_sid);
                    }
                }
                fallback.send_verified(signal, root_sid, alive);
            }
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

    /// Terminates the full PTY process tree and any surviving session members
    /// (`getsid(pid) == self.pid`), including separate-PGID descendants that
    /// outlived an already-exited wrapper, without blocking Tokio workers or
    /// signaling recycled PIDs/PGIDs.
    pub(crate) async fn stop(&self, grace: Duration) -> Result<(), TransportError> {
        let mut exited = self.exited();
        let Ok(root_sid) = i32::try_from(self.pid) else {
            lock(&self.input).take();
            return Ok(());
        };
        if root_sid <= 1 {
            lock(&self.input).take();
            return Ok(());
        }
        let scan = |pid: i64, alive: bool, fg: Option<rustix::termios::Pid>| async move {
            tokio::task::spawn_blocking(move || collect_targets_from_parts(pid, alive, fg))
                .await
                .map_err(|e| TransportError::coded("native_stop_failed", e.to_string()))?
                .map_err(|e| TransportError::coded("native_stop_failed", e))
        };

        let alive_before = self.is_alive();
        let fg_before = alive_before
            .then(|| rustix::termios::tcgetpgrp(&self.resize_fd).ok())
            .flatten();
        let initial = scan(self.pid, alive_before, fg_before).await?;
        if *exited.borrow() && initial.is_empty() {
            lock(&self.input).take();
            return Ok(());
        }

        initial.send_verified(Signal::SIGHUP, root_sid, alive_before);
        initial.send_verified(Signal::SIGTERM, root_sid, alive_before);

        let deadline = tokio::time::Instant::now() + grace;
        if !*exited.borrow() {
            let _ = tokio::time::timeout_at(deadline, exited.wait_for(|e| *e)).await;
        }
        let mut remaining = loop {
            let alive_now = self.is_alive();
            let fg_now = alive_now
                .then(|| rustix::termios::tcgetpgrp(&self.resize_fd).ok())
                .flatten();
            let live = scan(self.pid, alive_now, fg_now).await?;
            if live.is_empty() || tokio::time::Instant::now() >= deadline {
                break live;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        };

        if !*exited.borrow() || !remaining.is_empty() {
            let alive_now = self.is_alive();
            // Send SIGKILL to verified live session/descendant targets (plus
            // any initial targets that STILL verify getsid == root_sid).
            remaining.send_verified(Signal::SIGKILL, root_sid, alive_now);
            initial.send_verified(Signal::SIGKILL, root_sid, false);
            let kill_deadline = tokio::time::Instant::now() + grace;
            if !*exited.borrow()
                && tokio::time::timeout_at(kill_deadline, exited.wait_for(|e| *e))
                    .await
                    .is_err()
            {
                return Err(coded("native_stop_failed"));
            }
            loop {
                let live = scan(self.pid, self.is_alive(), None).await?;
                if live.is_empty() {
                    break;
                }
                if tokio::time::Instant::now() >= kill_deadline {
                    remaining = live;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            if !remaining.is_empty() && !scan(self.pid, self.is_alive(), None).await?.is_empty() {
                return Err(coded("native_stop_failed"));
            }
        }
        lock(&self.input).take();
        Ok(())
    }
}

fn collect_targets_from_parts(
    root_pid: i64,
    alive: bool,
    fg: Option<rustix::termios::Pid>,
) -> Result<SignalTargets, String> {
    let mut targets = SignalTargets::default();
    if root_pid <= 1 {
        return Ok(targets);
    }
    let self_pid = i32::try_from(std::process::id()).unwrap_or(0);
    let self_pgid = nix::unistd::getpgrp().as_raw();
    if alive {
        if let Some(fg) = fg {
            let raw = fg.as_raw_nonzero().get();
            if raw > 1 && raw != self_pgid {
                targets.pgids.insert(raw);
            }
        }
        if let Ok(raw) = i32::try_from(root_pid)
            && raw > 1
            && raw != self_pgid
        {
            targets.pgids.insert(raw);
        }
    }
    // Always scan session members (getsid == root_pid) so surviving children
    // are still found after the session leader exits; include ppid tree while
    // the leader is alive so children that called setsid() are also caught.
    for (dpid, dpgid) in crate::util::session_members_sync(root_pid, alive)? {
        if let Ok(raw_pgid) = i32::try_from(dpgid)
            && raw_pgid > 1
            && raw_pgid != self_pgid
            && (alive
                || nix::unistd::getsid(Some(Pid::from_raw(raw_pgid))).ok()
                    == i32::try_from(root_pid).ok().map(Pid::from_raw))
        {
            targets.pgids.insert(raw_pgid);
        } else if let Ok(raw_pid) = i32::try_from(dpid)
            && raw_pid > 1
            && raw_pid != self_pid
        {
            targets.pids.insert(raw_pid);
        }
    }
    Ok(targets)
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
    use nix::{
        fcntl::{FcntlArg, FdFlag, fcntl},
        pty::{Winsize, openpty},
    };
    use std::{os::fd::AsRawFd, process::Stdio};

    /// Lists every fd >= 3 that is a terminal, as seen by a `/bin/sh` child,
    /// and verifies controlling-TTY access (`/dev/tty`, `TTY`, `TPGID`).
    const SCAN: &str = "[ -t 0 ] && echo STDIN-IS-TTY; \
        : </dev/tty && echo HAS-CTTY; \
        ps -o tty=,tpgid= -p $$ | awk '{print \"PS:\" $1 \":\" $2}'; \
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
    // FD_CLOEXEC, and a NativeSession workload gets a real controlling
    // terminal (setsid + TIOCSCTTY, non-`??` TTY, TPGID > 0) with zero
    // inherited terminal fds >= 3. Negative control: raw `openpty` (no CLOEXEC)
    // does report leaked terminal fds, so the detector can fail.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pty_child_inherits_no_pty_fds() -> Result<(), Box<dyn std::error::Error>> {
        let (pty, pts) = open_pty_cloexec(24, 200)?;
        for fd in [pty.as_raw_fd(), pts.as_raw_fd()] {
            let flags = FdFlag::from_bits_truncate(fcntl(fd, FcntlArg::F_GETFD)?);
            assert!(flags.contains(FdFlag::FD_CLOEXEC), "fd {fd} lacks FD_CLOEXEC");
        }
        drop(pts);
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
        assert!(out.contains("HAS-CTTY"), "child lacks controlling /dev/tty: {out:?}");
        let ps_line = out
            .lines()
            .find_map(|line| line.trim().strip_prefix("PS:"))
            .ok_or("missing PS line")?;
        let mut parts = ps_line.split(':');
        let tty = parts.next().unwrap_or("");
        let tpgid: i64 = parts.next().unwrap_or("0").trim().parse().unwrap_or(0);
        assert!(
            !tty.is_empty() && tty != "??" && tty != "?",
            "child lacks controlling TTY name: {ps_line:?} in {out:?}"
        );
        assert!(tpgid > 0, "child TPGID must be > 0, got {tpgid} in {out:?}");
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

    // Regression test for BUG-003 (P0-A): a wrapper child spawns a nested TUI
    // child in a SEPARATE process group (child_pgid != wrapper_pgid, matching
    // `haligward run` -> `agy`). The nested child must inherit a real
    // controlling terminal, receive SIGWINCH and read updated TIOCGWINSZ on
    // both initial resize (45x201) and live resize (60x220), and be cleanly
    // terminated by `stop()`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pty_nested_separate_pgid_child_receives_sigwinch_and_winsize()
    -> Result<(), Box<dyn std::error::Error>> {
        let script = r#"
import fcntl, os, signal, struct, subprocess, sys, termios, time

def winsize():
    buf = fcntl.ioctl(0, termios.TIOCGWINSZ, b'\x00' * 8)
    r, c, _, _ = struct.unpack('HHHH', buf)
    return r, c

pid = os.fork()
if pid == 0:
    os.setpgrp()
    # Verify /dev/tty controlling terminal is openable in the nested child.
    fd = os.open('/dev/tty', os.O_RDONLY)
    os.close(fd)
    def on_winch(_sig, _frame):
        r, c = winsize()
        sys.stdout.write(f'WINCH:{r}x{c}\n')
        sys.stdout.flush()
    signal.signal(signal.SIGWINCH, on_winch)
    r, c = winsize()
    ps = subprocess.check_output(
        ['ps', '-o', 'tty=,tpgid=', '-p', str(os.getpid())], text=True
    ).strip().split()
    tty = ps[0] if len(ps) > 0 else '??'
    tpgid = ps[1] if len(ps) > 1 else '0'
    sys.stdout.write(
        f'NESTED:{os.getpid()}:{os.getpgrp()}:{os.getppid()}:{tty}:{tpgid}:{r}x{c}\n'
    )
    sys.stdout.flush()
    while True:
        time.sleep(10)
else:
    os.waitpid(pid, 0)
"#;
        let spec = StartSpec {
            command: vec!["python3".to_owned(), "-u".to_owned(), "-c".to_owned(), script.to_owned()],
            env: std::env::vars().collect(),
            rows: 40,
            cols: 120,
            scrollback_lines: 1000,
            ..StartSpec::default()
        };
        let session = NativeSession::start(&spec)?;
        let (initial, mut rx) = session.attach_snapshot();
        let mut collected = String::from_utf8_lossy(&initial).into_owned();

        async fn wait_for(
            needle: &str,
            buf: &mut String,
            rx: &mut broadcast::Receiver<Vec<u8>>,
        ) -> Result<(), String> {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            while !buf.contains(needle) {
                let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
                if rem.is_zero() {
                    return Err(format!("timed out waiting for {needle:?}; output={buf:?}"));
                }
                match tokio::time::timeout(rem, rx.recv()).await {
                    Ok(Ok(chunk)) => buf.push_str(&String::from_utf8_lossy(&chunk)),
                    Ok(Err(broadcast::error::RecvError::Lagged(_))) => {}
                    Ok(Err(broadcast::error::RecvError::Closed)) => {
                        return Err(format!(
                            "channel closed waiting for {needle:?}; output={buf:?}"
                        ));
                    }
                    Err(_) => {
                        return Err(format!("timed out waiting for {needle:?}; output={buf:?}"));
                    }
                }
            }
            Ok(())
        }

        wait_for("40x120", &mut collected, &mut rx).await?;
        let nested_line = collected
            .lines()
            .find_map(|l| l.trim().strip_prefix("NESTED:"))
            .ok_or_else(|| format!("missing NESTED line: {collected:?}"))?
            .to_owned();
        let fields: Vec<&str> = nested_line.split(':').collect();
        assert_eq!(fields.len(), 6, "bad NESTED line: {nested_line:?}");
        let nested_pid: i64 = fields[0].parse()?;
        let nested_pgid: i64 = fields[1].parse()?;
        let wrapper_pid: i64 = fields[2].parse()?;
        let tty = fields[3];
        let tpgid: i64 = fields[4].parse()?;
        assert_eq!(wrapper_pid, session.pid());
        assert_ne!(
            nested_pgid, wrapper_pid,
            "nested child must be in a separate PGID"
        );
        assert!(
            !tty.is_empty() && tty != "??" && tty != "?",
            "nested child lacks controlling TTY: {nested_line:?}"
        );
        assert!(tpgid > 0, "nested child TPGID must be > 0: {nested_line:?}");

        // Initial attach-style resize: 40x120 -> 45x201.
        session.resize(45, 201)?;
        wait_for("WINCH:45x201", &mut collected, &mut rx).await?;

        // Live resize: 45x201 -> 60x220.
        session.resize(60, 220)?;
        wait_for("WINCH:60x220", &mut collected, &mut rx).await?;

        // Clean stop must terminate BOTH wrapper and separate-PGID nested child.
        session.stop(Duration::from_secs(2)).await?;
        let stop_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while crate::util::pid_alive(nested_pid)
            && tokio::time::Instant::now() < stop_deadline
        {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            !crate::util::pid_alive(nested_pid),
            "nested separate-PGID child {nested_pid} survived stop()"
        );
        Ok(())
    }

    // Regression test: `stop()` must still SIGKILL a resistant separate-PGID
    // descendant that ignores SIGHUP+SIGTERM even if the wrapper exits
    // immediately on SIGTERM (reparenting the descendant before escalation).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pty_stop_kills_resistant_separate_pgid_child_after_wrapper_exits()
    -> Result<(), Box<dyn std::error::Error>> {
        let script = r#"
import os, signal, sys, time
pid = os.fork()
if pid == 0:
    os.setpgrp()
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    signal.signal(signal.SIGHUP, signal.SIG_IGN)
    sys.stdout.write(f'RESISTANT:{os.getpid()}:{os.getpgrp()}\n')
    sys.stdout.flush()
    while True:
        time.sleep(10)
else:
    # Wrapper dies immediately on SIGTERM, reparenting the resistant child.
    os.waitpid(pid, 0)
"#;
        let spec = StartSpec {
            command: vec![
                "python3".to_owned(),
                "-u".to_owned(),
                "-c".to_owned(),
                script.to_owned(),
            ],
            env: std::env::vars().collect(),
            rows: 24,
            cols: 80,
            scrollback_lines: 1000,
            ..StartSpec::default()
        };
        let session = NativeSession::start(&spec)?;
        let (initial, mut rx) = session.attach_snapshot();
        let mut out = String::from_utf8_lossy(&initial).into_owned();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !out.contains("RESISTANT:") {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            assert!(!rem.is_zero(), "timed out waiting for RESISTANT: {out:?}");
            if let Ok(Ok(chunk)) = tokio::time::timeout(rem, rx.recv()).await {
                out.push_str(&String::from_utf8_lossy(&chunk));
            }
        }
        let line = out
            .lines()
            .find_map(|l| l.trim().strip_prefix("RESISTANT:"))
            .ok_or("missing RESISTANT line")?;
        let resistant_pid: i64 = line.split(':').next().unwrap_or("0").parse()?;
        assert!(resistant_pid > 1);

        session.stop(Duration::from_millis(300)).await?;
        assert!(
            !crate::util::pid_alive(resistant_pid),
            "resistant separate-PGID child {resistant_pid} survived stop() after wrapper exit"
        );
        Ok(())
    }

    // Regression test: oversized client resize frames (e.g. 65535x65535) must
    // fail closed with `invalid_window_size` before allocating a multi-GiB VT.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pty_resize_rejects_oversized_dimensions() -> Result<(), Box<dyn std::error::Error>> {
        let spec = StartSpec {
            command: vec!["/bin/sh".to_owned(), "-c".to_owned(), "sleep 5".to_owned()],
            rows: 24,
            cols: 80,
            scrollback_lines: 1000,
            ..StartSpec::default()
        };
        let session = NativeSession::start(&spec)?;
        let err = session.resize(u16::MAX, u16::MAX).err().ok_or("expected error")?;
        assert_eq!(err.code(), "invalid_window_size");
        let err_zero = session.resize(0, 80).err().ok_or("expected error")?;
        assert_eq!(err_zero.code(), "invalid_window_size");
        session.stop(Duration::from_secs(2)).await?;
        Ok(())
    }

    // Regression test: when the PTY session leader wrapper exits ON ITS OWN
    // leaving a separate-PGID child behind (`job &; exit`), `stop()` must NOT
    // return early on `exited == true` — it must still find and terminate the
    // surviving session member via `getsid(pid) == root_pid`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pty_stop_kills_orphan_after_wrapper_exits_on_its_own()
    -> Result<(), Box<dyn std::error::Error>> {
        let script = r#"
import os, signal, sys, time
pid = os.fork()
if pid == 0:
    signal.signal(signal.SIGTTOU, signal.SIG_IGN)
    signal.signal(signal.SIGHUP, signal.SIG_IGN)
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    os.setpgrp()
    sys.stdout.write(f'ORPHAN:{os.getpid()}:{os.getpgrp()}:{os.getsid(0)}\n')
    sys.stdout.flush()
    while True:
        time.sleep(10)
else:
    time.sleep(0.15)
    os._exit(0)
"#;
        let spec = StartSpec {
            command: vec![
                "python3".to_owned(),
                "-u".to_owned(),
                "-c".to_owned(),
                script.to_owned(),
            ],
            env: std::env::vars().collect(),
            rows: 24,
            cols: 80,
            scrollback_lines: 1000,
            ..StartSpec::default()
        };
        let session = NativeSession::start(&spec)?;
        let (initial, mut rx) = session.attach_snapshot();
        let mut out = String::from_utf8_lossy(&initial).into_owned();
        let mut exited = session.exited();
        tokio::time::timeout(Duration::from_secs(10), exited.wait_for(|e| *e)).await??;
        while !out.contains("ORPHAN:") {
            match tokio::time::timeout(Duration::from_secs(2), rx.recv()).await {
                Ok(Ok(chunk)) => out.push_str(&String::from_utf8_lossy(&chunk)),
                _ => break,
            }
        }
        let line = out
            .lines()
            .find_map(|l| l.trim().strip_prefix("ORPHAN:"))
            .ok_or_else(|| format!("missing ORPHAN line: {out:?}"))?;
        let orphan_pid: i64 = line.split(':').next().unwrap_or("0").parse()?;
        assert!(orphan_pid > 1);
        assert!(
            crate::util::pid_alive(orphan_pid),
            "orphan should still be alive after wrapper exited on its own"
        );

        session.stop(Duration::from_millis(300)).await?;
        assert!(
            !crate::util::pid_alive(orphan_pid),
            "orphan separate-PGID child {orphan_pid} survived stop() after wrapper self-exit"
        );
        Ok(())
    }
}
