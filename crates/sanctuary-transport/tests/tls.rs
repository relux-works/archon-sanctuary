//! Remote TLS 1.3 mutual Ed25519 transport (HS-RSHELL-004, HS-SUP-009).

mod common;
use common::*;
use sanctuary_transport::{ControlClient, WaitResult, generate_identity_file, run_host};
use sanctuary_wire::{Request, WireAccessMode};
use std::time::Duration;

fn status_req() -> Request {
    Request { op: "status".to_owned(), ..Request::default() }
}

// Claim: with access_mode=remote, a client whose Ed25519 key is listed in
// authorized_keys is admitted for RPC and streaming wait over TLS 1.3, while
// a client with an unlisted key is rejected at the handshake.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tls_admits_authorized_and_rejects_unknown() -> TestResult {
    let home = tmp_home()?;
    let good = home.path().join("good.key");
    let bad = home.path().join("bad.key");
    let line = generate_identity_file(&good)?;
    generate_identity_file(&bad)?;
    std::fs::write(home.path().join("authorized_keys"), format!("{line}\n"))?;
    let mut c = cfg(home.path(), "remote")?;
    c.access_mode = WireAccessMode::Remote;
    c.tls_listen = Some("127.0.0.1:0".to_owned());
    let host = start(c).await?;
    let addr = std::fs::read_to_string(host.cfg.state_dir.join("tls.addr"))?;
    let ok = ControlClient::tls(addr.trim(), &good, Duration::from_secs(5));
    assert_eq!(ok.request(&status_req()).await?.code, "ok");
    let waited = ok.wait("remote", Duration::from_millis(300)).await?;
    assert!(matches!(waited, WaitResult::Timeout { .. }));
    let denied = ControlClient::tls(addr.trim(), &bad, Duration::from_secs(5));
    assert!(denied.request(&status_req()).await.is_err());
    stop(host).await?;
    Ok(())
}

// Claim: remote mode refuses to start with a missing or empty
// authorized_keys file and leaves no socket behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_requires_authorized_keys() -> TestResult {
    let home = tmp_home()?;
    let mut c = cfg(home.path(), "nokeys")?;
    c.access_mode = WireAccessMode::Remote;
    c.tls_listen = Some("127.0.0.1:0".to_owned());
    let missing = tokio::time::timeout(Duration::from_secs(10), run_host(c.clone())).await?;
    assert!(missing.is_err());
    assert!(!c.host_socket.exists());
    std::fs::write(home.path().join("authorized_keys"), "\n# nothing here\n")?;
    let empty = tokio::time::timeout(Duration::from_secs(10), run_host(c.clone())).await?;
    assert!(empty.is_err());
    assert!(!c.host_socket.exists());
    Ok(())
}
