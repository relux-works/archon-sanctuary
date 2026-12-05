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
    if root_sid <= 1 {
        return Ok(Vec::new());
    }
    let Ok(root_raw) = i32::try_from(root_sid) else {
        return Ok(Vec::new());
    };
    let bytes = run_ps_bounded(&["-axo", "pid=,ppid=,pgid=,stat="], &[])?;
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

/// Maximum bytes read from `ps` stdout (1 MiB) so a misbehaving child cannot OOM.
const MAX_PS_OUTPUT_BYTES: u64 = 1024 * 1024;

fn ps_binary() -> &'static str {
    for candidate in ["/bin/ps", "/usr/bin/ps"] {
        if Path::new(candidate).is_file() {
            return candidate;
        }
    }
    "ps"
}

/// Runs `ps <args>` synchronously with a strict 2s deadline: clean environment,
/// absolute `/bin/ps` when present, stdin closed, stderr discarded, bounded
/// 1 MiB stdout read, child killed and reaped on timeout or wait failure, and
/// reader thread spawned fallibly. A non-zero exit is an error.
fn run_ps_bounded(args: &[&str], envs: &[(&str, &str)]) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut command = std::process::Command::new(ps_binary());
    command
        .env_clear()
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    for (key, value) in envs {
        command.env(key, value);
    }
    let mut child = command.spawn().map_err(|e| format!("ps_spawn_failed:{e}"))?;
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("ps_stdout_missing".to_owned());
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::Builder::new()
        .name("sanctuary-ps-read".to_owned())
        .spawn(move || {
            let mut buf = Vec::new();
            let _ = stdout.take(MAX_PS_OUTPUT_BYTES).read_to_end(&mut buf);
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
    Ok(bytes)
}

/// Live identity of a local process: owning uid, UTC start instant, and on
/// Linux an optional clock-step-immune `linux:<boot_id>:<start_ticks>` token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProcessIdentity {
    pub(crate) uid: u32,
    pub(crate) start_epoch_secs: i64,
    pub(crate) linux_boot_token: Option<String>,
}

/// Three-valued result of probing a local PID so probe failures never collapse
/// silently into confirmed process death.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProcessProbe {
    Dead,
    Alive(ProcessIdentity),
    Unavailable(String),
}

/// Three-valued runner liveness verdict used by `doctor` and `list`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RunnerLiveness {
    Alive,
    Dead,
    Unverifiable(String),
}

/// Allowed skew between a recorded start instant and the live one: `ps`
/// truncates `lstart` to whole seconds.
const START_TOLERANCE_SECS: i64 = 2;
const START_TOLERANCE_ABS: u64 = 2;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const LINUX_USER_HZ: u64 = 100;

fn month_from_abbrev(value: &str) -> Option<time::Month> {
    use time::Month;
    Some(match value {
        "Jan" => Month::January,
        "Feb" => Month::February,
        "Mar" => Month::March,
        "Apr" => Month::April,
        "May" => Month::May,
        "Jun" => Month::June,
        "Jul" => Month::July,
        "Aug" => Month::August,
        "Sep" => Month::September,
        "Oct" => Month::October,
        "Nov" => Month::November,
        "Dec" => Month::December,
        _ => return None,
    })
}

/// Parses C-locale `lstart` fields (`Fri Dec  4 21:54:50 2026`, already split)
/// as a UTC instant; the weekday must agree with the date.
fn parse_lstart_utc(fields: &[&str]) -> Option<i64> {
    let [weekday, month, day, hms, year] = fields else {
        return None;
    };
    let month = month_from_abbrev(month)?;
    let day = day.parse::<u8>().ok()?;
    let year = year.parse::<i32>().ok()?;
    let mut clock = hms.split(':');
    let hour = clock.next()?.parse::<u8>().ok()?;
    let minute = clock.next()?.parse::<u8>().ok()?;
    let second = clock.next()?.parse::<u8>().ok()?;
    if clock.next().is_some() {
        return None;
    }
    let date = time::Date::from_calendar_date(year, month, day).ok()?;
    let expected_weekday = match date.weekday() {
        time::Weekday::Monday => "Mon",
        time::Weekday::Tuesday => "Tue",
        time::Weekday::Wednesday => "Wed",
        time::Weekday::Thursday => "Thu",
        time::Weekday::Friday => "Fri",
        time::Weekday::Saturday => "Sat",
        time::Weekday::Sunday => "Sun",
    };
    if *weekday != expected_weekday {
        return None;
    }
    let clock = time::Time::from_hms(hour, minute, second).ok()?;
    Some(
        time::PrimitiveDateTime::new(date, clock)
            .assume_utc()
            .unix_timestamp(),
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PsParse {
    Identity(ProcessIdentity),
    Zombie,
    Malformed,
}

/// Parses one `TZ=UTC0 LC_ALL=C ps -o uid=,stat=,lstart=` row, distinguishing
/// zombies (`PsParse::Zombie`) from malformed/missing rows (`PsParse::Malformed`).
pub(crate) fn parse_ps_identity_classified(line: &str) -> PsParse {
    let mut rows = line.lines().map(str::trim).filter(|l| !l.is_empty());
    let Some(row) = rows.next() else {
        return PsParse::Malformed;
    };
    if rows.next().is_some() {
        return PsParse::Malformed;
    }
    let fields: Vec<&str> = row.split_whitespace().collect();
    let [uid, stat, lstart @ ..] = fields.as_slice() else {
        return PsParse::Malformed;
    };
    if stat.starts_with(['Z', 'z']) {
        return PsParse::Zombie;
    }
    let (Ok(uid), Some(start_epoch_secs)) = (uid.parse::<u32>(), parse_lstart_utc(lstart)) else {
        return PsParse::Malformed;
    };
    PsParse::Identity(ProcessIdentity {
        uid,
        start_epoch_secs,
        linux_boot_token: None,
    })
}

/// Parses `/proc/<pid>/stat` into `(state_char, starttime_ticks)`, locating the
/// last `)` so process names containing spaces or parentheses never break parsing.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn parse_linux_proc_stat(stat: &str) -> Option<(char, u64)> {
    let close = stat.rfind(')')?;
    let rest = stat.get(close + 1..)?.trim_start();
    let mut fields = rest.split_whitespace();
    let state = fields.next()?.chars().next()?;
    // Field 3 is `state` (index 0 after ')'); field 22 (`starttime`) is index 19.
    let starttime = fields.nth(18)?.parse::<u64>().ok()?;
    Some((state, starttime))
}

/// Extracts effective UID (second column of `Uid:`) from `/proc/<pid>/status`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn parse_linux_proc_status_euid(status: &str) -> Option<u32> {
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            let mut cols = rest.split_whitespace();
            let _ruid = cols.next()?;
            return cols.next()?.parse::<u32>().ok();
        }
    }
    None
}

/// Extracts `btime <unix_secs>` from `/proc/stat`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn parse_linux_btime(proc_stat: &str) -> Option<i64> {
    for line in proc_stat.lines() {
        if let Some(rest) = line.strip_prefix("btime ") {
            return rest.trim().parse::<i64>().ok();
        }
    }
    None
}

/// Formats a clock-step-immune Linux process start token from boot_id + ticks.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn format_linux_boot_token(boot_id: &str, start_ticks: u64) -> Option<String> {
    let boot = boot_id.trim();
    if boot.is_empty() || !boot.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return None;
    }
    Some(format!("linux:{boot}:{start_ticks}"))
}

#[cfg(target_os = "linux")]
fn probe_linux_proc(raw: i32) -> ProcessProbe {
    let stat_path = format!("/proc/{raw}/stat");
    let stat = match std::fs::read_to_string(&stat_path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return ProcessProbe::Dead,
        Err(e) => return ProcessProbe::Unavailable(format!("proc_stat_read:{e}")),
    };
    let Some((state, start_ticks)) = parse_linux_proc_stat(&stat) else {
        return ProcessProbe::Unavailable("proc_stat_parse_failed".to_owned());
    };
    if matches!(state, 'Z' | 'z' | 'X' | 'x') {
        return ProcessProbe::Dead;
    }
    let status = match std::fs::read_to_string(format!("/proc/{raw}/status")) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return ProcessProbe::Dead,
        Err(e) => return ProcessProbe::Unavailable(format!("proc_status_read:{e}")),
    };
    let Some(uid) = parse_linux_proc_status_euid(&status) else {
        return ProcessProbe::Unavailable("proc_status_uid_missing".to_owned());
    };
    let boot_id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok();
    let linux_boot_token = boot_id
        .as_deref()
        .and_then(|id| format_linux_boot_token(id, start_ticks));
    let btime = std::fs::read_to_string("/proc/stat")
        .ok()
        .and_then(|s| parse_linux_btime(&s));
    let Some(btime) = btime else {
        return ProcessProbe::Unavailable("proc_btime_missing".to_owned());
    };
    let start_offset = i64::try_from(start_ticks / LINUX_USER_HZ).unwrap_or(0);
    ProcessProbe::Alive(ProcessIdentity {
        uid,
        start_epoch_secs: btime.saturating_add(start_offset),
        linux_boot_token,
    })
}

/// Bounded 3-state identity probe of a local process: distinguishes confirmed
/// death (`Dead`), verified live identity (`Alive`), and probe failure
/// (`Unavailable`) so `doctor` never certifies health when verification fails.
pub(crate) fn probe_process_identity(pid: i64) -> ProcessProbe {
    let Ok(raw) = i32::try_from(pid) else {
        return ProcessProbe::Dead;
    };
    if raw <= 1 {
        return ProcessProbe::Dead;
    }
    match nix::sys::signal::kill(nix::unistd::Pid::from_raw(raw), None) {
        Ok(()) => {}
        Err(nix::errno::Errno::ESRCH | nix::errno::Errno::EPERM) => return ProcessProbe::Dead,
        Err(other) => return ProcessProbe::Unavailable(format!("kill_probe_failed:{other}")),
    }
    #[cfg(target_os = "linux")]
    {
        probe_linux_proc(raw)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let pid_arg = raw.to_string();
        let bytes = match run_ps_bounded(
            &["-o", "uid=,stat=,lstart=", "-p", &pid_arg],
            &[("LC_ALL", "C"), ("TZ", "UTC0")],
        ) {
            Ok(b) => b,
            Err(err) => {
                // Re-check liveness: if the process exited while ps was running, it is dead.
                if matches!(
                    nix::sys::signal::kill(nix::unistd::Pid::from_raw(raw), None),
                    Err(nix::errno::Errno::ESRCH)
                ) {
                    return ProcessProbe::Dead;
                }
                return ProcessProbe::Unavailable(err);
            }
        };
        match parse_ps_identity_classified(&String::from_utf8_lossy(&bytes)) {
            PsParse::Identity(id) => ProcessProbe::Alive(id),
            PsParse::Zombie => ProcessProbe::Dead,
            PsParse::Malformed => {
                if matches!(
                    nix::sys::signal::kill(nix::unistd::Pid::from_raw(raw), None),
                    Err(nix::errno::Errno::ESRCH)
                ) {
                    ProcessProbe::Dead
                } else {
                    ProcessProbe::Unavailable("ps_parse_failed".to_owned())
                }
            }
        }
    }
}

/// Pure three-valued verdict: distinguishes confirmed alive, confirmed dead /
/// PID-wraparound mismatch, and unverifiable probe / corrupt timestamp.
pub(crate) fn runner_identity_verdict(
    probe: ProcessProbe,
    expected_uid: u32,
    recorded_started_at: &str,
    state_mtime_secs: Option<i64>,
    host_alive: bool,
) -> RunnerLiveness {
    let live = match probe {
        ProcessProbe::Dead => return RunnerLiveness::Dead,
        ProcessProbe::Unavailable(reason) => return RunnerLiveness::Unverifiable(reason),
        ProcessProbe::Alive(id) => id,
    };
    if live.uid != expected_uid {
        return RunnerLiveness::Dead;
    }
    if recorded_started_at.starts_with("linux:") {
        return if live.linux_boot_token.as_deref() == Some(recorded_started_at) {
            RunnerLiveness::Alive
        } else {
            RunnerLiveness::Dead
        };
    }
    if let Some(recorded_ms) = ms_from_rfc3339(recorded_started_at) {
        let recorded_secs = i64::try_from(recorded_ms / 1000).unwrap_or(i64::MAX);
        return if live.start_epoch_secs.abs_diff(recorded_secs) <= START_TOLERANCE_ABS {
            RunnerLiveness::Alive
        } else {
            RunnerLiveness::Dead
        };
    }
    if !recorded_started_at.is_empty() && recorded_started_at != GO_ZERO_TIME {
        return RunnerLiveness::Unverifiable("invalid_runner_started_at".to_owned());
    }
    if !host_alive
        && let Some(mtime) = state_mtime_secs
        && live.start_epoch_secs > mtime.saturating_add(START_TOLERANCE_SECS)
    {
        return RunnerLiveness::Dead;
    }
    RunnerLiveness::Alive
}

/// Identity-checked runner liveness (blocking; see [`probe_process_identity`]).
pub(crate) fn runner_liveness(
    pid: i64,
    recorded_started_at: &str,
    expected_uid: Option<u32>,
    state_mtime_secs: Option<i64>,
    host_alive: bool,
) -> RunnerLiveness {
    if pid <= 1 {
        return RunnerLiveness::Dead;
    }
    let uid = expected_uid.unwrap_or_else(|| nix::unistd::geteuid().as_raw());
    runner_identity_verdict(
        probe_process_identity(pid),
        uid,
        recorded_started_at,
        state_mtime_secs,
        host_alive,
    )
}

/// [`runner_liveness`] on the blocking pool so Tokio workers never wait on `ps`/proc.
pub(crate) async fn runner_liveness_async(
    pid: i64,
    recorded_started_at: String,
    expected_uid: Option<u32>,
    state_mtime_secs: Option<i64>,
    host_alive: bool,
) -> RunnerLiveness {
    if pid <= 1 {
        return RunnerLiveness::Dead;
    }
    tokio::task::spawn_blocking(move || {
        runner_liveness(pid, &recorded_started_at, expected_uid, state_mtime_secs, host_alive)
    })
    .await
    .unwrap_or_else(|e| RunnerLiveness::Unverifiable(format!("probe_task_failed:{e}")))
}

/// Stable start identity token of a live local process: on Linux uses the
/// clock-step-immune `linux:<boot_id>:<start_ticks>` token; elsewhere RFC 3339 UTC.
pub(crate) fn process_started_at_token(pid: i64) -> Option<String> {
    let ProcessProbe::Alive(identity) = probe_process_identity(pid) else {
        return None;
    };
    if let Some(token) = identity.linux_boot_token {
        return Some(token);
    }
    OffsetDateTime::from_unix_timestamp(identity.start_epoch_secs)
        .ok()?
        .format(&Rfc3339)
        .ok()
}

/// [`process_started_at_token`] on the blocking pool.
pub(crate) async fn process_started_at_token_async(pid: i64) -> Option<String> {
    if pid <= 1 {
        return None;
    }
    tokio::task::spawn_blocking(move || process_started_at_token(pid))
        .await
        .ok()
        .flatten()
}

/// Collects `start` and every ancestor PID up to (excluding) PID 1 from
/// `(pid, ppid)` rows, with cycle protection.
pub(crate) fn ancestor_pids_from_rows(
    start: i64,
    rows: &[(i64, i64)],
) -> std::collections::HashSet<i64> {
    let mut parents: std::collections::HashMap<i64, i64> = Default::default();
    for &(pid, ppid) in rows {
        if pid > 1 {
            parents.insert(pid, ppid);
        }
    }
    let mut out = std::collections::HashSet::new();
    let mut cur = start;
    while cur > 1 && out.insert(cur) {
        let Some(&next) = parents.get(&cur) else {
            break;
        };
        cur = next;
    }
    out
}

/// Returns the current process PID and all ancestor PIDs via `ps -axo pid=,ppid=`.
/// Returns `Err` if the process-table probe fails so callers can fail safe
/// instead of risking SIGSTOPing an enclosing shell or tmux pane.
pub(crate) fn caller_and_ancestor_pids() -> Result<std::collections::HashSet<i64>, String> {
    let me = i64::from(std::process::id());
    let ppid = i64::from(nix::unistd::getppid().as_raw());
    let bytes = run_ps_bounded(&["-axo", "pid=,ppid="], &[])?;
    let text = String::from_utf8_lossy(&bytes);
    let rows: Vec<(i64, i64)> = text
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse::<i64>().ok()?;
            let parent = fields.next()?.parse::<i64>().ok()?;
            (pid > 0 && parent >= 0).then_some((pid, parent))
        })
        .collect();
    let mut out = ancestor_pids_from_rows(me, &rows);
    out.insert(me);
    if ppid > 1 {
        out.extend(ancestor_pids_from_rows(ppid, &rows));
    }
    Ok(out)
}

/// [`caller_and_ancestor_pids`] on the blocking pool.
pub(crate) async fn caller_and_ancestor_pids_async()
-> Result<std::collections::HashSet<i64>, String> {
    tokio::task::spawn_blocking(caller_and_ancestor_pids)
        .await
        .map_err(|e| format!("ancestry_task_failed:{e}"))?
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

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// 2026-12-04T21:54:50Z.
    const FRI_EPOCH: i64 = 1_796_421_290;
    const ME: u32 = 501;

    fn live(start: i64) -> ProcessProbe {
        ProcessProbe::Alive(ProcessIdentity {
            uid: ME,
            start_epoch_secs: start,
            linux_boot_token: None,
        })
    }

    // Claim: a C-locale/UTC `ps -o uid=,stat=,lstart=` row (padded day,
    // trailing blanks, macOS and procps stat flags) parses to the owning uid
    // and the exact UTC epoch second.
    #[test]
    fn parse_ps_identity_accepts_c_locale_rows() {
        let expected = PsParse::Identity(ProcessIdentity {
            uid: ME,
            start_epoch_secs: FRI_EPOCH,
            linux_boot_token: None,
        });
        assert_eq!(parse_ps_identity_classified("  501 SNs  Fri Dec  4 21:54:50 2026    \n"), expected);
        assert_eq!(parse_ps_identity_classified("501 Ss+ Fri Dec 4 21:54:50 2026"), expected);
        assert_eq!(
            parse_ps_identity_classified("0 R Tue Feb 29 00:00:00 2028"),
            PsParse::Identity(ProcessIdentity {
                uid: 0,
                start_epoch_secs: 1_835_395_200,
                linux_boot_token: None,
            })
        );
    }

    // Claim: zombies classify distinctly as Zombie; empty, extra rows, invalid
    // uid, bad month/weekday/date/clock classify as Malformed (never Alive).
    #[test]
    fn parse_ps_identity_classifies_zombies_and_malformed_rows() {
        for zombie in [
            "501 Z Fri Dec  4 21:54:50 2026",
            "501 Zs Fri Dec  4 21:54:50 2026",
            "501 z Fri Dec  4 21:54:50 2026",
        ] {
            assert_eq!(parse_ps_identity_classified(zombie), PsParse::Zombie, "{zombie:?}");
        }
        for bad in [
            "",
            "   \n",
            "501 S Fri Dec  4 21:54:50 2026\n501 S Fri Dec  4 21:54:50 2026",
            "abc S Fri Dec  4 21:54:50 2026",
            "-1 S Fri Dec  4 21:54:50 2026",
            "501 S Fri Dez  4 21:54:50 2026",
            "501 S Thu Dec  4 21:54:50 2026",
            "501 S Fri Feb 30 21:54:50 2026",
            "501 S Fri Dec  4 25:54:50 2026",
            "501 S Fri Dec  4 21:54 2026",
            "501 S Fri Dec  4 21:54:50:00 2026",
            "501 S Fri Dec  4 21:54:50",
            "501 S Fri Dec  4 21:54:50 2026 extra",
        ] {
            assert_eq!(parse_ps_identity_classified(bad), PsParse::Malformed, "{bad:?}");
        }
    }

    // Claim: Linux /proc parsers handle comm names containing spaces/parens,
    // extract euid, btime, and clock-step-immune boot tokens, and reject garbage.
    #[test]
    fn parse_linux_proc_helpers_handle_parens_and_boot_tokens() {
        let stat = "12345 (my (weird) proc) S 1 12345 12345 0 -1 4194304 10 0 0 0 1 2 0 0 20 0 1 0 987654 100 10\n";
        assert_eq!(parse_linux_proc_stat(stat), Some(('S', 987_654)));
        assert_eq!(parse_linux_proc_stat("12345 (bad"), None);
        let status = "Name:\tsh\nUid:\t1000\t501\t501\t501\nGid:\t1000\t1000\n";
        assert_eq!(parse_linux_proc_status_euid(status), Some(501));
        assert_eq!(parse_linux_proc_status_euid("Name:\tsh\n"), None);
        assert_eq!(parse_linux_btime("cpu 1 2\nbtime 1700000000\n"), Some(1_700_000_000));
        assert_eq!(parse_linux_btime("cpu 1 2\n"), None);
        assert_eq!(
            format_linux_boot_token("550e8400-e29b-41d4-a716-446655440000\n", 987_654).as_deref(),
            Some("linux:550e8400-e29b-41d4-a716-446655440000:987654")
        );
        assert_eq!(format_linux_boot_token("bad boot id!", 1), None);
    }

    // Claim: with a recorded start (RFC 3339 or Linux boot token), only a live
    // process of expected_uid matching the identity is Alive; probe failure and
    // corrupt non-empty timestamps classify as Unverifiable (never silently Dead).
    #[test]
    fn identity_with_recorded_start_and_unverifiable_fail_closed() {
        let recorded = "2026-12-04T21:54:50Z";
        for skew in [-2, -1, 0, 1, 2] {
            assert_eq!(
                runner_identity_verdict(live(FRI_EPOCH + skew), ME, recorded, None, false),
                RunnerLiveness::Alive,
                "skew {skew}"
            );
        }
        for skew in [-3600, -3, 3, 3600] {
            assert_eq!(
                runner_identity_verdict(live(FRI_EPOCH + skew), ME, recorded, None, false),
                RunnerLiveness::Dead,
                "skew {skew}"
            );
            assert_eq!(
                runner_identity_verdict(live(FRI_EPOCH + skew), ME, recorded, Some(FRI_EPOCH + 9999), true),
                RunnerLiveness::Dead,
                "skew {skew}"
            );
        }
        assert_eq!(runner_identity_verdict(live(FRI_EPOCH), ME + 1, recorded, None, false), RunnerLiveness::Dead);
        assert_eq!(runner_identity_verdict(live(i64::MIN), ME, recorded, None, false), RunnerLiveness::Dead);
        assert_eq!(runner_identity_verdict(live(i64::MAX), ME, recorded, None, false), RunnerLiveness::Dead);
        assert_eq!(runner_identity_verdict(ProcessProbe::Dead, ME, recorded, None, false), RunnerLiveness::Dead);
        assert_eq!(
            runner_identity_verdict(ProcessProbe::Unavailable("ps_timeout".into()), ME, recorded, None, false),
            RunnerLiveness::Unverifiable("ps_timeout".into())
        );
        // Corrupt non-empty timestamp fails closed as Unverifiable.
        assert_eq!(
            runner_identity_verdict(live(FRI_EPOCH), ME, "not-a-time", Some(FRI_EPOCH), false),
            RunnerLiveness::Unverifiable("invalid_runner_started_at".into())
        );
        // Clock-step-immune Linux boot token ignores wall-clock drift completely.
        let linux_live = ProcessProbe::Alive(ProcessIdentity {
            uid: ME,
            start_epoch_secs: FRI_EPOCH + 86_400,
            linux_boot_token: Some("linux:boot-abc:4200".into()),
        });
        assert_eq!(
            runner_identity_verdict(linux_live.clone(), ME, "linux:boot-abc:4200", None, false),
            RunnerLiveness::Alive
        );
        assert_eq!(
            runner_identity_verdict(linux_live, ME, "linux:boot-abc:4201", None, false),
            RunnerLiveness::Dead
        );
    }

    // Claim: legacy state (empty or Go zero time) of a dead host rejects a
    // process that started more than 2s after state.json was last written
    // (PID wraparound) and accepts one that started before or at it; with a
    // live host or unknown mtime the legacy record keeps uid-checked liveness.
    #[test]
    fn identity_legacy_mtime_fallback() {
        let mtime = Some(FRI_EPOCH);
        for recorded in ["", GO_ZERO_TIME] {
            assert_eq!(runner_identity_verdict(live(FRI_EPOCH - 3600), ME, recorded, mtime, false), RunnerLiveness::Alive);
            assert_eq!(runner_identity_verdict(live(FRI_EPOCH + 2), ME, recorded, mtime, false), RunnerLiveness::Alive);
            assert_eq!(runner_identity_verdict(live(FRI_EPOCH + 3), ME, recorded, mtime, false), RunnerLiveness::Dead);
            assert_eq!(runner_identity_verdict(live(FRI_EPOCH + 3600), ME, recorded, mtime, false), RunnerLiveness::Dead);
            assert_eq!(runner_identity_verdict(live(FRI_EPOCH + 3600), ME, recorded, mtime, true), RunnerLiveness::Alive);
            assert_eq!(runner_identity_verdict(live(FRI_EPOCH + 3600), ME, recorded, None, false), RunnerLiveness::Alive);
            assert_eq!(runner_identity_verdict(live(FRI_EPOCH - 3600), ME + 1, recorded, mtime, false), RunnerLiveness::Dead);
            assert_eq!(runner_identity_verdict(ProcessProbe::Dead, ME, recorded, mtime, true), RunnerLiveness::Dead);
        }
    }

    fn now_secs() -> i64 {
        i64::try_from(now_ms() / 1000).unwrap_or(i64::MAX)
    }

    // Claim: the real probe of this test process reports the current euid and
    // a start instant no later than now; its identity token matches itself
    // through runner_liveness and rejects a stale recorded timestamp.
    #[test]
    fn process_identity_probes_self() -> TestResult {
        let pid = i64::from(std::process::id());
        let ProcessProbe::Alive(id) = probe_process_identity(pid) else {
            return Err("self probe did not return Alive".into());
        };
        assert_eq!(id.uid, nix::unistd::geteuid().as_raw());
        assert!(id.start_epoch_secs <= now_secs() + 1);
        let started = process_started_at_token(pid).ok_or("self start missing")?;
        assert_eq!(runner_liveness(pid, &started, None, None, false), RunnerLiveness::Alive);
        assert_eq!(runner_liveness(pid, "2000-01-01T00:00:00Z", None, None, false), RunnerLiveness::Dead);
        Ok(())
    }

    // Claim: pid <= 1, an out-of-range pid, a zombie child and a reaped child
    // always probe as Dead; the same child while running probes Alive (control).
    #[test]
    fn process_identity_rejects_dead_zombie_and_reserved_pids() -> TestResult {
        for pid in [-1, 0, 1, i64::MAX] {
            assert_eq!(probe_process_identity(pid), ProcessProbe::Dead, "{pid}");
            assert_eq!(runner_liveness(pid, "", None, None, true), RunnerLiveness::Dead, "{pid}");
        }
        let mut child = std::process::Command::new("sleep").arg("30").spawn()?;
        let pid = i64::from(child.id());
        let running = probe_process_identity(pid);
        child.kill()?;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while matches!(probe_process_identity(pid), ProcessProbe::Alive(_))
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        let zombie = probe_process_identity(pid);
        // Still in the process table (unreaped), so the rejection came from the zombie state.
        let zombie_in_table = pid_alive(pid);
        child.wait()?;
        assert!(matches!(running, ProcessProbe::Alive(_)));
        assert!(zombie_in_table);
        assert_eq!(zombie, ProcessProbe::Dead);
        assert_eq!(probe_process_identity(pid), ProcessProbe::Dead);
        assert_eq!(runner_liveness(pid, "", None, None, true), RunnerLiveness::Dead);
        Ok(())
    }

    // Claim: ancestor_pids_from_rows walks the full ppid chain up to (excluding)
    // PID 1, handles cycles without looping, and caller_and_ancestor_pids always
    // includes self and getppid().
    #[test]
    fn ancestor_pids_walk_and_cycle_guard() -> TestResult {
        let rows = [(500, 400), (400, 300), (300, 1), (999, 888)];
        let chain = ancestor_pids_from_rows(500, &rows);
        assert_eq!(chain, std::collections::HashSet::from([500, 400, 300]));
        let cyclic = [(10, 20), (20, 10)];
        assert_eq!(
            ancestor_pids_from_rows(10, &cyclic),
            std::collections::HashSet::from([10, 20])
        );
        let mine = caller_and_ancestor_pids().map_err(|e| format!("ancestry failed: {e}"))?;
        assert!(mine.contains(&i64::from(std::process::id())));
        let parent = i64::from(nix::unistd::getppid().as_raw());
        if parent > 1 {
            assert!(mine.contains(&parent));
            // Independently look up grandparent via ps to prove the multi-hop walk works.
            if let Ok(gp_bytes) = run_ps_bounded(&["-o", "ppid=", "-p", &parent.to_string()], &[])
                && let Ok(gp) = String::from_utf8_lossy(&gp_bytes).trim().parse::<i64>()
                && gp > 1
            {
                assert!(mine.contains(&gp), "grandparent {gp} missing from {mine:?}");
            }
        }
        Ok(())
    }
}
