//! Fleet operations: `list`, `doctor`, `up`, `guide`, fleet freeze, the
//! supervise daemon and `runtime-provider/v1` delegation.

use crate::{
    ControlClient, DoctorOptions, TransportError, UpOptions, UpSeatResult,
    ipc::{SocketProbe, probe_socket},
    util::{self, coded},
};
use sanctuary_wire::{
    DoctorFinding, DoctorReport, DoctorSessionStatus, GoRawJson, GoSlice, LaunchSpec,
    MAX_RUNTIME_PROVIDER_RESPONSE, Request, SessionSummary, StandaloneTmuxFreezeRecord, State,
    WireMode,
};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::io::AsyncReadExt;

pub(crate) const DEFAULT_RUNTIME_PROVIDER: &str = "haligward-pantheon";

fn status_req() -> Request {
    Request {
        op: "status".to_owned(),
        ..Request::default()
    }
}

struct SessionProbe {
    execution: String,
    socket_exists: bool,
    host_alive: bool,
    host_code: Option<String>,
    state: Option<State>,
    state_error: Option<&'static str>,
    /// `state.json` modification time (unix seconds) from the same open FD as the
    /// decoded snapshot; dates legacy state that carries no `runner_started_at`.
    state_mtime_secs: Option<i64>,
    /// File owner UID of `state.json` (so cross-UID `sudo doctor` checks the
    /// session owner's UID rather than root's euid).
    state_owner_uid: Option<u32>,
}

impl SessionProbe {
    /// Recorded runner PID (0 when no state is known).
    fn runner_pid(&self) -> i64 {
        self.state.as_ref().map_or(0, |s| s.runner_pid)
    }

    /// Three-valued identity-checked runner liveness.
    async fn runner_liveness(&self) -> util::RunnerLiveness {
        let Some(s) = self.state.as_ref() else {
            return util::RunnerLiveness::Dead;
        };
        util::runner_liveness_async(
            s.runner_pid,
            s.runner_started_at.clone(),
            self.state_owner_uid,
            self.state_mtime_secs,
            self.host_alive,
        )
        .await
    }
}

/// Opens `state.json` once with `O_NOFOLLOW | O_NONBLOCK` and reads both its
/// metadata (mtime, owner UID, regular-file check) and bounded contents from
/// the same file descriptor so FIFOs cannot block and snapshot skew is avoided.
fn read_state_snapshot(
    path: &Path,
) -> (Option<State>, Option<&'static str>, Option<i64>, Option<u32>) {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (None, None, None, None),
        Err(_) => return (None, Some("unreadable_state_json"), None, None),
    };
    let meta = file.metadata().ok();
    if meta.as_ref().is_some_and(|m| !m.is_file()) {
        return (None, Some("unreadable_state_json"), None, None);
    }
    let mtime = meta
        .as_ref()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_secs()).ok());
    let owner_uid = meta.as_ref().map(MetadataExt::uid);
    let mut raw = Vec::new();
    const MAX_STATE_BYTES: u64 = 1024 * 1024;
    if file.take(MAX_STATE_BYTES + 1).read_to_end(&mut raw).is_err() {
        return (None, Some("unreadable_state_json"), mtime, owner_uid);
    }
    if u64::try_from(raw.len()).unwrap_or(u64::MAX) > MAX_STATE_BYTES {
        return (None, Some("corrupt_state_json"), mtime, owner_uid);
    }
    match serde_json::from_slice::<State>(&raw) {
        Ok(s) => (Some(s), None, mtime, owner_uid),
        Err(_) => (None, Some("corrupt_state_json"), mtime, owner_uid),
    }
}

fn session_dirs(home: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(home.join("sessions")) else {
        return Vec::new();
    };
    let mut out: Vec<(String, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| Some((e.file_name().to_str()?.to_owned(), e.path())))
        .collect();
    out.sort();
    out
}

async fn probe_session(execution: String, dir: PathBuf, timeout: Duration) -> SessionProbe {
    let socket = dir.join("host.sock");
    let socket_exists = std::fs::symlink_metadata(&socket).is_ok();
    let (mut host_alive, mut host_code, mut live) = (false, None, None);
    if socket_exists {
        match ControlClient::unix(&socket, timeout).request(&status_req()).await {
            Ok(resp) if resp.code == "ok" => {
                host_alive = true;
                live = Some(resp.state);
            }
            Ok(resp) => host_code = Some(resp.code),
            Err(e) => host_code = Some(e.code().to_owned()),
        }
    }
    let state_path = dir.join("state.json");
    let (file_state, state_error, state_mtime_secs, state_owner_uid) =
        read_state_snapshot(&state_path);
    SessionProbe {
        execution,
        socket_exists,
        host_alive,
        host_code,
        state: live.or(file_state),
        state_error,
        state_mtime_secs,
        state_owner_uid,
    }
}

fn summary(p: &SessionProbe, runner_alive: bool) -> Option<SessionSummary> {
    let s = p.state.as_ref()?;
    Some(SessionSummary {
        execution: p.execution.clone(),
        adapter: s.adapter.clone(),
        mode: s.mode.unwrap_or(WireMode::Headless),
        interactive_backend: s.interactive_backend,
        tmux_session: s.tmux_session.clone(),
        input_state: s.input_state,
        fence: s.fence,
        epoch: s.epoch,
        bg_children: s.background_work,
        goal_status: s.goal.as_ref().map(|g| g.state),
        goal_objective: s
            .goal
            .as_ref()
            .map(|g| g.spec.objective.clone())
            .unwrap_or_default(),
        native_session: s.native_session.clone(),
        runner_alive,
        host_alive: p.host_alive,
        runner_pid: s.runner_pid,
        unstuck_count: i64::try_from(s.unstuck_events.len()).unwrap_or(i64::MAX),
        frozen: s.frozen,
        freeze_reason: s.freeze_reason.clone(),
    })
}

pub(crate) async fn list_sessions(
    home: &Path,
    active_only: bool,
    timeout: Duration,
) -> Result<Vec<SessionSummary>, TransportError> {
    let mut out = Vec::new();
    for (execution, dir) in session_dirs(home) {
        let probe = probe_session(execution, dir, timeout).await;
        if active_only && !probe.host_alive {
            continue;
        }
        if probe.state.is_none() {
            continue;
        }
        let runner_alive = match probe.runner_liveness().await {
            util::RunnerLiveness::Alive => true,
            util::RunnerLiveness::Dead => false,
            util::RunnerLiveness::Unverifiable(_) => probe.host_alive,
        };
        if let Some(s) = summary(&probe, runner_alive) {
            out.push(s);
        }
    }
    Ok(out)
}

fn finding(code: &str, severity: &str, execution: &str, subject: &str, detail: &str, hint: &str) -> DoctorFinding {
    DoctorFinding {
        code: code.to_owned(),
        severity: severity.to_owned(),
        execution: execution.to_owned(),
        subject: subject.to_owned(),
        detail: detail.to_owned(),
        hint: hint.to_owned(),
    }
}

fn broken_symlinks(root: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_symlink() {
            if std::fs::metadata(&path).is_err() {
                out.push(path);
            }
        } else if kind.is_dir() && depth > 0 {
            broken_symlinks(&path, depth - 1, out);
        }
    }
}

async fn socket_reachable(path: &Path) -> bool {
    matches!(probe_socket(path).await, Ok(SocketProbe::Live))
}

pub(crate) async fn run_doctor(opts: DoctorOptions) -> Result<DoctorReport, TransportError> {
    let timeout = if opts.timeout.is_zero() {
        Duration::from_secs(2)
    } else {
        opts.timeout
    };
    let mut findings = Vec::new();
    let mut sessions = Vec::new();
    let dirs: Vec<_> = session_dirs(&opts.home_dir)
        .into_iter()
        .filter(|(e, _)| opts.execution.as_deref().is_none_or(|x| x == e))
        .collect();
    let total = dirs.len();
    let mut active = 0;
    for (execution, dir) in dirs {
        let p = probe_session(execution.clone(), dir.clone(), timeout).await;
        if p.host_alive {
            active += 1;
        } else if opts.active_only {
            continue;
        }
        let before = findings.len();
        if let Some(code) = p.state_error {
            findings.push(finding(code, "error", &execution, "state.json", "state.json cannot be decoded", "inspect or restore state.json"));
        }
        let runner_pid = p.runner_pid();
        let runner_liveness = p.runner_liveness().await;
        let runner_alive = matches!(runner_liveness, util::RunnerLiveness::Alive);
        if p.socket_exists && !p.host_alive {
            let socket = dir.join("host.sock");
            match probe_socket(&socket).await {
                Ok(SocketProbe::Live) => findings.push(finding(
                    "host_unhealthy_status",
                    "error",
                    &execution,
                    "host.sock",
                    p.host_code.as_deref().unwrap_or("status failed"),
                    "restart the session host",
                )),
                _ => findings.push(finding(
                    "stale_host_socket",
                    "warn",
                    &execution,
                    "host.sock",
                    "socket file without a live listener",
                    "restart the session; the stale socket is reclaimed under host.lock",
                )),
            }
        }
        if !p.host_alive {
            match &runner_liveness {
                util::RunnerLiveness::Alive => findings.push(finding(
                    "host_dead_runner_alive",
                    "error",
                    &execution,
                    &format!("pid {runner_pid}"),
                    "runner process outlived its host",
                    "restart the session to reclaim the runner",
                )),
                util::RunnerLiveness::Unverifiable(reason) => findings.push(finding(
                    "runner_identity_unverifiable",
                    "error",
                    &execution,
                    &format!("pid {runner_pid}"),
                    &format!("runner process exists but identity could not be verified ({reason})"),
                    "inspect runner_started_at or process-probe availability on this host",
                )),
                util::RunnerLiveness::Dead => {}
            }
        }
        let hooks = p.state.as_ref().map(|s| s.wake_hooks.as_slice().to_vec()).unwrap_or_default();
        for hook in &hooks {
            if !hook.last_delivery_error.is_empty() {
                findings.push(finding("wakehook_delivery_error", "warn", &execution, &hook.id, &hook.last_delivery_error, "check the hook target"));
            }
            if hook.target_execution.is_empty() && hook.target_socket.is_empty() {
                continue;
            }
            let mut candidates = Vec::new();
            if !hook.target_socket.is_empty() {
                candidates.push(PathBuf::from(&hook.target_socket));
            } else {
                let local = opts.home_dir.join("sessions").join(&hook.target_execution);
                if !local.is_dir()
                    && sanctuary_store::shared_run_socket_path(&hook.target_execution)
                        .ok()
                        .flatten()
                        .is_none_or(|p| !p.exists())
                {
                    findings.push(finding("wakehook_missing_target", "warn", &execution, &hook.id, &hook.target_execution, "register or remove the hook"));
                    continue;
                }
                candidates.push(local.join("host.sock"));
                if let Ok(Some(shared)) = sanctuary_store::shared_run_socket_path(&hook.target_execution) {
                    candidates.push(shared);
                }
            }
            let mut reachable = false;
            for c in &candidates {
                if socket_reachable(c).await {
                    reachable = true;
                    break;
                }
            }
            if !reachable {
                findings.push(finding("wakehook_target_unreachable", "warn", &execution, &hook.id, &candidates.iter().map(|c| c.display().to_string()).collect::<Vec<_>>().join(", "), "start the target session"));
            }
        }
        let mut broken = Vec::new();
        broken_symlinks(&dir, 3, &mut broken);
        for link in &broken {
            findings.push(finding("broken_symlink", "warn", &execution, &link.display().to_string(), "symlink target missing", "remove the dangling link"));
        }
        sessions.push(DoctorSessionStatus {
            execution: execution.clone(),
            host_socket_exists: p.socket_exists,
            host_alive: p.host_alive,
            runner_alive,
            runner_pid,
            wake_hook_count: i64::try_from(hooks.len()).unwrap_or(i64::MAX),
            broken_symlinks: i64::try_from(broken.len()).unwrap_or(i64::MAX),
            finding_count: i64::try_from(findings.len() - before).unwrap_or(i64::MAX),
        });
    }
    let clis = if opts.check_clis {
        let provider = resolve_runtime_provider(opts.runtime_provider.as_deref());
        let found = which(&provider).is_some();
        GoRawJson::new(serde_json::json!({ "runtime_provider": provider, "found": found }).to_string()).ok()
    } else {
        None
    };
    let error_count = findings.iter().filter(|f| f.severity == "error").count();
    let warn_count = findings.iter().filter(|f| f.severity == "warn").count();
    Ok(DoctorReport {
        home_dir: opts.home_dir.display().to_string(),
        checked_at: util::now_rfc3339(),
        sessions_total: i64::try_from(total).unwrap_or(i64::MAX),
        active_sessions: active,
        healthy: error_count == 0,
        error_count: i64::try_from(error_count).unwrap_or(i64::MAX),
        warn_count: i64::try_from(warn_count).unwrap_or(i64::MAX),
        findings: GoSlice::from(findings),
        sessions: GoSlice::from(sessions),
        clis,
    })
}

// ---------------------------------------------------------------------------
// runtime-provider/v1
// ---------------------------------------------------------------------------

fn which(binary: &str) -> Option<PathBuf> {
    if binary.contains('/') {
        let p = PathBuf::from(binary);
        return p.is_file().then_some(p);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(binary))
        .find(|p| p.is_file())
}

/// Explicit `configured` override > `HALIGWARD_RUNTIME_PROVIDER` >
/// `ARCHON_RUNTIME_PROVIDER` > `CURATOR_RUNTIME_PROVIDER` > `haligward-pantheon`
/// (`SPEC-009` Section 4).
pub fn resolve_runtime_provider(configured: Option<&str>) -> String {
    resolve_runtime_provider_with(configured, |key| std::env::var(key).ok())
}

fn resolve_runtime_provider_with(
    configured: Option<&str>,
    env: impl Fn(&str) -> Option<String>,
) -> String {
    configured
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            [
                "HALIGWARD_RUNTIME_PROVIDER",
                "ARCHON_RUNTIME_PROVIDER",
                "CURATOR_RUNTIME_PROVIDER",
            ]
            .into_iter()
            .find_map(|key| env(key).map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()))
        })
        .unwrap_or_else(|| DEFAULT_RUNTIME_PROVIDER.to_owned())
}

fn shell_safe(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._/-+@:=,".contains(c))
}

/// Invokes `<provider> <args...>` with zero shell interpolation; the JSON
/// response is capped at 256 KiB (`runtime-provider/v1`).
pub async fn runtime_provider_call(
    provider: &str,
    args: &[String],
    timeout: Duration,
) -> Result<serde_json::Value, TransportError> {
    let binary = which(provider).ok_or_else(|| coded("runtime_provider_unavailable"))?;
    let mut child = tokio::process::Command::new(binary)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| coded("runtime_provider_unavailable"))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| coded("runtime_provider_unavailable"))?;
    let run = async {
        let mut buf = Vec::new();
        let cap = u64::try_from(MAX_RUNTIME_PROVIDER_RESPONSE + 1).unwrap_or(u64::MAX);
        (&mut stdout).take(cap).read_to_end(&mut buf).await?;
        let status = child.wait().await?;
        Ok::<_, std::io::Error>((buf, status))
    };
    let (buf, status) = tokio::time::timeout(timeout, run)
        .await
        .map_err(|_| coded("runtime_provider_failed"))?
        .map_err(|_| coded("runtime_provider_failed"))?;
    if buf.len() > MAX_RUNTIME_PROVIDER_RESPONSE {
        return Err(coded("runtime_provider_invalid_response"));
    }
    if !status.success() {
        return Err(coded("runtime_provider_failed"));
    }
    serde_json::from_slice(&buf).map_err(|_| coded("runtime_provider_invalid_response"))
}

// ---------------------------------------------------------------------------
// up
// ---------------------------------------------------------------------------

/// Start arguments for one seat (Go `BuildUpStartArgs` parity).
pub fn build_up_start_args(home: &Path, provider: &str, spec: &LaunchSpec, backend: &str) -> Vec<String> {
    let home = home.display().to_string();
    let mut args: Vec<String> = Vec::new();
    if backend == "tmux" {
        args.extend(
            [
                "serve", "--detach", "--home", &home, "--execution", &spec.seat, "--mode",
                "interactive", "--interactive-backend", "tmux", "--adapter", "json-fixture",
                "--input-state", "idle", "--tmux-session", &spec.seat,
            ]
            .map(str::to_owned),
        );
    } else {
        args.extend(
            [
                "start", "--detach", "--home", &home, "--execution", &spec.seat, "--mode",
                "interactive", "--interactive-backend", "native",
            ]
            .map(str::to_owned),
        );
    }
    if !spec.cwd.is_empty() {
        args.extend(["--workspace".to_owned(), spec.cwd.clone()]);
    }
    let sup = spec.supervisor.trim();
    if sup.is_empty() {
        args.extend(["--supervisor", "", "--auto-supervisor-hook=false"].map(str::to_owned));
    } else {
        args.extend(["--supervisor".to_owned(), sup.to_owned(), "--auto-supervisor-hook=true".to_owned()]);
    }
    if backend != "tmux" {
        args.extend(["--cmd".to_owned(), format!("{provider} up {} --once", spec.seat)]);
    }
    args
}

fn result(seat: &str, action: &str, ok: bool, code: &str, message: impl Into<String>) -> UpSeatResult {
    UpSeatResult {
        seat: seat.to_owned(),
        action: action.to_owned(),
        ok,
        code: code.to_owned(),
        message: message.into(),
    }
}

pub(crate) async fn run_up(opts: UpOptions) -> Result<Vec<UpSeatResult>, TransportError> {
    let tag = opts.tag.as_deref().map(str::trim).filter(|t| !t.is_empty());
    if !opts.seats.is_empty() && (opts.all || tag.is_some()) {
        return Err(TransportError::coded("invalid_request", "cannot combine a seat name with --all or --tag"));
    }
    if opts.seats.is_empty() && !opts.all && tag.is_none() {
        return Err(TransportError::coded("invalid_request", "specify <seat>, --all, or --tag <tag>"));
    }
    let provider = resolve_runtime_provider(opts.runtime_provider.as_deref());
    if !shell_safe(&provider) {
        return Err(coded("runtime_provider_unavailable"));
    }
    let timeout = if opts.timeout.is_zero() {
        Duration::from_millis(500)
    } else {
        opts.timeout
    };
    let names: Vec<String> = if opts.seats.is_empty() {
        session_dirs(&opts.home_dir).into_iter().map(|(n, _)| n).collect()
    } else {
        opts.seats.clone()
    };
    let explicit = !opts.seats.is_empty();
    let mut out = Vec::new();
    for name in names {
        let paths = sanctuary_store::resolve_session_paths(Some(&opts.home_dir), &name, None, None, None)?;
        let spec_path = paths.session_dir.join("launch.json");
        let raw = match std::fs::read(&spec_path) {
            Ok(raw) if raw.len() <= MAX_RUNTIME_PROVIDER_RESPONSE => raw,
            Ok(_) => {
                out.push(result(&name, "error", false, "invalid_seat_launch_spec", "launch.json too large"));
                continue;
            }
            Err(_) if !explicit => continue,
            Err(_) => {
                out.push(result(&name, "error", false, "seat_launch_spec_not_found", spec_path.display().to_string()));
                continue;
            }
        };
        let spec: LaunchSpec = match serde_json::from_slice(&raw) {
            Ok(s) => s,
            Err(e) => {
                out.push(result(&name, "error", false, "invalid_seat_launch_spec", e.to_string()));
                continue;
            }
        };
        if spec.seat != name || !shell_safe(&spec.seat) {
            out.push(result(&name, "error", false, "invalid_seat_launch_spec", "seat does not match directory"));
            continue;
        }
        if tag.is_some_and(|t| !spec.tags.iter().any(|x| x == t)) {
            continue;
        }
        let backend = opts
            .backend
            .map(|b| b.as_str().to_owned())
            .or_else(|| (!spec.backend.is_empty()).then(|| spec.backend.clone()))
            .unwrap_or_else(|| "native".to_owned());
        if !matches!(backend.as_str(), "native" | "tmux") {
            out.push(result(&name, "error", false, "invalid_interactive_backend", backend));
            continue;
        }
        let client = ControlClient::unix(&paths.host_socket, timeout);
        let live = match client.request(&status_req()).await {
            Ok(r) if r.code == "ok" => Some(r.state),
            _ => None,
        };
        let args = build_up_start_args(&opts.home_dir, &provider, &spec, &backend);
        if live.is_some() && !opts.restart {
            out.push(result(&name, "already_running", true, "", ""));
            continue;
        }
        if opts.dry_run {
            out.push(result(&name, "dry_run", true, "", args.join(" ")));
            continue;
        }
        if let Some(state) = live {
            let stop = Request {
                op: "stop".to_owned(),
                execution: state.execution.clone(),
                epoch: state.epoch,
                ..Request::default()
            };
            let _ = ControlClient::unix(&paths.host_socket, Duration::from_secs(10)).request(&stop).await;
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while paths.host_socket.exists() && std::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        let exe = match std::env::var_os("HALIGWARD_SANCTUARY_BIN") {
            Some(p) => PathBuf::from(p),
            None => std::env::current_exe()?,
        };
        let status = tokio::time::timeout(
            Duration::from_secs(30),
            tokio::process::Command::new(exe)
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status(),
        )
        .await;
        let action = if opts.restart { "restarted" } else { "started" };
        match status {
            Ok(Ok(s)) if s.success() => out.push(result(&name, action, true, "", "")),
            Ok(Ok(s)) => out.push(result(&name, action, false, "daemon_start_failed", s.to_string())),
            _ => out.push(result(&name, action, false, "daemon_start_failed", "start did not complete")),
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// guide
// ---------------------------------------------------------------------------

pub(crate) fn render_guide(state: Option<&State>, home: &Path, execution: &str) -> String {
    let mut b = String::new();
    b.push_str(&format!("# Sanctuary Session Guide: `{execution}`\n\n"));
    b.push_str(&format!("- **Home**: `{}`\n", home.display()));
    let Some(s) = state else {
        b.push_str("- **Status**: no live host or state for this execution.\n\n");
        b.push_str("Start it with `haligward-sanctuary start --execution <id>`.\n\n");
        b.push_str("## Delivery\n\n");
        b.push_str("- Tier 1: `haligward-sanctuary wait` receives queued prompts out-of-band over `host.sock` with atomic ACK.\n");
        b.push_str("- Tier 2: in `interactive` mode, reminders, WakeHooks and nudges wait in `PendingInteractive` until the input box is empty.\n");
        b.push_str("- Preemption: `haligward-sanctuary enqueue --urgent [--interrupt]` prioritizes urgent notices.\n");
        return b;
    };
    let f = s.features.clone().unwrap_or_default();
    let opt = |v: Option<String>| v.unwrap_or_else(|| "unknown".to_owned());
    b.push_str(&format!(
        "- **Mode**: `{}` | **Access**: `{}` | **Epoch**: `{}` | **Sequence**: `{}`\n",
        opt(s.mode.map(|m| m.to_string())),
        opt(s.access_mode.map(|m| m.to_string())),
        s.epoch,
        s.sequence
    ));
    b.push_str(&format!(
        "- **Fence**: `{}` | **Input**: `{}` | **Frozen**: `{}`\n",
        opt(s.fence.map(|m| m.to_string())),
        opt(s.input_state.map(|m| m.to_string())),
        s.frozen
    ));
    b.push_str(&format!(
        "- **Selection**: `{}/{}/{}`\n",
        s.selection.vendor, s.selection.model, s.selection.reasoning
    ));
    b.push_str(&format!(
        "- **WakeHooks**: `{}` (registered: {}) | **Reminders**: `{}` (active: {}) | **ModelSwitch**: `{}` | **Pending Interactive Queue**: `{}` | **Wait Subscribers**: `{}`\n",
        f.wake_hooks,
        s.wake_hooks.len(),
        f.reminders,
        s.reminders.len(),
        f.model_switch,
        s.pending_interactive.len(),
        s.wait_subscribers
    ));
    if let Some(goal) = &s.goal {
        b.push_str(&format!(
            "- **Goal**: `{}` step {}/{}: {}\n",
            goal.state,
            goal.current_index + 1,
            goal.steps.len(),
            goal.spec.objective
        ));
    }
    b.push_str("\n## Delivery\n\n");
    b.push_str("- Tier 1: `haligward-sanctuary wait` receives queued prompts out-of-band over `host.sock` and must ACK them.\n");
    b.push_str("- Tier 2: in `interactive` mode, reminders, WakeHooks and nudges wait in `PendingInteractive` until the input box is empty.\n");
    b.push_str("- Preemption: `haligward-sanctuary enqueue --urgent [--interrupt]` prioritizes urgent notices.\n");
    b.push_str("- Headless: notices are delivered through the runner in monotonic sequence order.\n");
    b
}

// ---------------------------------------------------------------------------
// Fleet freeze / supervise
// ---------------------------------------------------------------------------

const FLEET_OP_CONCURRENCY: usize = 32;
const TMUX_LIST_TIMEOUT: Duration = Duration::from_secs(3);

enum FleetOutcome {
    Done(String, Option<String>),
    Skipped(String, Option<String>),
    Failed(String, String, Option<String>),
}

struct FleetRun {
    report: serde_json::Value,
    live_tmux_sessions: std::collections::HashSet<String>,
}

async fn fleet_op(
    home: &Path,
    except: &[String],
    op: &str,
    reason: &str,
    timeout: Duration,
    excluded_pids: Option<&std::collections::HashSet<i64>>,
) -> FleetRun {
    let mut done = Vec::new();
    let mut skipped = Vec::new();
    let mut failed_pairs: Vec<(String, String)> = Vec::new();
    let mut live_tmux_sessions = std::collections::HashSet::new();
    let mut candidates = Vec::new();
    let mut except_live_probe = Vec::new();

    for (execution, dir) in session_dirs(home) {
        let socket = dir.join("host.sock");
        let has_sock = std::fs::symlink_metadata(&socket).is_ok();
        if except.iter().any(|e| e == &execution) {
            skipped.push(execution.clone());
            if has_sock {
                except_live_probe.push((execution, socket));
            }
            continue;
        }
        // Fast skip historical/dead session directories that have no host.sock.
        if !has_sock {
            skipped.push(execution);
            continue;
        }
        candidates.push((execution, socket));
    }

    let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(FLEET_OP_CONCURRENCY));
    let excluded = excluded_pids.cloned().map(std::sync::Arc::new);
    let mut set = tokio::task::JoinSet::new();
    let mut task_execs = std::collections::HashMap::new();

    for (execution, socket) in candidates {
        let sem = std::sync::Arc::clone(&sem);
        let op = op.to_owned();
        let reason = reason.to_owned();
        let excluded = excluded.clone();
        let exec_name = execution.clone();
        let handle = set.spawn(async move {
            let Ok(_permit) = sem.acquire_owned().await else {
                return FleetOutcome::Failed(execution, "semaphore_closed".to_owned(), None);
            };
            let client = ControlClient::unix(&socket, timeout);
            let state = match client.request(&status_req()).await {
                Ok(r) if r.code == "ok" => r.state,
                Ok(r) => return FleetOutcome::Failed(execution, r.code, None),
                Err(e) if e.code() == "host_unavailable" => {
                    return FleetOutcome::Skipped(execution, None);
                }
                Err(e) => return FleetOutcome::Failed(execution, e.code().to_owned(), None),
            };
            let tmux = (!state.tmux_session.is_empty()).then(|| state.tmux_session.clone());
            // Never freeze the managed session whose workload encloses this CLI caller.
            if op == "freeze"
                && state.runner_pid > 1
                && excluded
                    .as_ref()
                    .is_some_and(|set| set.contains(&state.runner_pid))
            {
                return FleetOutcome::Skipped(execution, tmux);
            }
            let req = Request {
                op,
                execution: state.execution.clone(),
                epoch: state.epoch,
                reason,
                ..Request::default()
            };
            match client.request(&req).await {
                Ok(r) if r.code == "ok" => FleetOutcome::Done(execution, tmux),
                Ok(r) => FleetOutcome::Failed(execution, r.code, tmux),
                Err(e) => FleetOutcome::Failed(execution, e.code().to_owned(), tmux),
            }
        });
        task_execs.insert(handle.id(), exec_name);
    }

    // Also probe live excluded sessions' tmux_session names concurrently so
    // relocated `--state` excluded sessions are never treated as standalone.
    let mut except_set = tokio::task::JoinSet::new();
    for (_, socket) in except_live_probe {
        let sem = std::sync::Arc::clone(&sem);
        except_set.spawn(async move {
            let Ok(_permit) = sem.acquire_owned().await else {
                return None;
            };
            match ControlClient::unix(&socket, timeout).request(&status_req()).await {
                Ok(r) if r.code == "ok" && !r.state.tmux_session.is_empty() => {
                    Some(r.state.tmux_session)
                }
                _ => None,
            }
        });
    }

    while let Some(res) = set.join_next_with_id().await {
        match res {
            Ok((_, FleetOutcome::Done(execution, tmux))) => {
                if let Some(t) = tmux {
                    live_tmux_sessions.insert(t);
                }
                done.push(execution);
            }
            Ok((_, FleetOutcome::Skipped(execution, tmux))) => {
                if let Some(t) = tmux {
                    live_tmux_sessions.insert(t);
                }
                skipped.push(execution);
            }
            Ok((_, FleetOutcome::Failed(execution, code, tmux))) => {
                if let Some(t) = tmux {
                    live_tmux_sessions.insert(t);
                }
                failed_pairs.push((execution, code));
            }
            Err(err) => {
                if let Some(execution) = task_execs.remove(&err.id()) {
                    failed_pairs.push((execution, "internal_task_failed".to_owned()));
                }
            }
        }
    }
    while let Some(res) = except_set.join_next().await {
        if let Ok(Some(t)) = res {
            live_tmux_sessions.insert(t);
        }
    }
    done.sort();
    skipped.sort();
    failed_pairs.sort_by(|a, b| a.0.cmp(&b.0));
    let failed: Vec<serde_json::Value> = failed_pairs
        .into_iter()
        .map(|(execution, code)| serde_json::json!({"execution": execution, "code": code}))
        .collect();
    FleetRun {
        report: serde_json::json!({ "op": op, "done": done, "skipped": skipped, "failed": failed }),
        live_tmux_sessions,
    }
}

/// Collects managed tmux session names from `state.json` snapshots (non-blocking)
/// merged with live `status` mappings collected during `fleet_op`.
fn managed_tmux_sessions(
    home: &Path,
    live: &std::collections::HashSet<String>,
) -> std::collections::HashSet<String> {
    let mut out = live.clone();
    for (_, dir) in session_dirs(home) {
        let (state, _, _, _) = read_state_snapshot(&dir.join("state.json"));
        if let Some(s) = state
            && !s.tmux_session.is_empty()
        {
            out.insert(s.tmux_session);
        }
    }
    out
}

enum TmuxPanesResult {
    Panes(Vec<(String, i64)>),
    Unavailable,
    TimedOut,
}

async fn tmux_panes() -> TmuxPanesResult {
    let Ok(bin) = crate::tmux::tmux_binary() else {
        return TmuxPanesResult::Unavailable;
    };
    let out = match tokio::time::timeout(
        TMUX_LIST_TIMEOUT,
        tokio::process::Command::new(bin)
            .args(["list-panes", "-a", "-F", "#{session_name}\t#{pane_pid}"])
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    {
        Ok(Ok(out)) => out,
        Ok(Err(_)) => return TmuxPanesResult::Unavailable,
        Err(_) => return TmuxPanesResult::TimedOut,
    };
    let panes = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let (s, p) = l.split_once('\t')?;
            Some((s.to_owned(), p.trim().parse().ok()?))
        })
        .collect();
    TmuxPanesResult::Panes(panes)
}

fn signal_pid(pid: i64, sig: nix::sys::signal::Signal) {
    let me = i64::from(std::process::id());
    if pid <= 1 || pid == me {
        return;
    }
    if let Ok(raw) = i32::try_from(pid) {
        let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(raw), sig);
    }
}

/// Merges a standalone tmux freeze record into `records` by unioning PIDs so
/// repeated freeze calls never drop previously recorded recovery PIDs.
fn merge_tmux_freeze_record(
    records: &mut GoSlice<StandaloneTmuxFreezeRecord>,
    session: String,
    pane: i64,
    new_pids: Vec<i64>,
    frozen_at: String,
    reason: String,
) {
    let items = records.make_mut();
    let mut merged_pids = new_pids;
    let mut kept = Vec::with_capacity(items.len());
    for rec in items.drain(..) {
        if rec.session == session && rec.pane_pid == pane {
            merged_pids.extend(rec.pids.iter().copied());
        } else {
            kept.push(rec);
        }
    }
    merged_pids.sort_unstable();
    merged_pids.dedup();
    kept.push(StandaloneTmuxFreezeRecord {
        session,
        pane_pid: pane,
        pids: GoSlice::from(merged_pids),
        frozen_at,
        reason,
    });
    *items = kept;
}

pub(crate) async fn freeze_fleet(
    home: &Path,
    except: &[String],
    reason: &str,
    include_tmux: bool,
    timeout: Duration,
) -> Result<serde_json::Value, TransportError> {
    // Pre-flight home ledger validation BEFORE sending any freeze RPCs so a
    // non-private symlinked home or leaf symlink refuses with zero side effects.
    let mut records = if include_tmux {
        let existing = sanctuary_store::load_frozen_tmux(home)?;
        // Verify home writability/privacy up front before mutating live sessions.
        sanctuary_store::save_frozen_tmux(home, &existing)?;
        Some(existing)
    } else {
        None
    };

    let ancestry = util::caller_and_ancestor_pids_async().await;
    let run = fleet_op(
        home,
        except,
        "freeze",
        reason,
        timeout,
        ancestry.as_ref().ok(),
    )
    .await;
    let mut report = run.report;

    if let Some(ref mut records) = records {
        match tmux_panes().await {
            TmuxPanesResult::TimedOut => {
                report["tmux_error"] = serde_json::json!("tmux_list_timeout");
            }
            TmuxPanesResult::Unavailable => {}
            TmuxPanesResult::Panes(panes) if panes.is_empty() => {}
            TmuxPanesResult::Panes(panes) => match &ancestry {
                Err(_) => {
                    report["tmux_error"] = serde_json::json!("ancestry_unknown");
                }
                Ok(excluded) => {
                    let managed = managed_tmux_sessions(home, &run.live_tmux_sessions);
                    for (session, pane) in panes {
                        if managed.contains(&session) || except.contains(&session) {
                            continue;
                        }
                        // Never freeze the pane that encloses the caller's own shell.
                        if excluded.contains(&pane) {
                            continue;
                        }
                        let mut pids = vec![pane];
                        pids.extend(util::descendant_pids(pane).await);
                        pids.sort_unstable();
                        pids.dedup();
                        pids.retain(|p| *p > 1 && !excluded.contains(p));
                        if pids.is_empty() {
                            continue;
                        }
                        for pid in &pids {
                            signal_pid(*pid, nix::sys::signal::Signal::SIGSTOP);
                        }
                        merge_tmux_freeze_record(
                            records,
                            session,
                            pane,
                            pids,
                            util::now_rfc3339(),
                            reason.to_owned(),
                        );
                    }
                }
            },
        }
        if let Err(err) = sanctuary_store::save_frozen_tmux(home, records) {
            report["tmux_error"] = serde_json::json!(err.as_code());
        }
        report["tmux_frozen"] = serde_json::json!(records.len());
    }
    Ok(report)
}

pub(crate) async fn unfreeze_fleet(
    home: &Path,
    except: &[String],
    include_tmux: bool,
    timeout: Duration,
) -> Result<serde_json::Value, TransportError> {
    // Pre-flight home ledger read before mutating live sessions.
    let records = if include_tmux {
        Some(sanctuary_store::load_frozen_tmux(home)?)
    } else {
        None
    };

    let run = fleet_op(home, except, "unfreeze", "", timeout, None).await;
    let mut report = run.report;

    if let Some(records) = records {
        let mut remaining = Vec::new();
        let mut unfrozen = 0usize;
        for record in records.iter() {
            if except.iter().any(|e| e == &record.session) {
                remaining.push(record.clone());
                continue;
            }
            // Do not exclude ancestors from SIGCONT: resuming a stopped ancestor is required,
            // and SIGCONT on a running process is a harmless no-op.
            for pid in record.pids.iter() {
                if util::pid_alive(*pid) {
                    signal_pid(*pid, nix::sys::signal::Signal::SIGCONT);
                }
            }
            unfrozen += 1;
        }
        if remaining.is_empty() {
            sanctuary_store::remove_frozen_tmux(home)?;
        } else {
            sanctuary_store::save_frozen_tmux(home, &GoSlice::from(remaining))?;
        }
        report["tmux_unfrozen"] = serde_json::json!(unfrozen);
    }
    Ok(report)
}

/// Periodically pings `goal.status` on every live host until SIGINT/SIGTERM.
pub(crate) async fn run_supervise_daemon(home: PathBuf, interval: Duration) -> Result<(), TransportError> {
    use tokio::signal::unix::{SignalKind, signal};
    let interval = if interval.is_zero() {
        Duration::from_millis(500)
    } else {
        interval
    };
    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    loop {
        tokio::select! {
            _ = term.recv() => return Ok(()),
            _ = int.recv() => return Ok(()),
            () = tokio::time::sleep(interval) => {}
        }
        for s in list_sessions(&home, true, Duration::from_millis(200)).await? {
            let socket = home.join("sessions").join(&s.execution).join("host.sock");
            let req = Request {
                op: "goal.status".to_owned(),
                ..Request::default()
            };
            let _ = ControlClient::unix(socket, Duration::from_millis(200)).request(&req).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Claim: resolve_runtime_provider_with enforces SPEC-009 precedence:
    // explicit configured value > HALIGWARD > ARCHON > CURATOR > default,
    // ignoring blank/whitespace entries.
    #[test]
    fn runtime_provider_precedence_matches_spec_009() {
        let all_env = |key: &str| match key {
            "HALIGWARD_RUNTIME_PROVIDER" => Some("  /env/haligward  ".to_owned()),
            "ARCHON_RUNTIME_PROVIDER" => Some("/env/archon".to_owned()),
            "CURATOR_RUNTIME_PROVIDER" => Some("/env/curator".to_owned()),
            _ => None,
        };
        assert_eq!(
            resolve_runtime_provider_with(Some(" /cli/override "), all_env),
            "/cli/override"
        );
        assert_eq!(resolve_runtime_provider_with(Some("   "), all_env), "/env/haligward");
        assert_eq!(resolve_runtime_provider_with(None, all_env), "/env/haligward");

        let archon_and_curator = |key: &str| match key {
            "HALIGWARD_RUNTIME_PROVIDER" => Some("  ".to_owned()),
            "ARCHON_RUNTIME_PROVIDER" => Some("/env/archon".to_owned()),
            "CURATOR_RUNTIME_PROVIDER" => Some("/env/curator".to_owned()),
            _ => None,
        };
        assert_eq!(
            resolve_runtime_provider_with(None, archon_and_curator),
            "/env/archon"
        );

        let curator_only = |key: &str| match key {
            "CURATOR_RUNTIME_PROVIDER" => Some("/env/curator".to_owned()),
            _ => None,
        };
        assert_eq!(
            resolve_runtime_provider_with(None, curator_only),
            "/env/curator"
        );
        assert_eq!(
            resolve_runtime_provider_with(None, |_| None),
            DEFAULT_RUNTIME_PROVIDER
        );
    }

    // Claim: merge_tmux_freeze_record unions PIDs across repeated freezes and
    // coalesces duplicate (session, pane_pid) records so recovery PIDs are never lost.
    #[test]
    fn merge_tmux_freeze_record_unions_recovery_pids() {
        let mut records = GoSlice::from(vec![
            StandaloneTmuxFreezeRecord {
                session: "work".into(),
                pane_pid: 100,
                pids: GoSlice::from(vec![100, 101, 102]),
                frozen_at: "t1".into(),
                reason: "r1".into(),
            },
            StandaloneTmuxFreezeRecord {
                session: "work".into(),
                pane_pid: 100,
                pids: GoSlice::from(vec![100, 103]),
                frozen_at: "t2".into(),
                reason: "r2".into(),
            },
            StandaloneTmuxFreezeRecord {
                session: "other".into(),
                pane_pid: 200,
                pids: GoSlice::from(vec![200]),
                frozen_at: "t1".into(),
                reason: "r1".into(),
            },
        ]);
        merge_tmux_freeze_record(&mut records, "work".into(), 100, vec![100], "t3".into(), "r3".into());
        assert_eq!(records.len(), 2);
        let work = records.iter().find(|r| r.session == "work").map(|r| r.pids.as_slice());
        assert_eq!(work, Some([100, 101, 102, 103].as_slice()));
    }
}
