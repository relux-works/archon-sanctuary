//! Small shared helpers: core-verdict error mapping, RFC 3339 time, process probes.

use crate::TransportError;
use sanctuary_core::CoreError;
use sanctuary_wire::{GO_ZERO_TIME, RefusalCode};
use std::{
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

/// Maps a verified-core refusal onto the closed wire refusal code (no parallel map).
pub(crate) fn core_err(error: CoreError) -> TransportError {
    let code = RefusalCode::from(error).as_code();
    TransportError::coded(code, "sanctuary-core refused the transition")
}

pub(crate) fn coded(code: &str) -> TransportError {
    TransportError::coded(code, code)
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

pub(crate) fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

/// Go `time.RFC3339` rendering (second precision, `Z` suffix) of a unix-ms instant.
pub(crate) fn rfc3339_from_ms(ms: u64) -> String {
    let nanos = i128::from(ms / 1000) * 1_000_000_000;
    OffsetDateTime::from_unix_timestamp_nanos(nanos)
        .ok()
        .and_then(|t| t.format(&Rfc3339).ok())
        .unwrap_or_else(|| GO_ZERO_TIME.to_owned())
}

pub(crate) fn now_rfc3339() -> String {
    rfc3339_from_ms(now_ms())
}

/// Parses an RFC 3339 timestamp into unix milliseconds; Go zero time and
/// pre-epoch instants map to `None`.
pub(crate) fn ms_from_rfc3339(value: &str) -> Option<u64> {
    if value.is_empty() || value == GO_ZERO_TIME {
        return None;
    }
    let parsed = OffsetDateTime::parse(value, &Rfc3339).ok()?;
    let ms = parsed.unix_timestamp_nanos() / 1_000_000;
    u64::try_from(ms).ok()
}

pub(crate) fn random_hex(bytes: usize) -> String {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut buf = vec![0u8; bytes];
    if SystemRandom::new().fill(&mut buf).is_err() {
        // Fallback keeps uniqueness (not secrecy) when the OS RNG is unavailable.
        let seed = now_nanos().to_le_bytes();
        for (i, b) in buf.iter_mut().enumerate() {
            *b = seed[i % seed.len()] ^ (i as u8);
        }
    }
    hex::encode(buf)
}

/// `kill(pid, 0)` liveness probe; never signals pid <= 1.
pub(crate) fn pid_alive(pid: i64) -> bool {
    let Ok(raw) = i32::try_from(pid) else {
        return false;
    };
    if raw <= 1 {
        return false;
    }
    matches!(
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(raw), None),
        Ok(()) | Err(nix::errno::Errno::EPERM)
    )
}

/// Parses `ps -axo pid=,ppid=,pgid=,stat=` output into non-zombie `(pid, ppid, pgid)` rows.
pub(crate) fn parse_ps_rows(text: &str) -> Vec<(i64, i64, i64)> {
    let mut rows = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 4 || fields[3].starts_with(['Z', 'z']) {
            continue;
        }
        if let (Ok(pid), Ok(ppid), Ok(pgid)) = (
            fields[0].parse::<i64>(),
            fields[1].parse::<i64>(),
            fields[2].parse::<i64>(),
        ) && pid > 0
        {
            rows.push((pid, ppid, pgid));
        }
    }
    rows
}

fn collect_descendants_from_rows(root: i64, rows: &[(i64, i64, i64)]) -> Vec<(i64, i64)> {
    if root <= 1 {
        return Vec::new();
    }
    let mut children: std::collections::HashMap<i64, Vec<(i64, i64)>> = Default::default();
    for &(pid, ppid, pgid) in rows {
        children.entry(ppid).or_default().push((pid, pgid));
    }
    let mut out = Vec::new();
    let mut queue: std::collections::VecDeque<(i64, i64)> =
        children.get(&root).cloned().unwrap_or_default().into();
    let mut seen = std::collections::HashSet::from([root]);
    while let Some((pid, pgid)) = queue.pop_front() {
        if !seen.insert(pid) {
            continue;
        }
        out.push((pid, pgid));
        if let Some(next) = children.get(&pid) {
            queue.extend(next.iter().copied());
        }
    }
    out
}

/// Synchronous bounded process table snapshot via `ps -axo pid=,ppid=,pgid=,stat=`
/// (zombies excluded, strict 2s deadline + kill/reap on timeout, fallible thread
/// spawn). Returns non-zombie `(pid, pgid)` pairs that EITHER belong to the PTY
/// session (`getsid(pid) == root_sid`, which survives wrapper exit and
/// reparenting to PID 1) OR, when `include_ppid_tree` is true, descend from
/// `root_sid` via `ppid`.
pub(crate) fn session_members_sync(
    root_sid: i64,
    include_ppid_tree: bool,
) -> Result<Vec<(i64, i64)>, String> {
    use std::io::Read;
    if root_sid <= 1 {
        return Ok(Vec::new());
    }
    let Ok(root_raw) = i32::try_from(root_sid) else {
        return Ok(Vec::new());
    };
    let mut child = std::process::Command::new("ps")
        .args(["-axo", "pid=,ppid=,pgid=,stat="])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("ps_spawn_failed:{e}"))?;
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("ps_stdout_missing".to_owned());
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::Builder::new()
        .name("sanctuary-ps-read".to_owned())
        .spawn(move || {
            let mut buf = Vec::new();
            let _ = stdout.read_to_end(&mut buf);
            let _ = tx.send(buf);
        })
        .map_err(|e| {
            let _ = child.kill();
            let _ = child.wait();
            format!("ps_reader_spawn_failed:{e}")
        })?;
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let exited_ok = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("ps_timeout".to_owned());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("ps_wait_failed:{e}"));
            }
        }
    };
    let rem = deadline.saturating_duration_since(std::time::Instant::now());
    let bytes = rx
        .recv_timeout(rem.max(Duration::from_millis(50)))
        .map_err(|_| "ps_read_timeout".to_owned())?;
    let _ = reader.join();
    if !exited_ok {
        return Err("ps_nonzero_exit".to_owned());
    }
    let rows = parse_ps_rows(&String::from_utf8_lossy(&bytes));
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let root_pid_nix = nix::unistd::Pid::from_raw(root_raw);
    for &(pid, _, pgid) in &rows {
        if let Ok(raw_pid) = i32::try_from(pid)
            && raw_pid > 1
            && nix::unistd::getsid(Some(nix::unistd::Pid::from_raw(raw_pid))) == Ok(root_pid_nix)
            && seen.insert(pid)
        {
            out.push((pid, pgid));
        }
    }
    if include_ppid_tree {
        for (pid, pgid) in collect_descendants_from_rows(root_sid, &rows) {
            if seen.insert(pid) {
                out.push((pid, pgid));
            }
        }
    }
    Ok(out)
}

/// Descendant PIDs of `root` via `ps -axo pid=,ppid=,stat=` (zombies excluded).
pub(crate) async fn descendant_pids(root: i64) -> Vec<i64> {
    if root <= 1 {
        return Vec::new();
    }
    let output = tokio::time::timeout(
        Duration::from_secs(2),
        tokio::process::Command::new("ps")
            .args(["-axo", "pid=,ppid=,stat="])
            .kill_on_drop(true)
            .output(),
    )
    .await;
    let Ok(Ok(output)) = output else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&output.stdout);
    let mut children: std::collections::HashMap<i64, Vec<i64>> = Default::default();
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 3 || fields[2].starts_with(['Z', 'z']) {
            continue;
        }
        if let (Ok(pid), Ok(ppid)) = (fields[0].parse::<i64>(), fields[1].parse::<i64>())
            && pid > 0 {
                children.entry(ppid).or_default().push(pid);
            }
    }
    let mut out = Vec::new();
    let mut queue: std::collections::VecDeque<i64> =
        children.get(&root).cloned().unwrap_or_default().into();
    let mut seen = std::collections::HashSet::from([root]);
    while let Some(pid) = queue.pop_front() {
        if !seen.insert(pid) {
            continue;
        }
        out.push(pid);
        if let Some(next) = children.get(&pid) {
            queue.extend(next.iter().copied());
        }
    }
    out
}

/// Last `max` bytes of a log file, lossily decoded.
pub(crate) fn file_tail(path: &Path, max: usize) -> String {
    match std::fs::read(path) {
        Ok(bytes) => {
            let start = bytes.len().saturating_sub(max);
            String::from_utf8_lossy(&bytes[start..]).trim().to_owned()
        }
        Err(_) => String::new(),
    }
}

/// Clamps an `i64` count into `u32` for core counters.
pub(crate) fn clamp_u32(value: i64) -> u32 {
    u32::try_from(value.max(0)).unwrap_or(u32::MAX)
}

/// Stable 64-bit trigger-key fingerprint for the core dedupe guard.
pub(crate) fn trigger_fingerprint(key: &str) -> u64 {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(key.as_bytes());
    let mut first = [0u8; 8];
    first.copy_from_slice(&digest[..8]);
    u64::from_be_bytes(first)
}

/// Resolves once the watched flag becomes `true` (or its sender is dropped).
pub(crate) async fn until_true(rx: &mut tokio::sync::watch::Receiver<bool>) {
    let _ = rx.wait_for(|v| *v).await;
}
