//! Tier-1 `wait` two-phase delivery (HS-RSHELL-004) and non-starvation.

mod common;
use common::*;
use sanctuary_transport::WaitResult;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

async fn wait_for_waiters(cfg: &sanctuary_transport::HostConfig, n: i64) -> TestResult {
    wait_state(cfg, Duration::from_secs(10), |s| s.wait_subscribers >= n).await?;
    Ok(())
}

// Claim: a notice enqueued while a waiter is registered is offered as a
// WaitDelivery, removed only after the matching WaitAck (`acked`), and is
// not delivered to the headless runner.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_phase_ack_removes_items() -> TestResult {
    let home = tmp_home()?;
    let host = start(cfg(home.path(), "wait-ack")?).await?;
    let c = client(&host.cfg);
    let waiter = tokio::spawn(async move { c.wait("wait-ack", Duration::from_secs(20)).await });
    wait_for_waiters(&host.cfg, 1).await?;
    assert_eq!(enqueue(&host.cfg, "w1", "hello waiter").await?.code, "ok");
    match waiter.await?? {
        WaitResult::Delivered { delivery, state } => {
            assert_eq!(delivery.combined, "hello waiter");
            assert!(state.pending_interactive.is_empty());
            assert!(state.records.is_empty());
        }
        WaitResult::Timeout { .. } => return Err("expected delivery".into()),
    }
    stop(host).await?;
    Ok(())
}

// Claim: a waiter that disconnects after receiving a delivery without ACK
// leaves the items queued; the next waiter receives the same items.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unacked_disconnect_retains_items() -> TestResult {
    let home = tmp_home()?;
    let host = start(cfg(home.path(), "wait-drop")?).await?;
    let mut raw = tokio::net::UnixStream::connect(&host.cfg.host_socket).await?;
    raw.write_all(b"{\"op\":\"wait\",\"execution\":\"wait-drop\",\"wait_timeout_ms\":20000}\n").await?;
    wait_for_waiters(&host.cfg, 1).await?;
    assert_eq!(enqueue(&host.cfg, "keep", "must survive").await?.code, "ok");
    let mut reader = BufReader::new(raw);
    let mut line = String::new();
    reader.read_line(&mut line).await?;
    let offer: sanctuary_wire::Response = serde_json::from_str(&line)?;
    assert!(offer.wait_delivery.is_some());
    drop(reader);
    let st = wait_state(&host.cfg, Duration::from_secs(10), |s| s.wait_subscribers == 0).await?;
    assert_eq!(st.pending_interactive.len(), 1);
    let again = client(&host.cfg).wait("wait-drop", Duration::from_secs(10)).await?;
    assert!(matches!(again, WaitResult::Delivered { ref delivery, .. } if delivery.combined == "must survive"));
    stop(host).await?;
    Ok(())
}

// Claim: 16 blocked waiters do not consume RPC slots or starve `status`; the
// 17th waiter is refused with `wait_capacity_exceeded`; an idle wait returns
// `Timeout` (positive control for the timeout path).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn status_not_starved_by_waiters() -> TestResult {
    let home = tmp_home()?;
    let host = start(cfg(home.path(), "wait-cap")?).await?;
    let mut waiters = Vec::new();
    for _ in 0..16 {
        let c = client(&host.cfg);
        waiters.push(tokio::spawn(async move { c.wait("wait-cap", Duration::from_secs(30)).await }));
    }
    wait_for_waiters(&host.cfg, 16).await?;
    let started = Instant::now();
    for _ in 0..40 {
        assert_eq!(status(&host.cfg).await?.code, "ok");
    }
    assert!(started.elapsed() < Duration::from_secs(5));
    let refused = client(&host.cfg).wait("wait-cap", Duration::from_secs(1)).await;
    assert!(matches!(refused, Err(ref e) if e.code() == "wait_capacity_exceeded"));
    for w in &waiters {
        w.abort();
    }
    wait_state(&host.cfg, Duration::from_secs(10), |s| s.wait_subscribers == 0).await?;
    let idle = client(&host.cfg).wait("wait-cap", Duration::from_millis(300)).await?;
    assert!(matches!(idle, WaitResult::Timeout { .. }));
    stop(host).await?;
    Ok(())
}

// Claim: with the fence `Held`, a parked waiter is NOT offered the queued
// item (it times out and the item stays queued); after `release`, a waiter
// receives exactly that item (positive control: the gate is the fence, not
// a broken queue).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wait_withheld_while_fence_held() -> TestResult {
    let home = tmp_home()?;
    let host = start(cfg(home.path(), "wait-held")?).await?;
    assert_eq!(call(&host.cfg, "hold", |_| {}).await?.code, "ok");
    let c = client(&host.cfg);
    let parked = tokio::spawn(async move { c.wait("wait-held", Duration::from_millis(1500)).await });
    wait_for_waiters(&host.cfg, 1).await?;
    assert_eq!(enqueue(&host.cfg, "held-1", "not while held").await?.code, "ok");
    match parked.await?? {
        WaitResult::Timeout { state } => assert_eq!(state.pending_interactive.len(), 1),
        WaitResult::Delivered { .. } => return Err("delivered through a held fence".into()),
    }
    let c = client(&host.cfg);
    let waiter = tokio::spawn(async move { c.wait("wait-held", Duration::from_secs(15)).await });
    wait_for_waiters(&host.cfg, 1).await?;
    assert_eq!(call(&host.cfg, "release", |_| {}).await?.code, "ok");
    match waiter.await?? {
        WaitResult::Delivered { delivery, state } => {
            assert_eq!(delivery.combined, "not while held");
            assert!(state.pending_interactive.is_empty());
        }
        WaitResult::Timeout { .. } => return Err("release did not unblock the waiter".into()),
    }
    stop(host).await?;
    Ok(())
}

// Claim: a security-stopped session never hands queued items to a Tier-1
// waiter: the wait times out and the item remains queued.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wait_withheld_after_security_stop() -> TestResult {
    let home = tmp_home()?;
    let mut c = cfg(home.path(), "wait-sec")?;
    c.input_state = Some(sanctuary_wire::WireInputState::SecurityStop);
    let host = start(c).await?;
    assert!(status(&host.cfg).await?.state.security_stopped);
    let cl = client(&host.cfg);
    let parked = tokio::spawn(async move { cl.wait("wait-sec", Duration::from_millis(1500)).await });
    wait_for_waiters(&host.cfg, 1).await?;
    assert_eq!(enqueue(&host.cfg, "sec-1", "never after security stop").await?.code, "ok");
    assert_eq!(status(&host.cfg).await?.state.pending_interactive.len(), 1);
    match parked.await?? {
        WaitResult::Timeout { state } => assert_eq!(state.pending_interactive.len(), 1),
        WaitResult::Delivered { .. } => return Err("delivered after security stop".into()),
    }
    stop(host).await?;
    Ok(())
}

// Regression test for BUG-005 (P0-C): a ControlClient constructed with
// Duration::ZERO I/O timeout calling wait() with Duration::ZERO (unlimited
// wait) must fall back to DEFAULT_IO_TIMEOUT for connect/write/ACK instead of
// failing immediately with `host_response_unknown`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wait_with_zero_io_and_unlimited_wait_timeout_delivers_and_acks() -> TestResult {
    let home = tmp_home()?;
    let host = start(cfg(home.path(), "wait-zero-io")?).await?;
    let c = sanctuary_transport::ControlClient::unix(&host.cfg.host_socket, Duration::ZERO);
    assert!(
        !c.timeout().is_zero(),
        "ControlClient::unix must normalize Duration::ZERO I/O timeout"
    );
    let waiter = tokio::spawn(async move { c.wait("wait-zero-io", Duration::ZERO).await });
    let outcome: TestResult = async {
        wait_for_waiters(&host.cfg, 1).await?;
        assert_eq!(enqueue(&host.cfg, "z1", "unlimited wait works").await?.code, "ok");
        match tokio::time::timeout(Duration::from_secs(10), waiter).await??? {
            WaitResult::Delivered { delivery, state } => {
                assert_eq!(delivery.combined, "unlimited wait works");
                assert!(state.pending_interactive.is_empty());
                Ok(())
            }
            WaitResult::Timeout { .. } => Err("expected delivery".into()),
        }
    }
    .await;
    let stop_res = stop(host).await;
    outcome?;
    stop_res?;
    Ok(())
}
