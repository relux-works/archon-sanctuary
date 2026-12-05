use crate::StoreError;
use sanctuary_wire::{MAX_SOCKET_PATH_BYTES, is_scalar};
use std::{
    ffi::OsString,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

pub const DEFAULT_SHARED_RUN_DIR: &str = "/opt/haligward/run";

pub fn default_home_dir() -> PathBuf {
    default_home_dir_with(|key| std::env::var_os(key), &std::env::temp_dir())
}

/// Injectable environment avoids process-global environment mutation (and keeps
/// tests completely inside tempfile::tempdir()). Empty overrides are ignored.
pub fn default_home_dir_with(
    env: impl Fn(&str) -> Option<OsString>,
    temporary_root: &Path,
) -> PathBuf {
    for key in [
        "HALIGWARD_SANCTUARY_HOME",
        "ARCHON_SANCTUARY_HOME",
        "CURATOR_SESSION_HOST_HOME",
    ] {
        if let Some(path) = env(key) {
            if let Some(text) = path.to_str() {
                if !text.trim().is_empty() {
                    return PathBuf::from(text.trim());
                }
            } else if !path.is_empty() {
                return PathBuf::from(path);
            }
        }
    }
    let Some(home) = env("HOME").filter(|value| !value.is_empty()) else {
        return temporary_root.join("haligward-sanctuary");
    };
    let home = PathBuf::from(home);
    let haligward = home.join(".haligward/sanctuary");
    let archon = home.join(".archon/sanctuary");
    let curator = home.join(".curator/session-host");
    // First existing directory wins; legacy locations keep priority so no
    // existing installation moves. With none present, the historical default
    // is kept for backward compatibility.
    if haligward.exists() {
        haligward
    } else if archon.exists() {
        archon
    } else if curator.exists() {
        curator
    } else {
        haligward
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionPaths {
    pub home_dir: PathBuf,
    pub session_dir: PathBuf,
    pub state_dir: PathBuf,
    pub runner_socket: PathBuf,
    pub host_socket: PathBuf,
    pub output_log: PathBuf,
}

fn execution_component(execution: &str) -> Result<&str, StoreError> {
    let execution = if execution.is_empty() {
        "default"
    } else {
        execution
    };
    if !is_scalar(execution) || execution.contains('/') || matches!(execution, "." | "..") {
        return Err(StoreError::InvalidExecution);
    }
    Ok(execution)
}

pub fn validate_socket_path(path: &Path) -> Result<(), StoreError> {
    if !path.is_absolute()
        || path.as_os_str().as_bytes().len() > MAX_SOCKET_PATH_BYTES
        || path.as_os_str().as_bytes().contains(&0)
    {
        return Err(StoreError::InvalidSocketPath);
    }
    Ok(())
}

/// Empty/None overrides use <home>/sessions/<execution>. A state directory
/// override does not relocate the sockets or output.log (matching Go).
pub fn resolve_session_paths(
    home_dir: Option<&Path>,
    execution: &str,
    state_dir: Option<&Path>,
    runner_socket: Option<&Path>,
    host_socket: Option<&Path>,
) -> Result<SessionPaths, StoreError> {
    let home_dir = home_dir
        .filter(|path| !path.as_os_str().is_empty())
        .map_or_else(default_home_dir, Path::to_owned);
    let session_dir = home_dir
        .join("sessions")
        .join(execution_component(execution)?);
    let state_dir = state_dir
        .filter(|path| !path.as_os_str().is_empty())
        .map_or_else(|| session_dir.clone(), Path::to_owned);
    let runner_socket = runner_socket
        .filter(|path| !path.as_os_str().is_empty())
        .map_or_else(|| session_dir.join("runner.sock"), Path::to_owned);
    let host_socket = host_socket
        .filter(|path| !path.as_os_str().is_empty())
        .map_or_else(|| session_dir.join("host.sock"), Path::to_owned);
    Ok(SessionPaths {
        home_dir,
        state_dir,
        runner_socket,
        host_socket,
        output_log: session_dir.join("output.log"),
        session_dir,
    })
}

pub fn shared_run_socket_path(execution: &str) -> Result<Option<PathBuf>, StoreError> {
    if execution.is_empty() {
        return Ok(None);
    }
    Ok(Some(
        Path::new(DEFAULT_SHARED_RUN_DIR)
            .join(execution_component(execution)?)
            .join("host.sock"),
    ))
}

pub fn resolve_existing_host_socket(
    home_dir: Option<&Path>,
    execution: &str,
) -> Result<PathBuf, StoreError> {
    resolve_existing_host_socket_in(home_dir, execution, Path::new(DEFAULT_SHARED_RUN_DIR))
}

/// Explicit shared root for isolated deployments and tests. This resolves only;
/// peer authentication remains the transport's responsibility.
pub fn resolve_existing_host_socket_in(
    home_dir: Option<&Path>,
    execution: &str,
    shared_root: &Path,
) -> Result<PathBuf, StoreError> {
    let local = resolve_session_paths(home_dir, execution, None, None, None)?.host_socket;
    if local.exists() || execution.is_empty() {
        return Ok(local);
    }
    let shared = shared_root
        .join(execution_component(execution)?)
        .join("host.sock");
    Ok(if shared.exists() { shared } else { local })
}
