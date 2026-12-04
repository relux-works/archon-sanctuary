//! `host.sock` framing, strict decoding, 26-op closure and socket ACL.

mod common;
use common::*;
use sanctuary_transport::{SocketAcl, run_host};
use std::{os::unix::fs::PermissionsExt, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

async fn raw(cfg: &sanctuary_transport::HostConfig, bytes: &[u8]) -> Res<sanctuary_wire::Response> {
    let mut s = tokio::net::UnixStream::connect(&cfg.host_socket).await?;
    s.write_all(bytes).await?;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line).await?;
    Ok(serde_json::from_str(&line)?)
}

// Claim: oversized frames, unknown request fields and unknown ops are refused
// with their deterministic codes and change nothing; a well-formed request
// on the same socket succeeds (positive control).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn strict_frames_and_closed_ops() -> TestResult {
    let home = tmp_home()?;
    let host = start(cfg(home.path(), "ipc")?).await?;
    let mut big = vec![b'{'; 70_000];
    big.push(b'\n');
    assert_eq!(raw(&host.cfg, &big).await?.code, "frame_too_large");
    assert_eq!(raw(&host.cfg, b"{\"op\":\"status\",\"bogus\":1}\n").await?.code, "invalid_frame");
    assert_eq!(raw(&host.cfg, b"{\"op\":\"teleport\"}\n").await?.code, "unsupported_operation");
    let stale = raw(&host.cfg, b"{\"op\":\"hold\",\"execution\":\"ipc\",\"epoch\":999}\n").await?;
    assert_eq!(stale.code, "stale_session");
    assert_eq!(stale.state.fence, Some(sanctuary_wire::WireFence::Open));
    assert_eq!(raw(&host.cfg, b"{\"op\":\"status\"}\n").await?.code, "ok");
    let held = call(&host.cfg, "hold", |_| {}).await?;
    assert_eq!(held.code, "ok");
    assert_eq!(held.state.fence, Some(sanctuary_wire::WireFence::Held));
    stop(host).await?;
    Ok(())
}

// Claim: the default ACL binds a 0600 socket inside a 0700 directory.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn default_socket_is_private() -> TestResult {
    let home = tmp_home()?;
    let host = start(cfg(home.path(), "perm")?).await?;
    let sock = std::fs::metadata(&host.cfg.host_socket)?.permissions().mode() & 0o777;
    let dir = std::fs::metadata(host.cfg.host_socket.parent().ok_or("no parent")?)?.permissions().mode() & 0o777;
    assert_eq!(sock, 0o600);
    assert_eq!(dir, 0o700);
    stop(host).await?;
    Ok(())
}

// Claim: opting into 0660 without a socket group, or requesting world bits,
// fails closed before any socket is bound.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_mode_requires_group() -> TestResult {
    let home = tmp_home()?;
    let mut c = cfg(home.path(), "acl")?;
    c.socket_acl = SocketAcl { socket_group: None, socket_mode: 0o660 };
    let err = tokio::time::timeout(Duration::from_secs(10), run_host(c.clone())).await?;
    assert_eq!(err.err().map(|e| e.code().to_owned()).as_deref(), Some("socket_group_required"));
    assert!(!c.host_socket.exists());
    c.socket_acl = SocketAcl { socket_group: Some("staff".to_owned()), socket_mode: 0o666 };
    let err = tokio::time::timeout(Duration::from_secs(10), run_host(c.clone())).await?;
    assert_eq!(err.err().map(|e| e.code().to_owned()).as_deref(), Some("invalid_socket_mode"));
    assert!(!c.host_socket.exists());
    Ok(())
}
