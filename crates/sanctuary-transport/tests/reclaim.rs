//! Stale-socket reclaim, survivor continuity and `--fresh` safety
//! (HS-RSHELL-006).

mod common;
use common::*;
use sanctuary_transport::run_host;
use sanctuary_wire::{GoSlice, GoalControl, Reminder, WakeHook, WireRecordState};
use std::time::Duration;

// Claim: after the host process is SIGKILLed (leaving a stale host.sock and a
// dead in-process runner), a plain restart reclaims the socket under
// host.lock, gets a new runner_instance and epoch, and preserves the goal,
// hooks, reminders and the monotonic sequence.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn crash_restart_preserves_survivors() -> TestResult {
    let home = tmp_home()?;
    let c = cfg(home.path(), "crash")?;
    let fx = write_fixture(home.path(), &serde_json::json!({"execution": "crash", "home": home.path()}))?;
    let mut child = std::process::Command::new(fixture_bin()).arg("host").arg(&fx).spawn()?;
    wait_ready(&c, Duration::from_secs(10)).await?;
    let g = GoalControl { objective: "survive".to_owned(), ..GoalControl::default() };
    assert_eq!(call(&c, "goal.set", |r| r.goal = Some(g)).await?.code, "ok");
    let h = WakeHook { id: "keep".to_owned(), events: GoSlice::from(vec!["goal_completed".to_owned()]), command: "true".to_owned(), ..WakeHook::default() };
    assert_eq!(call(&c, "hook.add", |r| r.hook = Some(h)).await?.code, "ok");
    let rem = Reminder { id: "later".to_owned(), prompt: "check back".to_owned(), every_seconds: 3600, ..Reminder::default() };
    assert_eq!(call(&c, "reminder.add", |r| r.reminder = Some(rem)).await?.code, "ok");
    for i in 1..=3 {
        assert_eq!(enqueue(&c, &format!("pre-{i}"), "x").await?.code, "ok");
    }
    let before = wait_state(&c, Duration::from_secs(10), |s| {
        s.records.iter().all(|r| r.state == WireRecordState::Applied)
            && s.records.iter().any(|r| r.notice.id == "pre-3")
    })
    .await?;
    child.kill()?;
    child.wait()?;
    assert!(c.host_socket.exists(), "stale socket must remain after SIGKILL");
    let host = start(c.clone()).await?;
    let after = status(&host.cfg).await?.state;
    assert_eq!(after.epoch, before.epoch + 1);
    assert_ne!(after.runner_instance, before.runner_instance);
    assert_eq!(after.sequence, before.sequence);
    assert_eq!(after.goal.as_ref().map(|g| g.spec.objective.as_str()), Some("survive"));
    assert!(after.wake_hooks.iter().any(|h| h.id == "keep"));
    assert!(after.reminders.iter().any(|r| r.id == "later"));
    assert_eq!(enqueue(&host.cfg, "post-1", "x").await?.code, "ok");
    wait_state(&host.cfg, Duration::from_secs(10), |s| s.sequence == before.sequence + 1).await?;
    stop(host).await?;
    Ok(())
}

// Claim: `--fresh` never unlinks state guarded by a live host.lock
// (`host_already_active`), a second plain start is refused the same way,
// and the live host keeps serving with its state intact.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fresh_refuses_live_lock() -> TestResult {
    let home = tmp_home()?;
    let host = start(cfg(home.path(), "live")?).await?;
    assert_eq!(enqueue(&host.cfg, "keep-1", "x").await?.code, "ok");
    let mut fresh = host.cfg.clone();
    fresh.fresh = true;
    let err = tokio::time::timeout(Duration::from_secs(10), run_host(fresh)).await?;
    assert_eq!(err.err().map(|e| e.code().to_owned()).as_deref(), Some("host_already_active"));
    let err = tokio::time::timeout(Duration::from_secs(10), run_host(host.cfg.clone())).await?;
    assert_eq!(err.err().map(|e| e.code().to_owned()).as_deref(), Some("host_already_active"));
    assert!(host.cfg.state_dir.join("state.json").exists());
    let st = status(&host.cfg).await?.state;
    assert!(st.records.iter().any(|r| r.notice.id == "keep-1"));
    stop(host).await?;
    // Positive control: once the lock is released, --fresh starts cleanly.
    let mut fresh = cfg(home.path(), "live")?;
    fresh.fresh = true;
    let host = start(fresh).await?;
    assert!(status(&host.cfg).await?.state.records.is_empty());
    stop(host).await?;
    Ok(())
}
