//! Zero FD-leak, nested-safe `--detach` daemonization (`HS-RSHELL-005`).

use crate::{
    ControlClient, DetachConfig, DetachReceipt, TransportError,
    ipc::{self, SocketProbe},
    util,
};
use nix::fcntl::{FcntlArg, FdFlag, fcntl};
use sanctuary_wire::Request;
use std::{
    fs::{DirBuilder, OpenOptions},
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use tokio::net::UnixStream;

const DETACHED_ENV: [&str; 2] = ["HALIGWARD_SANCTUARY_DETACHED", "ARCHON_SANCTUARY_DETACHED"];
const LOG_TAIL: usize = 2048;
const POLL: Duration = Duration::from_millis(50);

/// Marks every open descriptor `>= 3` close-on-exec so no caller pipe or
/// socket survives into the daemon. Enumerates `/dev/fd` (Darwin) or
/// `/proc/self/fd` (Linux); returns how many descriptors were marked.
pub fn mark_inherited_fds_cloexec() -> Result<usize, TransportError> {
    let dir = ["/dev/fd", "/proc/self/fd"]
        .iter()
        .find(|d| Path::new(d).is_dir())
        .ok_or_else(|| TransportError::coded("daemon_start_failed", "no fd directory"))?;
    let fds: Vec<i32> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse::<i32>().ok())
        .filter(|fd| *fd >= 3)
        .collect();
    let mut marked = 0;
    for fd in fds {
        // The directory handle used for enumeration is already closed (EBADF).
        let Ok(bits) = fcntl(fd, FcntlArg::F_GETFD) else {
            continue;
        };
        let flags = FdFlag::from_bits_truncate(bits) | FdFlag::FD_CLOEXEC;
        if fcntl(fd, FcntlArg::F_SETFD(flags)).is_ok() {
            marked += 1;
        }
    }
    Ok(marked)
}

fn private_plan_file(dir: &Path, plan: &[u8]) -> Result<PathBuf, TransportError> {
    let path = dir.join(format!(".detach-plan-{}", util::random_hex(8)));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(&path)?;
    file.write_all(plan)?;
    file.sync_all()?;
    Ok(path)
}

fn fail(log: &Path, why: &str) -> TransportError {
    fail_with("daemon_start_failed", log, why)
}

fn fail_with(code: &str, log: &Path, why: &str) -> TransportError {
    let tail = util::file_tail(log, LOG_TAIL);
    TransportError::coded(
        code,
        if tail.trim().is_empty() {
            why.to_owned()
        } else {
            format!("{why}; log tail:\n{tail}")
        },
    )
}

pub(crate) async fn spawn_detached(cfg: DetachConfig) -> Result<DetachReceipt, TransportError> {
    let log_dir = cfg
        .log_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .ok_or_else(|| TransportError::coded("daemon_start_failed", "invalid log path"))?;
    if !log_dir.exists() {
        if let Some(parent) = log_dir.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        match DirBuilder::new().mode(0o700).create(&log_dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    // An already-live listener would answer the readiness probe on behalf of
    // an unrelated daemon; refuse before spawning anything (HS-RSHELL-006).
    if ipc::probe_socket(&cfg.socket_path).await.ok() == Some(SocketProbe::Live) {
        return Err(TransportError::coded(
            "host_already_active",
            format!("{} is already accepting connections", cfg.socket_path.display()),
        ));
    }
    mark_inherited_fds_cloexec()?;
    let mut args = cfg.args.clone();
    let plan_file = match cfg.stdin_plan.as_deref() {
        Some(plan) => {
            let path = private_plan_file(&log_dir, plan)?;
            args.push("--plan".to_owned());
            args.push(path.to_string_lossy().into_owned());
            Some(path)
        }
        None => None,
    };
    let cleanup = |p: &Option<PathBuf>| {
        if let Some(p) = p {
            let _ = std::fs::remove_file(p);
        }
    };
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(&cfg.log_path)?;
    let log_err = log.try_clone()?;
    let mut command = Command::new(&cfg.exe);
    command
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err));
    for key in DETACHED_ENV {
        command.env_remove(key);
    }
    command.envs(cfg.extra_env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    // No process_group(): the child must stay a non-leader so its own
    // `setsid()` (prepare_detached_child_process) succeeds.
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            cleanup(&plan_file);
            return Err(fail(&cfg.log_path, &format!("spawn failed: {e}")));
        }
    };
    let ready_timeout = if cfg.ready_timeout.is_zero() {
        Duration::from_secs(5)
    } else {
        cfg.ready_timeout
    };
    let deadline = Instant::now() + ready_timeout;
    let client = ControlClient::unix(&cfg.socket_path, Duration::from_millis(500));
    let status_req = Request {
        op: "status".to_owned(),
        ..Request::default()
    };
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            cleanup(&plan_file);
            return Err(fail(
                &cfg.log_path,
                &format!("daemon exited early ({status})"),
            ));
        }
        if let Ok(resp) = client.request(&status_req).await
            && resp.code == "ok"
        {
            // Only our own child may vouch for readiness: the kernel peer PID
            // of the listener must be the spawned child, and it must still be
            // running (an early exit means someone else answered).
            let peer = listener_peer_pid(&cfg.socket_path).await;
            let alive = matches!(child.try_wait(), Ok(None));
            if alive && peer_matches(peer, child.id()) {
                cleanup(&plan_file);
                return Ok(DetachReceipt {
                    host_pid: child.id(),
                    socket: cfg.socket_path.clone(),
                    status: resp,
                });
            }
            let _ = child.kill();
            let _ = child.wait();
            cleanup(&plan_file);
            return Err(fail_with(
                "host_already_active",
                &cfg.log_path,
                &format!(
                    "host.sock answered from pid {} instead of the spawned daemon {}",
                    peer.map_or_else(|| "unknown".to_owned(), |p| p.to_string()),
                    child.id()
                ),
            ));
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            cleanup(&plan_file);
            return Err(fail(&cfg.log_path, "host.sock never became healthy"));
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Kernel peer PID (`LOCAL_PEEREPID` / `SO_PEERCRED`) of the process that
/// listens on `socket`; `None` when it cannot be determined.
async fn listener_peer_pid(socket: &Path) -> Option<i32> {
    let stream = tokio::time::timeout(Duration::from_millis(500), UnixStream::connect(socket))
        .await
        .ok()?
        .ok()?;
    stream.peer_cred().ok()?.pid()
}

/// Fails closed: an unknown peer PID never vouches for the child.
fn peer_matches(peer: Option<i32>, child: u32) -> bool {
    peer.and_then(|p| u32::try_from(p).ok()) == Some(child)
}

/// Runs inside the detached child before anything else: new session, no
/// controlling terminal. Already being a session leader is not an error.
pub(crate) fn prepare_detached_child_process() -> Result<(), TransportError> {
    match nix::unistd::setsid() {
        Ok(_) => Ok(()),
        Err(nix::errno::Errno::EPERM)
            if nix::unistd::getsid(None).ok() == Some(nix::unistd::getpid()) =>
        {
            Ok(())
        }
        Err(e) => Err(TransportError::coded("daemon_start_failed", format!("setsid: {e}"))),
    }
}
