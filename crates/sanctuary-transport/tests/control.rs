//! Guard transitions driven by core verdicts: freeze/unfreeze, locked access,
//! self-goal tokens, model switch and mode switch.

mod common;
use common::*;
use sanctuary_wire::{GoSlice, GoalControl, ModelSwitchControl, RunnerPlan, WireFence, WireMode, WireRecordState};
use std::time::Duration;

fn proc_stat(pid: i64) -> String {
    std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default()
}

// Claim: freeze SIGSTOPs the runner child and blocks delivery
// (`session_frozen`), a second freeze is `already_frozen`; unfreeze resumes
// the process, restores the pre-freeze fence and flushes the queued notice;
// unfreezing again is `not_frozen`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn freeze_stops_runner_and_restores_fence() -> TestResult {
    let home = tmp_home()?;
    let mut c = cfg(home.path(), "freeze")?;
    c.plan = Some(RunnerPlan {
        binary: fixture_bin().display().to_string(),
        args: GoSlice::from(vec!["__nop-runner".to_owned()]),
        cwd: home.path().display().to_string(),
        env: GoSlice::default(),
    });
    let host = start(c).await?;
    let pid = status(&host.cfg).await?.state.runner_pid;
    assert!(pid > 1);
    assert_eq!(enqueue(&host.cfg, "pre", "x").await?.code, "ok");
    wait_state(&host.cfg, Duration::from_secs(10), |s| s.records.iter().all(|r| r.state == WireRecordState::Applied)).await?;
    assert_eq!(call(&host.cfg, "hold", |_| {}).await?.code, "ok");
    assert_eq!(call(&host.cfg, "release", |_| {}).await?.code, "ok");
    let frozen = call(&host.cfg, "freeze", |r| r.reason = "maintenance".to_owned()).await?;
    assert_eq!(frozen.code, "ok");
    assert!(frozen.state.frozen && frozen.state.frozen_pids.contains(&pid));
    assert!(proc_stat(pid).starts_with('T'), "runner not stopped: {}", proc_stat(pid));
    assert_eq!(call(&host.cfg, "freeze", |_| {}).await?.code, "already_frozen");
    assert_eq!(enqueue(&host.cfg, "during", "x").await?.code, "ok");
    tokio::time::sleep(Duration::from_millis(600)).await;
    let st = status(&host.cfg).await?.state;
    assert!(st.records.iter().any(|r| r.notice.id == "during" && r.state == WireRecordState::Queued));
    let thawed = call(&host.cfg, "unfreeze", |_| {}).await?;
    assert_eq!(thawed.code, "ok");
    assert_eq!(thawed.state.fence, Some(WireFence::Open));
    assert!(!proc_stat(pid).starts_with('T'));
    wait_state(&host.cfg, Duration::from_secs(10), |s| s.records.iter().all(|r| r.state == WireRecordState::Applied)).await?;
    assert_eq!(call(&host.cfg, "unfreeze", |_| {}).await?.code, "not_frozen");
    stop(host).await?;
    Ok(())
}

// Claim: a held fence survives freeze/unfreeze (pre_freeze_fence restored).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn held_fence_survives_freeze() -> TestResult {
    let home = tmp_home()?;
    let host = start(cfg(home.path(), "freeze-held")?).await?;
    assert_eq!(call(&host.cfg, "hold", |_| {}).await?.code, "ok");
    assert_eq!(call(&host.cfg, "freeze", |_| {}).await?.code, "ok");
    let st = call(&host.cfg, "unfreeze", |_| {}).await?.state;
    assert_eq!(st.fence, Some(WireFence::Held));
    stop(host).await?;
    Ok(())
}

// Claim: in locked mode external prompts and goals are refused with
// `access_locked`; with the injected self token, goal.set succeeds
// (agent_self_goals) while a wrong token is still refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn locked_mode_and_self_token() -> TestResult {
    let home = tmp_home()?;
    let c = cfg(home.path(), "locked")?;
    let fx = write_fixture(home.path(), &serde_json::json!({"execution": "locked", "home": home.path(), "access": "locked"}))?;
    let token = "0123456789abcdef0123456789abcdef";
    let mut child = std::process::Command::new(fixture_bin())
        .arg("host")
        .arg(&fx)
        .env("HALIGWARD_SESSION_SELF_TOKEN", token)
        .spawn()?;
    wait_ready(&c, Duration::from_secs(10)).await?;
    assert_eq!(enqueue(&c, "ext", "x").await?.code, "access_locked");
    let g = || Some(GoalControl { objective: "self directed".to_owned(), ..GoalControl::default() });
    assert_eq!(call(&c, "goal.set", |r| r.goal = g()).await?.code, "access_locked");
    assert_eq!(call(&c, "goal.set", |r| { r.goal = g(); r.self_token = "f".repeat(32); }).await?.code, "access_locked");
    let ok = call(&c, "goal.set", |r| { r.goal = g(); r.self_token = token.to_owned(); }).await?;
    assert_eq!(ok.code, "ok");
    assert!(ok.state.goal.as_ref().is_some_and(|g| g.spec.self_goal));
    assert_eq!(call(&c, "stop", |_| {}).await?.code, "ok");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while child.try_wait()?.is_none() {
        if std::time::Instant::now() > deadline {
            child.kill()?;
            return Err("locked host did not exit after stop".into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(())
}

// Claim: model.set validates the selection, arms revert-on-event by saving
// the prior selection, writes selection.env with both prefixes, and
// model.revert restores it; invalid selections are refused unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn model_switch_and_revert() -> TestResult {
    let home = tmp_home()?;
    let host = start(cfg(home.path(), "model")?).await?;
    let bad = ModelSwitchControl { vendor: "acme".to_owned(), model: "has space".to_owned(), reasoning: "high".to_owned(), ..ModelSwitchControl::default() };
    let refused = call(&host.cfg, "model.set", |r| r.model_ctrl = Some(bad)).await?;
    assert_eq!(refused.code, "invalid_model_selection");
    assert_eq!(refused.state.selection.model, "fixture-model");
    let next = ModelSwitchControl { vendor: "acme".to_owned(), model: "fast-1".to_owned(), reasoning: "low".to_owned(), revert_on_event: "goal_step".to_owned() };
    let set = call(&host.cfg, "model.set", |r| r.model_ctrl = Some(next)).await?;
    assert_eq!(set.code, "ok");
    assert_eq!(set.state.selection.model, "fast-1");
    assert_eq!(set.state.saved_selection.as_ref().map(|s| s.model.as_str()), Some("fixture-model"));
    let env = std::fs::read_to_string(host.cfg.state_dir.join("selection.env"))?;
    assert!(env.contains("HALIGWARD_MODEL=\"fast-1\"") && env.contains("ARCHON_MODEL=\"fast-1\""));
    let reverted = call(&host.cfg, "model.revert", |_| {}).await?;
    assert_eq!(reverted.state.selection.model, "fixture-model");
    assert!(reverted.state.saved_selection.is_none());
    stop(host).await?;
    Ok(())
}

// Claim: switch_mode to interactive starts the native backend under a new
// epoch while preserving reminders; an unknown mode is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn switch_mode_preserves_reminders() -> TestResult {
    let home = tmp_home()?;
    let mut c = cfg(home.path(), "switch")?;
    c.cmd = Some("exec /bin/cat".to_owned());
    let host = start(c).await?;
    let rem = sanctuary_wire::Reminder { id: "keep".to_owned(), prompt: "p".to_owned(), every_seconds: 3600, ..Default::default() };
    assert_eq!(call(&host.cfg, "reminder.add", |r| r.reminder = Some(rem)).await?.code, "ok");
    assert_eq!(call(&host.cfg, "switch_mode", |r| r.mode = "sideways".to_owned()).await?.code, "invalid_mode");
    let before = status(&host.cfg).await?.state.epoch;
    let switched = call(&host.cfg, "switch_mode", |r| r.mode = "interactive".to_owned()).await?;
    assert_eq!(switched.code, "ok");
    assert_eq!(switched.state.mode, Some(WireMode::Interactive));
    assert_eq!(switched.state.epoch, before + 1);
    assert!(switched.state.reminders.iter().any(|r| r.id == "keep"));
    stop(host).await?;
    Ok(())
}

// Claim: in `locked` access every external hook/reminder mutation
// (`hook.add/remove/clear`, `reminder.add/remove/clear`) plus `enqueue`,
// `switch_mode` and `attach` is refused with `access_locked` and leaves the
// hook and reminder lists empty. Positive control: the same hook/reminder
// requests succeed on a `local` host.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn locked_refuses_external_mutations() -> TestResult {
    use sanctuary_wire::{Reminder, WakeHook, WireAccessMode};
    let hook = || WakeHook {
        id: "lh".to_owned(),
        events: GoSlice::from(vec!["goal_step".to_owned()]),
        command: "true".to_owned(),
        ..WakeHook::default()
    };
    let reminder = || Reminder { id: "lr".to_owned(), prompt: "ping".to_owned(), every_seconds: 60, ..Reminder::default() };

    let home = tmp_home()?;
    let mut c = cfg(home.path(), "locked-mut")?;
    c.access_mode = WireAccessMode::Locked;
    let host = start(c).await?;
    let h = &host.cfg;
    assert_eq!(call(h, "hook.add", |r| r.hook = Some(hook())).await?.code, "access_locked");
    assert_eq!(call(h, "hook.remove", |r| r.hook_id = "lh".to_owned()).await?.code, "access_locked");
    assert_eq!(call(h, "hook.clear", |_| {}).await?.code, "access_locked");
    assert_eq!(call(h, "reminder.add", |r| r.reminder = Some(reminder())).await?.code, "access_locked");
    assert_eq!(call(h, "reminder.remove", |r| r.reminder_id = "lr".to_owned()).await?.code, "access_locked");
    assert_eq!(call(h, "reminder.clear", |_| {}).await?.code, "access_locked");
    assert_eq!(enqueue(h, "ext", "x").await?.code, "access_locked");
    assert_eq!(call(h, "switch_mode", |r| r.mode = "interactive".to_owned()).await?.code, "access_locked");
    let attach = client(h).attach_stream("locked-mut", 24, 80).await;
    assert_eq!(attach.err().map(|e| e.code().to_owned()).as_deref(), Some("access_locked"));
    let st = status(h).await?.state;
    assert!(st.wake_hooks.is_empty() && st.reminders.is_empty());
    assert_eq!(st.mode, Some(WireMode::Headless));
    stop(host).await?;

    let home = tmp_home()?;
    let host = start(cfg(home.path(), "local-mut")?).await?;
    let h = &host.cfg;
    assert_eq!(call(h, "hook.add", |r| r.hook = Some(hook())).await?.code, "ok");
    assert_eq!(call(h, "reminder.add", |r| r.reminder = Some(reminder())).await?.code, "ok");
    assert_eq!(call(h, "hook.remove", |r| r.hook_id = "lh".to_owned()).await?.code, "ok");
    assert_eq!(call(h, "reminder.remove", |r| r.reminder_id = "lr".to_owned()).await?.code, "ok");
    assert_eq!(call(h, "hook.clear", |_| {}).await?.code, "ok");
    assert_eq!(call(h, "reminder.clear", |_| {}).await?.code, "ok");
    stop(host).await?;
    Ok(())
}
