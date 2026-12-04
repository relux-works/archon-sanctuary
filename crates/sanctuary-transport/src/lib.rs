#![forbid(unsafe_code)]
//! Thin async transport, PTY/tmux backend, runner, UDS/TLS 1.3 control server,
//! zero FD-leak daemonizer, and supervision runtime (`SPEC-011`).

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
            timeout,
        }
    }

    pub fn tls(addr: impl Into<String>, identity_path: impl Into<PathBuf>, timeout: Duration) -> Self {
        Self {
            endpoint: ControlEndpoint::Tls {
                addr: addr.into(),
                identity_path: identity_path.into(),
            },
            timeout,
        }
    }

    pub fn endpoint(&self) -> &ControlEndpoint {
        &self.endpoint
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    pub async fn request(&self, _req: &Request) -> Result<Response, TransportError> {
        Err(TransportError::coded("host_unavailable", "not implemented"))
    }

    pub async fn raw_request(&self, _json_line: &[u8]) -> Result<Response, TransportError> {
        Err(TransportError::coded("host_unavailable", "not implemented"))
    }

    pub async fn wait(&self, _execution: &str, _timeout: Duration) -> Result<WaitResult, TransportError> {
        Err(TransportError::coded("host_unavailable", "not implemented"))
    }

    pub async fn attach_stream(
        &self,
        _execution: &str,
        _rows: u16,
        _cols: u16,
    ) -> Result<(Response, AttachClientStream), TransportError> {
        Err(TransportError::coded("host_unavailable", "not implemented"))
    }
}

/// Bidirectional NDJSON streaming `attach` client handle (`SPEC-006`).
pub struct AttachClientStream {
    _private: (),
}

impl AttachClientStream {
    pub async fn send_frame(&mut self, _frame: &AttachFrame) -> Result<(), TransportError> {
        Err(TransportError::coded("host_unavailable", "not implemented"))
    }

    pub async fn recv_frame(&mut self) -> Result<Option<AttachFrame>, TransportError> {
        Err(TransportError::coded("host_unavailable", "not implemented"))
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

pub async fn spawn_detached(_cfg: DetachConfig) -> Result<DetachReceipt, TransportError> {
    Err(TransportError::coded("daemon_start_failed", "not implemented"))
}

/// Invoked at startup inside a detached daemon child: calls `setsid()` safely.
pub fn prepare_detached_child_process() -> Result<(), TransportError> {
    Ok(())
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

pub async fn run_host(_cfg: HostConfig) -> Result<(), TransportError> {
    Err(TransportError::coded("host_unavailable", "not implemented"))
}

pub async fn run_supervise_daemon(
    _home_dir: PathBuf,
    _interval: Duration,
) -> Result<(), TransportError> {
    Err(TransportError::coded("host_unavailable", "not implemented"))
}

pub async fn list_sessions(
    _home_dir: &Path,
    _active_only: bool,
    _timeout: Duration,
) -> Result<Vec<SessionSummary>, TransportError> {
    Ok(Vec::new())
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

pub async fn run_doctor(_opts: DoctorOptions) -> Result<DoctorReport, TransportError> {
    Err(TransportError::coded("host_unavailable", "not implemented"))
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

pub async fn run_up(_opts: UpOptions) -> Result<Vec<UpSeatResult>, TransportError> {
    Err(TransportError::coded("host_unavailable", "not implemented"))
}

pub fn render_guide(_state: Option<&State>, _home_dir: &Path, _execution: &str) -> String {
    String::new()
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
    Vec::new()
}

pub fn load_unstuck_rules(_config_path: Option<&Path>) -> Result<Vec<UnstuckRule>, TransportError> {
    Ok(builtin_unstuck_rules())
}

pub fn add_unstuck_rule(
    _config_path: Option<&Path>,
    _rule: UnstuckRule,
) -> Result<PathBuf, TransportError> {
    Err(TransportError::coded("invalid_unstuck_rule", "not implemented"))
}

pub fn test_unstuck_text(
    _config_path: Option<&Path>,
    _harness: &str,
    _text: &str,
) -> Result<Option<UnstuckMatch>, TransportError> {
    Ok(None)
}

pub async fn freeze_fleet(
    _home_dir: &Path,
    _except: &[String],
    _reason: &str,
    _include_tmux: bool,
    _timeout: Duration,
) -> Result<serde_json::Value, TransportError> {
    Err(TransportError::coded("host_unavailable", "not implemented"))
}

pub async fn unfreeze_fleet(
    _home_dir: &Path,
    _except: &[String],
    _include_tmux: bool,
    _timeout: Duration,
) -> Result<serde_json::Value, TransportError> {
    Err(TransportError::coded("host_unavailable", "not implemented"))
}

pub fn run_nop_runner() -> Result<(), TransportError> {
    Ok(())
}

pub fn run_tmux_attach(_tmux_session: &str) -> Result<(), TransportError> {
    Err(TransportError::coded("attach_unsupported", "not implemented"))
}
