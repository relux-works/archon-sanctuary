//! Unbounded lifetime delivery (HS-RSHELL-007.1) and headless reminder
//! coalescing without renumbering.

mod common;
use common::*;
use sanctuary_wire::{Reminder, WireRecordState};
use std::time::Duration;

// Claim: more than 200 sequential notices (beyond the legacy 32-record and
// 128-write ceilings) are all applied with strictly monotonic sequences while
// the persisted window stays within 32 records.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn soak_beyond_legacy_ceilings() -> TestResult {
    let home = tmp_home()?;
    let host = start(cfg(home.path(), "soak")?).await?;
    let total = 210u64;
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    for i in 1..=total {
        loop {
            if std::time::Instant::now() > deadline {
                return Err(format!("soak stalled at notice {i}").into());
            }
            let resp = enqueue(&host.cfg, &format!("n-{i}"), &format!("notice {i}")).await?;
            match resp.code.as_str() {
                "ok" => break,
                "queue_capacity_exceeded" => tokio::time::sleep(Duration::from_millis(20)).await,
                other => return Err(format!("enqueue {i} refused: {other}").into()),
            }
        }
    }
    let st = wait_state(&host.cfg, Duration::from_secs(60), |s| {
        s.sequence == total && s.records.iter().all(|r| r.state == WireRecordState::Applied)
    })
    .await?;
    assert!(st.records.len() <= 32);
    let seqs: Vec<u64> = st.records.iter().map(|r| r.sequence).collect();
    assert!(seqs.windows(2).all(|w| w[1] == w[0] + 1));
    assert_eq!(seqs.last().copied(), Some(total));
    // The durable state.json agrees with the live view.
    let raw = std::fs::read(host.cfg.state_dir.join("state.json"))?;
    let disk: sanctuary_wire::State = serde_json::from_slice(&raw)?;
    assert_eq!(disk.sequence, total);
    stop(host).await?;
    Ok(())
}

// Claim: with the fence held, the 33rd unapplied notice is refused with
// `queue_capacity_exceeded` and leaves the sequence unchanged; after release
// and delivery the window compacts and enqueue is admitted again (control).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn full_window_refuses_then_compacts() -> TestResult {
    let home = tmp_home()?;
    let host = start(cfg(home.path(), "window")?).await?;
    assert_eq!(call(&host.cfg, "hold", |_| {}).await?.code, "ok");
    for i in 1..=32 {
        assert_eq!(enqueue(&host.cfg, &format!("w-{i}"), "x").await?.code, "ok");
    }
    let refused = enqueue(&host.cfg, "w-33", "x").await?;
    assert_eq!(refused.code, "queue_capacity_exceeded");
    assert_eq!(refused.state.sequence, 32);
    assert!(refused.state.records.iter().all(|r| r.notice.id != "w-33"));
    assert_eq!(call(&host.cfg, "release", |_| {}).await?.code, "ok");
    wait_state(&host.cfg, Duration::from_secs(20), |s| {
        s.records.iter().all(|r| r.state == WireRecordState::Applied)
    })
    .await?;
    assert_eq!(enqueue(&host.cfg, "w-33", "x").await?.code, "ok");
    let st = wait_state(&host.cfg, Duration::from_secs(10), |s| s.sequence == 33).await?;
    assert_eq!(st.records.len(), 32);
    stop(host).await?;
    Ok(())
}

// Claim: a periodic headless reminder that fires repeatedly while delivery is
// fenced keeps exactly one queued `rem-<id>-*` record (latest wins) and never
// renumbers it; it is delivered once the fence is released.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reminder_coalesces_without_renumbering() -> TestResult {
    let home = tmp_home()?;
    let host = start(cfg(home.path(), "coalesce")?).await?;
    assert_eq!(enqueue(&host.cfg, "first", "before reminders").await?.code, "ok");
    wait_state(&host.cfg, Duration::from_secs(10), |s| {
        s.records.iter().all(|r| r.state == WireRecordState::Applied)
    })
    .await?;
    assert_eq!(call(&host.cfg, "hold", |_| {}).await?.code, "ok");
    let reminder = Reminder {
        id: "tick".to_owned(),
        prompt: "periodic check-in".to_owned(),
        every_seconds: 1,
        ..Reminder::default()
    };
    assert_eq!(call(&host.cfg, "reminder.add", |r| r.reminder = Some(reminder)).await?.code, "ok");
    let first = wait_state(&host.cfg, Duration::from_secs(10), |s| {
        s.records.iter().any(|r| r.notice.id.starts_with("rem-tick-"))
    })
    .await?;
    let seq = first.sequence;
    let first_id = first.records.iter().find(|r| r.notice.id.starts_with("rem-tick-")).map(|r| r.notice.id.clone());
    let later = wait_state(&host.cfg, Duration::from_secs(10), |s| {
        s.reminders.iter().any(|r| r.id == "tick" && r.fired_count >= 3)
    })
    .await?;
    let queued: Vec<_> = later.records.iter().filter(|r| r.notice.id.starts_with("rem-tick-")).collect();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].sequence, seq);
    assert_eq!(later.sequence, seq);
    assert_ne!(Some(queued[0].notice.id.clone()), first_id);
    assert_eq!(call(&host.cfg, "release", |_| {}).await?.code, "ok");
    assert_eq!(call(&host.cfg, "reminder.clear", |_| {}).await?.code, "ok");
    wait_state(&host.cfg, Duration::from_secs(10), |s| {
        s.records.iter().all(|r| r.state == WireRecordState::Applied)
    })
    .await?;
    stop(host).await?;
    Ok(())
}
