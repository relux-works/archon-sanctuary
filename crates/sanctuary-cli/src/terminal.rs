//! Incremental terminal filters and safe raw-terminal lifetime management.
use crate::{CliError, Result};
use nix::sys::termios::{self, SetArg, Termios};
use sanctuary_transport::ControlClient;
use sanctuary_wire::{AttachFrame, WireScrollMode};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::{
    io::{IsTerminal, Read, Write},
    os::fd::{AsFd, AsRawFd, OwnedFd},
    time::{Duration, Instant},
};
use tokio::signal::unix::{SignalKind, signal};

#[derive(Default, Debug)]
struct EscapeScanner {
    state: u8,
    csi: Vec<u8>,
}
impl EscapeScanner {
    // Recognize CSI only outside OSC/DCS/APC/PM/SOS strings. The payload of a
    // terminal title must never be interpreted as a DEC mode change.
    fn feed(&mut self, b: u8) -> Option<Vec<u8>> {
        match self.state {
            0 => {
                if b == 0x1b {
                    self.state = 1;
                }
            }
            1 => match b {
                b'[' => {
                    self.state = 2;
                    self.csi = b"\x1b[".to_vec();
                }
                b']' | b'P' | b'_' | b'^' | b'X' => self.state = 3,
                0x1b => (),
                _ => self.state = 0,
            },
            2 => {
                if self.csi.len() < 1024 {
                    self.csi.push(b);
                } else {
                    self.state = 0;
                    self.csi.clear();
                    return None;
                }
                if (0x40..=0x7e).contains(&b) {
                    self.state = 0;
                    return Some(std::mem::take(&mut self.csi));
                }
                if b == 0x1b {
                    self.state = 1;
                    self.csi.clear();
                }
            }
            3 => match b {
                7 => self.state = 0,
                0x1b => self.state = 4,
                _ => (),
            },
            4 => {
                self.state = if b == b'\\' {
                    0
                } else if b == 0x1b {
                    4
                } else {
                    3
                }
            }
            _ => self.state = 0,
        }
        None
    }
}
fn private_modes(csi: &[u8]) -> Option<(&[u8], u8)> {
    let last = *csi.last()?;
    if csi.starts_with(b"\x1b[?") && matches!(last, b'h' | b'l') {
        let raw = &csi[3..csi.len() - 1];
        if raw.iter().all(|b| b.is_ascii_digit() || *b == b';') {
            return Some((raw, last));
        }
    }
    None
}
fn mode_number(raw: &[u8]) -> Option<u32> {
    std::str::from_utf8(raw).ok()?.parse().ok()
}

pub struct ScrollModeFilter {
    mode: WireScrollMode,
    scanner: EscapeScanner,
    pending: Vec<u8>,
}
impl ScrollModeFilter {
    pub fn new(mode: WireScrollMode) -> Self {
        Self {
            mode,
            scanner: EscapeScanner::default(),
            pending: Vec::new(),
        }
    }
    pub fn filter(&mut self, input: &[u8]) -> Vec<u8> {
        if self.mode == WireScrollMode::Passthrough {
            return input.to_vec();
        }
        let mut out = Vec::new();
        for &b in input {
            let previous = self.scanner.state;
            let csi = self.scanner.feed(b);
            if previous == 0 && b == 0x1b || !self.pending.is_empty() {
                self.pending.push(b);
            } else {
                out.push(b);
            }
            if let Some(csi) = csi {
                if let Some((raw, last)) = private_modes(&csi) {
                    let kept: Vec<_> = raw
                        .split(|b| *b == b';')
                        .filter(|part| {
                            !matches!(
                                mode_number(part),
                                Some(
                                    47 | 1047
                                        | 1049
                                        | 1000
                                        | 1002
                                        | 1003
                                        | 1005
                                        | 1006
                                        | 1007
                                        | 1015
                                        | 1016
                                )
                            )
                        })
                        .collect();
                    if !kept.is_empty() {
                        out.extend_from_slice(b"\x1b[?");
                        for (i, part) in kept.iter().enumerate() {
                            if i > 0 {
                                out.push(b';');
                            }
                            out.extend_from_slice(part);
                        }
                        out.push(last);
                    }
                    self.pending.clear();
                } else {
                    out.append(&mut self.pending);
                }
            } else if (self.scanner.state != 1 && self.scanner.state != 2)
                || self.pending.len() > 1024
            {
                out.append(&mut self.pending);
            }
        }
        out
    }
    pub fn flush(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.pending)
    }
}

#[derive(Debug)]
pub struct DetachFilter {
    chord: Option<(u8, u8)>,
    pending: bool,
}
impl DetachFilter {
    pub fn new(spec: &str) -> Result<Self> {
        let spec = spec.trim().to_ascii_lowercase();
        if spec == "none" || spec == "off" {
            return Ok(Self {
                chord: None,
                pending: false,
            });
        }
        let spec = if spec.is_empty() { "ctrl-] d" } else { &spec };
        let parts = spec.split_whitespace().collect::<Vec<_>>();
        let ctrl = |s: &str| -> Option<u8> {
            let b = s.strip_prefix("ctrl-")?.as_bytes();
            if b.len() == 1 && (b[0].is_ascii_lowercase() || b"[\\]^_".contains(&b[0])) {
                Some(b[0] & 0x1f)
            } else {
                None
            }
        };
        let bad = || CliError::args("invalid_detach_key");
        if parts.is_empty() || parts.len() > 2 {
            return Err(bad());
        }
        let prefix = ctrl(parts[0]).ok_or_else(bad)?;
        let suffix = parts.get(1).copied().unwrap_or("d");
        let suffix = ctrl(suffix)
            .or_else(|| {
                if suffix.len() == 1 && (0x21..=0x7e).contains(&suffix.as_bytes()[0]) {
                    Some(suffix.as_bytes()[0])
                } else {
                    None
                }
            })
            .ok_or_else(bad)?;
        Ok(Self {
            chord: Some((prefix, suffix)),
            pending: false,
        })
    }
    pub fn filter(&mut self, input: &[u8]) -> (Vec<u8>, bool) {
        let Some((prefix, suffix)) = self.chord else {
            return (input.to_vec(), false);
        };
        let mut out = Vec::new();
        for &b in input {
            if self.pending {
                self.pending = false;
                if b == prefix {
                    out.push(prefix);
                } else if b == suffix {
                    return (out, true);
                } else {
                    out.extend_from_slice(&[prefix, b]);
                }
            } else if b == prefix {
                self.pending = true;
            } else {
                out.push(b);
            }
        }
        (out, false)
    }
    pub fn flush(&mut self) -> Vec<u8> {
        if self.pending {
            self.pending = false;
            self.chord.map(|c| vec![c.0]).unwrap_or_default()
        } else {
            Vec::new()
        }
    }
}

/// Time is supplied by the caller, making frame/hold deadlines deterministic
/// in tests. A timer flush is required even when the remote sends no more data.
#[derive(Default)]
pub struct OutputCoalescer {
    scanner: EscapeScanner,
    pending: Vec<u8>,
    in_sync: bool,
    since: Option<Instant>,
    last_flush: Option<Instant>,
}
impl OutputCoalescer {
    pub fn push(&mut self, input: &[u8], now: Instant) -> Vec<u8> {
        if input.is_empty() {
            return Vec::new();
        }
        self.since.get_or_insert(now);
        self.pending.extend_from_slice(input);
        for &b in input {
            if let Some(csi) = self.scanner.feed(b)
                && let Some((params, last)) = private_modes(&csi)
                && params
                    .split(|b| *b == b';')
                    .any(|p| mode_number(p) == Some(2026))
            {
                self.in_sync = last == b'h';
            }
        }
        let cap = if self.in_sync { 256 * 1024 } else { 64 * 1024 };
        let leading = !self.in_sync
            && self.scanner.state == 0
            && self.last_flush.is_none_or(|last| {
                now.saturating_duration_since(last) >= Duration::from_millis(16)
            });
        if leading || self.pending.len() >= cap {
            self.flush(now)
        } else {
            self.tick(now)
        }
    }
    pub fn tick(&mut self, now: Instant) -> Vec<u8> {
        let delay = Duration::from_millis(if self.in_sync { 48 } else { 16 });
        if self
            .since
            .is_some_and(|since| now.saturating_duration_since(since) >= delay)
        {
            self.flush(now)
        } else {
            Vec::new()
        }
    }
    pub fn flush(&mut self, now: Instant) -> Vec<u8> {
        if self.pending.is_empty() {
            return Vec::new();
        }
        self.since = None;
        self.last_flush = Some(now);
        std::mem::take(&mut self.pending)
    }
}

struct RawMode {
    fd: OwnedFd,
    saved: Termios,
}
impl RawMode {
    fn enter(fd: OwnedFd) -> Result<Self> {
        let saved = termios::tcgetattr(&fd).map_err(|e| CliError::runtime(e.to_string()))?;
        let mut raw = saved.clone();
        termios::cfmakeraw(&mut raw);
        termios::tcsetattr(&fd, SetArg::TCSANOW, &raw)
            .map_err(|e| CliError::runtime(e.to_string()))?;
        Ok(Self { fd, saved })
    }
}
impl Drop for RawMode {
    fn drop(&mut self) {
        let _ = termios::tcsetattr(&self.fd, SetArg::TCSANOW, &self.saved);
    }
}
struct RawTerminal {
    raw: Option<RawMode>,
    passthrough: bool,
}
impl RawTerminal {
    fn enter(passthrough: bool) -> Result<Self> {
        let raw = if std::io::stdin().is_terminal() {
            Some(RawMode::enter(
                std::io::stdin().as_fd().try_clone_to_owned()?,
            )?)
        } else {
            None
        };
        Ok(Self { raw, passthrough })
    }
}
impl Drop for RawTerminal {
    fn drop(&mut self) {
        if self.raw.is_some() {
            let _ = std::io::stdout().write_all(b"\x1b[?2026l");
            if self.passthrough {
                let _ = std::io::stdout().write_all(b"\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1005l\x1b[?1006l\x1b[?1007l\x1b[?1015l\x1b[?1016l\x1b[?1049l");
            }
        }
        // raw's Drop restores the exact saved attributes, also on error paths.
    }
}
fn size() -> (u16, u16) {
    rustix::termios::tcgetwinsize(std::io::stdin())
        .ok()
        .filter(|s| s.ws_row > 0 && s.ws_col > 0)
        .map(|s| (s.ws_row, s.ws_col))
        .unwrap_or((24, 80))
}
fn output(bytes: &[u8]) -> Result<()> {
    if !bytes.is_empty() {
        let mut out = std::io::stdout().lock();
        out.write_all(bytes)?;
        out.flush()?;
    }
    Ok(())
}
type InputChunk = std::io::Result<Vec<u8>>;
struct InputReader {
    stop: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl InputReader {
    fn start() -> Result<(tokio::sync::mpsc::Receiver<InputChunk>, Self)> {
        let path = if std::io::stdin().is_terminal() {
            "/dev/tty"
        } else {
            "/dev/stdin"
        };
        let file = std::fs::File::open(path)?;
        let flags = nix::fcntl::OFlag::from_bits_truncate(
            nix::fcntl::fcntl(file.as_raw_fd(), nix::fcntl::FcntlArg::F_GETFL)
                .map_err(|e| CliError::runtime(e.to_string()))?,
        );
        nix::fcntl::fcntl(
            file.as_raw_fd(),
            nix::fcntl::FcntlArg::F_SETFL(flags | nix::fcntl::OFlag::O_NONBLOCK),
        )
        .map_err(|e| CliError::runtime(e.to_string()))?;
        let stop = Arc::new(AtomicBool::new(false));
        let signal = stop.clone();
        let (tx, rx) = tokio::sync::mpsc::channel(16);
        let worker = std::thread::spawn(move || {
            let mut buffer = [0u8; 8192];
            while !signal.load(Ordering::Relaxed) {
                let mut polls = [nix::poll::PollFd::new(
                    file.as_fd(),
                    nix::poll::PollFlags::POLLIN,
                )];
                let next = match nix::poll::poll(&mut polls, 50u16) {
                    Ok(0) => continue,
                    Err(nix::errno::Errno::EINTR) => continue,
                    Err(error) => Err(std::io::Error::from(error)),
                    Ok(_) => match (&file).read(&mut buffer) {
                        Ok(0) => break,
                        Ok(n) => Ok(buffer[..n].to_vec()),
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => continue,
                        Err(error) => Err(error),
                    },
                };
                let failed = next.is_err();
                let mut next = next;
                loop {
                    if signal.load(Ordering::Relaxed) {
                        break;
                    }
                    match tx.try_send(next) {
                        Ok(()) => break,
                        Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => break,
                        Err(tokio::sync::mpsc::error::TrySendError::Full(value)) => {
                            next = value;
                            std::thread::sleep(Duration::from_millis(5));
                        }
                    }
                }
                if failed || tx.is_closed() {
                    break;
                }
            }
            let _ = nix::fcntl::fcntl(file.as_raw_fd(), nix::fcntl::FcntlArg::F_SETFL(flags));
        });
        Ok((
            rx,
            Self {
                stop,
                worker: Some(worker),
            },
        ))
    }
}
impl Drop for InputReader {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
pub async fn attach(
    client: &ControlClient,
    execution: &str,
    mode: WireScrollMode,
    chord: &str,
) -> Result<()> {
    let mut detach = DetachFilter::new(chord)?;
    let (rows, cols) = size();
    let (response, stream) = client.attach_stream(execution, rows, cols).await?;
    if response.code != "ok" {
        return Err(CliError::runtime(response.code));
    }
    let mut winch = signal(SignalKind::window_change())?;
    let mut term = signal(SignalKind::terminate())?;
    let mut hup = signal(SignalKind::hangup())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let _raw = RawTerminal::enter(mode == WireScrollMode::Passthrough)?;
    // Poll a private file handle in a cancellable reader thread. Tokio's
    // current AsyncFd registration requires unsafe, and tokio::io::stdin
    // cannot cancel its blocking read on remote EOF.
    let (mut input, _reader) = InputReader::start()?;
    let (mut stream, mut reader) = stream.into_split();
    let (frames_tx, mut frames) = tokio::sync::mpsc::channel(16);
    let reader_task = tokio::spawn(async move {
        loop {
            let frame = reader.recv_frame().await;
            let done = !matches!(&frame, Ok(Some(_)));
            if frames_tx.send(frame).await.is_err() || done {
                break;
            }
        }
    });
    eprintln!("[haligward-sanctuary] Attached to {execution} (backend=native, detach={chord})");
    let mut scroll = ScrollModeFilter::new(mode);
    let mut coalescer = OutputCoalescer::default();
    let mut timer = tokio::time::interval(Duration::from_millis(8));
    let result: Result<()> = async {
        loop {
            tokio::select! {
                frame = frames.recv() => match frame.transpose()?.flatten() {
                    None => break,
                    Some(frame) => match frame.kind.as_str() {
                        "exit" => break,
                        "output" => output(&coalescer.push(&scroll.filter(&frame.data), Instant::now()))?,
                        _ => return Err(CliError::runtime("invalid_attach_frame")),
                    }
                },
                bytes = input.recv() => {
                    let (data, done) = match bytes {
                        None => (detach.flush(), true),
                        Some(Err(error)) => return Err(error.into()),
                        Some(Ok(bytes)) => detach.filter(&bytes),
                    };
                    if !data.is_empty() { stream.send_frame(&AttachFrame { kind: "input".into(), data: data.into(), ..Default::default() }).await?; }
                    if done { stream.send_frame(&AttachFrame { kind: "detach".into(), ..Default::default() }).await?; eprintln!("[haligward-sanctuary] Detached from {execution} (session still running)."); break; }
                },
                _ = winch.recv() => {
                    let (rows,cols) = size();
                    stream.send_frame(&AttachFrame { kind: "resize".into(), rows, cols, ..Default::default() }).await?;
                },
                _ = term.recv() => break,
                _ = hup.recv() => break,
                _ = interrupt.recv() => break,
                _ = timer.tick() => output(&coalescer.tick(Instant::now()))?,
            }
        }
        Ok(())
    }.await;
    reader_task.abort();
    // Preserve pending output on every exit path, including transport errors.
    output(&coalescer.push(&scroll.flush(), Instant::now()))?;
    output(&coalescer.flush(Instant::now()))?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn raw_mode_restores_new_pty_on_error() -> Result<()> {
        let pty = nix::pty::openpty(None, None).map_err(|e| CliError::runtime(e.to_string()))?;
        let before =
            termios::tcgetattr(&pty.slave).map_err(|e| CliError::runtime(e.to_string()))?;
        let error: Result<()> = (|| {
            let _guard = RawMode::enter(pty.slave.try_clone()?)?;
            let during =
                termios::tcgetattr(&pty.slave).map_err(|e| CliError::runtime(e.to_string()))?;
            assert!(!during.local_flags.contains(termios::LocalFlags::ICANON));
            assert!(!during.local_flags.contains(termios::LocalFlags::ECHO));
            Err(CliError::runtime("simulated_remote_eof"))
        })();
        assert!(error.is_err());
        let after = termios::tcgetattr(&pty.slave).map_err(|e| CliError::runtime(e.to_string()))?;
        assert_eq!(after.input_flags, before.input_flags);
        assert_eq!(after.output_flags, before.output_flags);
        assert_eq!(after.control_flags, before.control_flags);
        assert_eq!(after.control_chars, before.control_chars);
        assert_eq!(termios::cfgetispeed(&after), termios::cfgetispeed(&before));
        assert_eq!(termios::cfgetospeed(&after), termios::cfgetospeed(&before));
        // Darwin sets PENDIN when ICANON is restored, even for an empty PTY.
        // It is pending-input kernel state, not a failure to restore settings.
        assert_eq!(
            after.local_flags - termios::LocalFlags::PENDIN,
            before.local_flags - termios::LocalFlags::PENDIN
        );
        Ok(())
    }
}
