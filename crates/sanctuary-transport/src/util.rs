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
