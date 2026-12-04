#![forbid(unsafe_code)]
//! Thin async transport, PTY/tmux backend, runner, UDS/TLS 1.3 control server,
//! zero FD-leak daemonizer, and supervision runtime (`SPEC-011`).

mod client;
mod detach;
mod host;
mod ipc;
mod ops;
mod pty;
mod runner;
mod server;
mod tls;
mod tmux;
mod unstuck;
mod util;
mod vt;

pub use detach::mark_inherited_fds_cloexec;
pub use ops::{build_up_start_args, resolve_runtime_provider, runtime_provider_call};
pub use tls::{format_authorized_key, generate_identity_file};
pub use unstuck::is_input_ready;

use sanctuary_store::StoreError;
use sanctuary_wire::{
    AttachFrame, DoctorReport, Request, Response, RunnerPlan, Selection, SessionSummary, State,
    WaitDelivery, WireAccessMode, WireInputState, WireInteractiveBackend, WireMode, WireScrollMode,
};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use thiserror::Error;

/// Closed transport & host runtime error surface (`SPEC-011`, `REG-001`).
#[derive(Debug, Error)]
pub enum TransportError {
    #[error("{code}: {message}")]
    Coded { code: String, message: String },
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("host_unavailable: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid_frame: {0}")]
    Json(#[from] serde_json::Error),
}

impl TransportError {
    pub fn coded(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Coded {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn code(&self) -> &str {
        match self {
            Self::Coded { code, .. } => code.as_str(),
            Self::Store(e) => e.as_code(),
            Self::Io(_) => "host_unavailable",
            Self::Json(_) => "invalid_frame",
        }
    }
}

/// Optional cross-UID Unix socket ACL (`SPEC-008`: default `0600`, opt-in `0660` + group).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SocketAcl {
    pub socket_group: Option<String>,
    pub socket_mode: u32,
}

impl Default for SocketAcl {
    fn default() -> Self {
        Self {
            socket_group: None,
            socket_mode: 0o600,
        }
    }
}

/// Outcome of a Tier-1 `wait` two-phase ACK call (`SPEC-005`).
#[derive(Clone, Debug, PartialEq)]
pub enum WaitResult {
    Delivered {
        delivery: WaitDelivery,
        state: State,
    },
    Timeout {
        state: State,
    },
}

/// Client endpoint for `host.sock` (UDS + anti-squatting PeerCred) or remote TLS 1.3 Ed25519.
#[derive(Clone, Debug)]
pub enum ControlEndpoint {
    Unix(PathBuf),
    Tls { addr: String, identity_path: PathBuf },
}

#[derive(Clone, Debug)]
pub struct ControlClient {
    endpoint: ControlEndpoint,
    timeout: Duration,
}

impl ControlClient {
    pub fn unix(socket: impl Into<PathBuf>, timeout: Duration) -> Self {
        Self {
            endpoint: ControlEndpoint::Unix(socket.into()),
            timeout: client::effective_io_timeout(timeout),
        }
    }

    pub fn tls(addr: impl Into<String>, identity_path: impl Into<PathBuf>, timeout: Duration) -> Self {
        Self {
            endpoint: ControlEndpoint::Tls {
                addr: addr.into(),
                identity_path: identity_path.into(),
            },
            timeout: client::effective_io_timeout(timeout),
        }
    }

    pub fn endpoint(&self) -> &ControlEndpoint {
        &self.endpoint
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    pub async fn request(&self, req: &Request) -> Result<Response, TransportError> {
        client::request(&self.endpoint, self.timeout, req).await
    }

    pub async fn raw_request(&self, json_line: &[u8]) -> Result<Response, TransportError> {
        client::raw_request(&self.endpoint, self.timeout, json_line).await
    }

    pub async fn wait(&self, execution: &str, timeout: Duration) -> Result<WaitResult, TransportError> {
        client::wait(&self.endpoint, self.timeout, execution, timeout).await
    }

    pub async fn attach_stream(
        &self,
        execution: &str,
        rows: u16,
        cols: u16,
    ) -> Result<(Response, AttachClientStream), TransportError> {
        let (resp, inner) =
            client::attach(&self.endpoint, self.timeout, execution, rows, cols).await?;
        Ok((
            resp,
            AttachClientStream {
                _private: (),
                inner,
            },
        ))
    }
}

/// Bidirectional NDJSON streaming `attach` client handle (`SPEC-006`).
pub struct AttachClientStream {
    _private: (),
    inner: client::AttachInner,
}

impl AttachClientStream {
    pub async fn send_frame(&mut self, frame: &AttachFrame) -> Result<(), TransportError> {
        self.inner.writer.send(frame).await
    }

    /// Cancel-safe: dropping the future mid-frame keeps the partial bytes
    /// for the next call.
    pub async fn recv_frame(&mut self) -> Result<Option<AttachFrame>, TransportError> {
        self.inner.reader.recv().await
    }

    /// Splits into independently owned halves (e.g. a dedicated reader task
    /// next to an input-forwarding writer).
    pub fn into_split(self) -> (AttachClientWriter, AttachClientReader) {
        let client::AttachInner { reader, writer } = self.inner;
        (
            AttachClientWriter {
                _private: (),
                inner: writer,
            },
            AttachClientReader {
                _private: (),
                inner: reader,
            },
        )
    }
}

/// Write half of a split `attach` stream.
pub struct AttachClientWriter {
    _private: (),
    inner: client::AttachWriterInner,
}

impl AttachClientWriter {
    pub async fn send_frame(&mut self, frame: &AttachFrame) -> Result<(), TransportError> {
        self.inner.send(frame).await
    }
}

/// Read half of a split `attach` stream; `recv_frame` keeps partial frame
/// bytes in a persistent buffer, so it is cancel-safe (`select!`/timeouts).
pub struct AttachClientReader {
    _private: (),
    inner: client::AttachReaderInner,
}

impl AttachClientReader {
    pub async fn recv_frame(&mut self) -> Result<Option<AttachFrame>, TransportError> {
        self.inner.recv().await
    }
}

/// Zero FD-leak `--detach` launcher configuration (`HS-RSHELL-005`).
#[derive(Clone, Debug)]
pub struct DetachConfig {
    pub exe: PathBuf,
    pub args: Vec<String>,
    pub socket_path: PathBuf,
    pub log_path: PathBuf,
    pub stdin_plan: Option<Vec<u8>>,
    pub ready_timeout: Duration,
    pub extra_env: Vec<(String, String)>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DetachReceipt {
    pub host_pid: u32,
    pub socket: PathBuf,
    pub status: Response,
}

pub async fn spawn_detached(cfg: DetachConfig) -> Result<DetachReceipt, TransportError> {
    detach::spawn_detached(cfg).await
}

/// Invoked at startup inside a detached daemon child: calls `setsid()` safely.
pub fn prepare_detached_child_process() -> Result<(), TransportError> {
    detach::prepare_detached_child_process()
}

/// Full configuration for `run_host` (`start` or `serve`).
#[derive(Clone, Debug)]
pub struct HostConfig {
    pub execution: String,
    pub home_dir: PathBuf,
    pub state_dir: PathBuf,
    pub host_socket: PathBuf,
    pub runner_socket: PathBuf,
    pub socket_acl: SocketAcl,
    pub adapter: String,
    pub mode: WireMode,
    pub interactive_backend: WireInteractiveBackend,
    pub scrollback_lines: i64,
    pub scroll_mode: WireScrollMode,
    pub detach_key: String,
    pub cmd: Option<String>,
    pub tmux_session: Option<String>,
    pub runner_pid: Option<i64>,
    pub access_mode: WireAccessMode,
    pub tls_listen: Option<String>,
    pub unstuck_config: Option<PathBuf>,
    pub notice_mode: String,
    pub selection: Selection,
    pub input_state: Option<WireInputState>,
    pub io_timeout: Duration,
    pub poll_interval: Duration,
    pub stop_signal: String,
    pub workspace: PathBuf,
    pub supervisor: Option<String>,
    pub supervisor_socket: Option<PathBuf>,
    pub auto_supervisor_hook: bool,
    pub fresh: bool,
    pub plan: Option<RunnerPlan>,
    pub spawn_runner: bool,
    pub runtime_provider: Option<String>,
}

impl HostConfig {
    /// Defaults for a session under `home_dir/sessions/<execution>`:
    /// headless `json-fixture`, in-process runner, local access, `0600` ACL.
    pub fn for_session(home_dir: &Path, execution: &str) -> Result<Self, TransportError> {
        let paths =
            sanctuary_store::resolve_session_paths(Some(home_dir), execution, None, None, None)?;
        Ok(Self {
            execution: execution.to_owned(),
            home_dir: paths.home_dir,
            state_dir: paths.state_dir,
            host_socket: paths.host_socket,
            runner_socket: paths.runner_socket,
            socket_acl: SocketAcl::default(),
            adapter: "json-fixture".to_owned(),
            mode: WireMode::Headless,
            interactive_backend: WireInteractiveBackend::Native,
            scrollback_lines: 50_000,
            scroll_mode: WireScrollMode::Native,
            detach_key: "ctrl-] d".to_owned(),
            cmd: None,
            tmux_session: None,
            runner_pid: None,
            access_mode: WireAccessMode::Local,
            tls_listen: None,
            unstuck_config: None,
            notice_mode: String::new(),
            selection: Selection {
                vendor: "fixture".to_owned(),
                model: "fixture-model".to_owned(),
                reasoning: "medium".to_owned(),
            },
            input_state: None,
            io_timeout: Duration::from_secs(5),
            poll_interval: Duration::from_millis(200),
            stop_signal: "term".to_owned(),
            workspace: PathBuf::new(),
            supervisor: None,
            supervisor_socket: None,
            auto_supervisor_hook: false,
            fresh: false,
            plan: None,
            spawn_runner: true,
            runtime_provider: None,
        })
    }
}

pub async fn run_host(cfg: HostConfig) -> Result<(), TransportError> {
    server::run(cfg).await
}

pub async fn run_supervise_daemon(
    home_dir: PathBuf,
    interval: Duration,
) -> Result<(), TransportError> {
    ops::run_supervise_daemon(home_dir, interval).await
}

pub async fn list_sessions(
    home_dir: &Path,
    active_only: bool,
    timeout: Duration,
) -> Result<Vec<SessionSummary>, TransportError> {
    ops::list_sessions(home_dir, active_only, timeout).await
}

#[derive(Clone, Debug)]
pub struct DoctorOptions {
    pub home_dir: PathBuf,
    pub execution: Option<String>,
    pub active_only: bool,
    pub check_clis: bool,
    pub timeout: Duration,
    pub runtime_provider: Option<String>,
}

pub async fn run_doctor(opts: DoctorOptions) -> Result<DoctorReport, TransportError> {
    ops::run_doctor(opts).await
}

#[derive(Clone, Debug)]
pub struct UpOptions {
    pub home_dir: PathBuf,
    pub seats: Vec<String>,
    pub all: bool,
    pub tag: Option<String>,
    pub backend: Option<WireInteractiveBackend>,
    pub restart: bool,
    pub dry_run: bool,
    pub timeout: Duration,
    pub runtime_provider: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UpSeatResult {
    pub seat: String,
    pub action: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub code: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub message: String,
}

pub async fn run_up(opts: UpOptions) -> Result<Vec<UpSeatResult>, TransportError> {
    ops::run_up(opts).await
}

pub fn render_guide(state: Option<&State>, home_dir: &Path, execution: &str) -> String {
    ops::render_guide(state, home_dir, execution)
}

/// Auto-Unstuck rule schema (`SPEC-003`, `SPEC-004`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UnstuckRule {
    pub id: String,
    pub harness: String,
    pub match_regex: String,
    pub action: String,
    pub payload: String,
    pub cooldown_ms: i64,
    pub max_retries: i64,
    pub notify_supervisor: bool,
    pub match_when_modal: bool,
    pub suggested_action: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnstuckMatch {
    pub rule_id: String,
    pub action: String,
    pub payload: String,
    pub exhausted: bool,
    pub notify_supervisor: bool,
}

pub fn builtin_unstuck_rules() -> Vec<UnstuckRule> {
    unstuck::builtin_rules()
}

pub fn load_unstuck_rules(config_path: Option<&Path>) -> Result<Vec<UnstuckRule>, TransportError> {
    unstuck::load_rules(config_path)
}

pub fn add_unstuck_rule(
    config_path: Option<&Path>,
    rule: UnstuckRule,
) -> Result<PathBuf, TransportError> {
    unstuck::add_rule(config_path, rule)
}

pub fn test_unstuck_text(
    config_path: Option<&Path>,
    harness: &str,
    text: &str,
) -> Result<Option<UnstuckMatch>, TransportError> {
    unstuck::test_text(config_path, harness, text)
}

pub async fn freeze_fleet(
    home_dir: &Path,
    except: &[String],
    reason: &str,
    include_tmux: bool,
    timeout: Duration,
) -> Result<serde_json::Value, TransportError> {
    ops::freeze_fleet(home_dir, except, reason, include_tmux, timeout).await
}

pub async fn unfreeze_fleet(
    home_dir: &Path,
    except: &[String],
    include_tmux: bool,
    timeout: Duration,
) -> Result<serde_json::Value, TransportError> {
    ops::unfreeze_fleet(home_dir, except, include_tmux, timeout).await
}

pub fn run_nop_runner() -> Result<(), TransportError> {
    runner::run_nop_runner()
}

pub fn run_tmux_attach(tmux_session: &str) -> Result<(), TransportError> {
    tmux::attach(tmux_session)
}
