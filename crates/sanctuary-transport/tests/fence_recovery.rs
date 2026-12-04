//! Regression tests for BUG-006: headless `json-fixture` descendant gating,
//! delayed-`applied` fence reconciliation via Lean-4-verified `reconcile_fence`,
//! `intervention_needed` WakeHook firing on `fence -> unknown | held`, and
//! fail-closed refusal when an `unknown` record has no `applied` proof.

mod common;
use common::*;
use sanctuary_wire::{GoSlice, RunnerPlan, WakeHook, WireFence, WireRecordState};
use std::{
    os::unix::fs::PermissionsExt,
    path::Path,
    time::{Duration, Instant},
};

fn write_script(dir: &Path, name: &str, body: &str) -> Res<String> {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n"))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))?;
    Ok(path.display().to_string())
}

// Positive control (exact `run_lead.sh` repro): a headless `json-fixture`
// script echoes `applied` immediately and then runs a synchronous child
// (`sleep 1.2`) longer than the host's delivery timeout (`io_timeout * 3`).
// Enqueueing seq=1 and seq=2 back-to-back must NOT pipe seq=2 while the child
// is active, must keep `fence == Open`, and must drain seq=2 automatically
// once the child finishes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bug006_descendant_gate_prevents_premature_dispatch_and_flushes_after_child_exits()
-> TestResult {
    let home = tmp_home()?;
    let script = write_script(
        home.path(),
        "lead_loop.sh",
        r#"echo '{"kind":"ready"}'
while IFS= read -r line; do
  if [ -n "$line" ]; then
    echo "$line" | sed 's/"kind":"notice"/"kind":"applied"/'
    case "$line" in
      *SLOW-TURN*)
        /bin/sleep 1.2
        ;;
    esac
  fi
done"#,
    )?;

    let mut c = cfg(home.path(), "lead-gate")?;
    c.io_timeout = Duration::from_millis(300); // delivery timeout = 900ms < 1.2s child!
    c.poll_interval = Duration::from_millis(100);
    c.plan = Some(RunnerPlan {
        binary: "/bin/sh".to_owned(),
        args: GoSlice::from(vec![script]),
        cwd: home.path().display().to_string(),
        env: GoSlice::default(),
    });
    let host = start(c).await?;

    // Enqueue both notices back-to-back (matching the live 17ms race window).
    // Note: `common::notice` sets `reference = id`, so put SLOW-TURN in id.
    assert_eq!(
        enqueue(&host.cfg, "SLOW-TURN-1", "SLOW-TURN work").await?.code,
        "ok"
    );
    assert_eq!(
        enqueue(&host.cfg, "turn-2", "FOLLOW-UP work").await?.code,
        "ok"
    );

    // While `sleep 1.2` is running, SLOW-TURN-1 is Applied, turn-2 stays Queued,
    // and fence MUST stay Open (never timing out into `unknown`!).
    let mid = wait_state(&host.cfg, Duration::from_secs(5), |s| {
        s.records
            .iter()
            .any(|r| r.notice.id == "SLOW-TURN-1" && r.state == WireRecordState::Applied)
    })
    .await?;
    assert_eq!(mid.fence, Some(WireFence::Open));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let during = status(&host.cfg).await?.state;
    assert_eq!(
        during.fence,
        Some(WireFence::Open),
        "descendant gate must keep fence open while child runs: {during:?}"
    );
    assert!(
        during
            .records
            .iter()
            .any(|r| r.notice.id == "turn-2" && r.state == WireRecordState::Queued),
        "turn-2 should remain queued while turn-1's child runs: {:?}",
        during.records
    );

    // Once `sleep 1.2` exits, turn-2 drains automatically and fence stays Open.
    let done = wait_state(&host.cfg, Duration::from_secs(10), |s| {
        s.records.len() == 2 && s.records.iter().all(|r| r.state == WireRecordState::Applied)
    })
    .await?;
    assert_eq!(done.fence, Some(WireFence::Open));
    stop(host).await?;
    Ok(())
}

// Slow-ack recovery: when a runner blocks longer than `io_timeout * 3` BEFORE
// emitting `applied` (no child processes — e.g. already-piped slow turn):
//  1. `fence` transitions to `Unknown` and fires `intervention_needed` WakeHook.
//  2. While no `applied` line exists, `release` fails closed (`reconciliation_required`).
//  3. Once the delayed `applied` line arrives, `reconcile_runner_applied`
//     promotes seq=1 -> `Applied`, reopens `fence -> Open`, and drains seq=2!
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bug006_slow_ack_timeout_fires_intervention_needed_and_reconciles_delayed_applied()
-> TestResult {
    let home = tmp_home()?;
    let hook_log = home.path().join("hook.log");
    let script = write_script(
        home.path(),
        "slow_ack.py",
        r#"exec python3 -u -c '
import json, sys, time
print("{\"kind\":\"ready\"}", flush=True)
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    obj = json.loads(line)
    if "DELAY-ACK" in obj.get("notice", {}).get("reference", ""):
        time.sleep(1.8)
    obj["kind"] = "applied"
    print(json.dumps(obj, separators=(",", ":")), flush=True)
'"#,
    )?;

    let mut c = cfg(home.path(), "slow-ack")?;
    c.io_timeout = Duration::from_millis(300); // delivery timeout = 900ms < 1.8s delay!
    c.poll_interval = Duration::from_millis(100);
    c.plan = Some(RunnerPlan {
        binary: "/bin/sh".to_owned(),
        args: GoSlice::from(vec![script]),
        cwd: home.path().display().to_string(),
        env: GoSlice::from(vec!["PATH=/usr/bin:/bin:/opt/homebrew/bin".to_owned()]),
    });
    let host = start(c).await?;

    let hook_cmd = format!(
        "printf '%s\\n' \"$HALIGWARD_WAKE_EVENT|$HALIGWARD_WAKE_MESSAGE\" >> {}",
        hook_log.display()
    );
    let add = call(&host.cfg, "hook.add", |r| {
        r.hook = Some(WakeHook {
            id: "sup-fence".to_owned(),
            events: GoSlice::from(vec!["intervention_needed".to_owned()]),
            command: hook_cmd,
            ..WakeHook::default()
        });
    })
    .await?;
    assert_eq!(add.code, "ok");

    assert_eq!(
        enqueue(&host.cfg, "DELAY-ACK-1", "DELAY-ACK payload").await?.code,
        "ok"
    );
    assert_eq!(
        enqueue(&host.cfg, "after-2", "follow-up payload").await?.code,
        "ok"
    );

    // 1. Wait for delivery timeout -> fence transitions to Unknown.
    let fenced = wait_state(&host.cfg, Duration::from_secs(5), |s| {
        s.fence == Some(WireFence::Unknown)
    })
    .await?;
    assert!(fenced
        .records
        .iter()
        .any(|r| r.notice.id == "DELAY-ACK-1" && r.state == WireRecordState::Unknown));
    assert!(fenced
        .records
        .iter()
        .any(|r| r.notice.id == "after-2" && r.state == WireRecordState::Queued));

    // 2. While `DELAY-ACK-1` is genuinely unacked, `release` MUST refuse fail-closed.
    let refused = call(&host.cfg, "release", |_| {}).await?;
    assert_eq!(refused.code, "reconciliation_required");

    // 3. `intervention_needed` WakeHook MUST have fired for `fence -> unknown`.
    let hook_deadline = Instant::now() + Duration::from_secs(5);
    while !hook_log.exists() && Instant::now() < hook_deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let hook_text = std::fs::read_to_string(&hook_log)?;
    assert!(
        hook_text.contains("intervention_needed")
            && hook_text.contains("fence transitioned to unknown")
            && hook_text.contains("DELAY-ACK-1"),
        "expected intervention_needed WakeHook on fence unknown; got {hook_text:?}"
    );

    // 4. Once delayed `applied` arrives (~1.8s), tick reconciles `slow-1`,
    //    reopens `fence -> Open`, and drains `after-2 -> Applied`!
    let recovered = wait_state(&host.cfg, Duration::from_secs(10), |s| {
        s.fence == Some(WireFence::Open)
            && s.records.len() == 2
            && s.records.iter().all(|r| r.state == WireRecordState::Applied)
    })
    .await?;
    assert_eq!(recovered.fence, Some(WireFence::Open));
    stop(host).await?;
    Ok(())
}

// Negative control + `hold` WakeHook:
//  1. `hold` transitions `Open -> Held` and fires `intervention_needed`;
//     `release` transitions `Held -> Open`.
//  2. When a runner swallows a notice without EVER emitting `applied`, `fence`
//     latches `Unknown`, `intervention_needed` fires, `release` keeps refusing
//     `reconciliation_required`, and subsequent queued notices NEVER dispatch.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bug006_unacked_runner_stays_fenced_and_hold_fires_intervention_needed() -> TestResult {
    let home = tmp_home()?;
    let hook_log = home.path().join("hook.log");
    let script = write_script(
        home.path(),
        "drop_ack.py",
        r#"exec python3 -u -c '
import sys
print("{\"kind\":\"ready\"}", flush=True)
for _ in sys.stdin:
    # Intentionally never emit applied
    pass
'"#,
    )?;

    let mut c = cfg(home.path(), "drop-ack")?;
    c.io_timeout = Duration::from_millis(300);
    c.poll_interval = Duration::from_millis(100);
    c.plan = Some(RunnerPlan {
        binary: "/bin/sh".to_owned(),
        args: GoSlice::from(vec![script]),
        cwd: home.path().display().to_string(),
        env: GoSlice::from(vec!["PATH=/usr/bin:/bin:/opt/homebrew/bin".to_owned()]),
    });
    let host = start(c).await?;

    let hook_cmd = format!(
        "printf '%s\\n' \"$HALIGWARD_WAKE_EVENT|$HALIGWARD_WAKE_MESSAGE\" >> {}",
        hook_log.display()
    );
    assert_eq!(
        call(&host.cfg, "hook.add", |r| {
            r.hook = Some(WakeHook {
                id: "sup-fence-neg".to_owned(),
                events: GoSlice::from(vec!["intervention_needed".to_owned()]),
                command: hook_cmd,
                ..WakeHook::default()
            });
        })
        .await?
        .code,
        "ok"
    );

    // 1. Explicit `hold` fires `intervention_needed`, and `release` reopens it.
    assert_eq!(call(&host.cfg, "hold", |_| {}).await?.code, "ok");
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if std::fs::read_to_string(&hook_log)
            .unwrap_or_default()
            .contains("fence transitioned to held")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let held_log = std::fs::read_to_string(&hook_log)?;
    assert!(
        held_log.contains("fence transitioned to held"),
        "expected intervention_needed on hold; got {held_log:?}"
    );
    assert_eq!(call(&host.cfg, "release", |_| {}).await?.code, "ok");

    // 2. Unacked notice latches `fence == Unknown`, fires `intervention_needed`,
    //    and NEVER dispatches `blocked-2` even after repeated `release` attempts.
    assert_eq!(enqueue(&host.cfg, "drop-1", "will never ack").await?.code, "ok");
    assert_eq!(enqueue(&host.cfg, "blocked-2", "must stay queued").await?.code, "ok");

    wait_state(&host.cfg, Duration::from_secs(5), |s| {
        s.fence == Some(WireFence::Unknown)
    })
    .await?;
    let d2 = Instant::now() + Duration::from_secs(5);
    while Instant::now() < d2 {
        if std::fs::read_to_string(&hook_log)
            .unwrap_or_default()
            .contains("fence transitioned to unknown")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let full_log = std::fs::read_to_string(&hook_log)?;
    assert!(
        full_log.contains("fence transitioned to unknown") && full_log.contains("drop-1"),
        "expected intervention_needed on unknown fence; got {full_log:?}"
    );

    assert_eq!(
        call(&host.cfg, "release", |_| {}).await?.code,
        "reconciliation_required"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    let st = status(&host.cfg).await?.state;
    assert_eq!(st.fence, Some(WireFence::Unknown));
    assert!(st
        .records
        .iter()
        .any(|r| r.notice.id == "blocked-2" && r.state == WireRecordState::Queued));
    stop(host).await?;
    Ok(())
}
