//! Async WakeHook delivery with transient retry (HS-RSHELL-007.2, HS-RES-001)
//! and event reminders driven by goal transitions (HS-RSHELL-007.4).

mod common;
use common::*;
use sanctuary_wire::{GoSlice, GoalControl, GoalStep, Reminder, Response, State, WakeHook, WireFence, WireInputState};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// Fake target host: `status` is healthy; the first `refusals` enqueues are
/// answered with `refusal_code`, later ones with `ok`.
async fn fake_target(dir: &std::path::Path, refusals: usize, refusal_code: &'static str) -> Res<(std::path::PathBuf, Arc<Mutex<Vec<String>>>)> {
    let sock = dir.join("target.sock");
    let listener = tokio::net::UnixListener::bind(&sock)?;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        let mut enqueues = 0usize;
        while let Ok((stream, _)) = listener.accept().await {
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            if reader.read_line(&mut line).await.is_err() {
                continue;
            }
            let Ok(req) = serde_json::from_str::<sanctuary_wire::Request>(&line) else { continue };
            let code = if req.op == "enqueue" {
                enqueues += 1;
                if let Ok(mut l) = log.lock() {
                    l.push(req.notice.prompt.clone());
                }
                if enqueues <= refusals { refusal_code } else { "ok" }
            } else {
                "ok"
            };
            let resp = Response {
                code: code.to_owned(),
                state: State {
                    version: 1,
                    execution: "target".to_owned(),
                    epoch: 7,
                    fence: Some(WireFence::Open),
                    input_state: Some(WireInputState::Idle),
                    ..State::default()
                },
                ..Response::default()
            };
            let Ok(mut out) = sanctuary_wire::to_go_json(&resp) else { continue };
            out.push('\n');
            let _ = reader.get_mut().write_all(out.as_bytes()).await;
        }
    });
    Ok((sock, seen))
}

fn goal(steps: usize) -> GoalControl {
    GoalControl {
        objective: "ship it".to_owned(),
        steps: GoSlice::from(
            (1..=steps)
                .map(|i| GoalStep { id: format!("s{i}"), objective: format!("step {i}"), ..GoalStep::default() })
                .collect::<Vec<_>>(),
        ),
        ..GoalControl::default()
    }
}

fn hook(id: &str, events: &[&str], once: bool) -> WakeHook {
    WakeHook {
        id: id.to_owned(),
        events: GoSlice::from(events.iter().map(|e| (*e).to_owned()).collect::<Vec<_>>()),
        once,
        ..WakeHook::default()
    }
}

// Claim: a one-shot hook whose target answers `stale_session` twice is
// retried with backoff, delivered on the third attempt and only then
// removed; `status` keeps answering promptly while retries are pending.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wakehook_retries_stale_session_without_stalling_status() -> TestResult {
    let home = tmp_home()?;
    let (sock, seen) = fake_target(home.path(), 2, "stale_session").await?;
    let host = start(cfg(home.path(), "hooks-retry")?).await?;
    let mut h = hook("h-retry", &["goal_step"], true);
    h.target_socket = sock.display().to_string();
    assert_eq!(call(&host.cfg, "hook.add", |r| r.hook = Some(h)).await?.code, "ok");
    assert_eq!(call(&host.cfg, "goal.set", |r| r.goal = Some(goal(2))).await?.code, "ok");
    assert_eq!(call(&host.cfg, "goal.advance", |_| {}).await?.code, "ok");
    for _ in 0..10 {
        let t = Instant::now();
        assert_eq!(status(&host.cfg).await?.code, "ok");
        assert!(t.elapsed() < Duration::from_millis(500));
    }
    let st = wait_state(&host.cfg, Duration::from_secs(15), |s| s.wake_hooks.is_empty()).await?;
    assert!(st.wake_hooks.iter().all(|h| h.id != "h-retry"));
    let prompts = seen.lock().map(|l| l.clone()).unwrap_or_default();
    assert_eq!(prompts.len(), 3);
    assert!(prompts.iter().all(|p| p.contains("goal_step")));
    stop(host).await?;
    Ok(())
}

// Claim: a non-transient refusal (`access_locked`) is not retried; the
// one-shot hook is retained with an observable `last_delivery_error`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn once_hook_retained_on_failure() -> TestResult {
    let home = tmp_home()?;
    let (sock, seen) = fake_target(home.path(), usize::MAX, "access_locked").await?;
    let host = start(cfg(home.path(), "hooks-fail")?).await?;
    let mut h = hook("h-fail", &["goal_step"], true);
    h.target_socket = sock.display().to_string();
    assert_eq!(call(&host.cfg, "hook.add", |r| r.hook = Some(h)).await?.code, "ok");
    assert_eq!(call(&host.cfg, "goal.set", |r| r.goal = Some(goal(2))).await?.code, "ok");
    assert_eq!(call(&host.cfg, "goal.advance", |_| {}).await?.code, "ok");
    let st = wait_state(&host.cfg, Duration::from_secs(10), |s| {
        s.wake_hooks.iter().any(|h| !h.last_delivery_error.is_empty())
    })
    .await?;
    let kept = st.wake_hooks.iter().find(|h| h.id == "h-fail").ok_or("hook removed")?;
    assert!(kept.last_delivery_error.starts_with("access_locked after 1 attempts"));
    assert_eq!(kept.fired_count, 0);
    assert_eq!(seen.lock().map(|l| l.len()).unwrap_or(0), 1);
    stop(host).await?;
    Ok(())
}

// Claim: a repeatable event reminder (`trigger_event=goal_step`, once=false)
// fires on each goal step and stays registered; goal completion fires a
// command hook that sees both HALIGWARD_WAKE_* and ARCHON_WAKE_* variables.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repeatable_event_reminder_and_wake_env() -> TestResult {
    let home = tmp_home()?;
    let host = start(cfg(home.path(), "hooks-ev")?).await?;
    let out = home.path().join("wake.txt");
    let mut h = hook("h-cmd", &["goal_completed"], false);
    h.command = format!(
        "printf '%s %s %s\\n' \"$HALIGWARD_WAKE_EVENT\" \"$ARCHON_WAKE_EVENT\" \"$HALIGWARD_WAKE_EXECUTION\" >> '{}'",
        out.display()
    );
    assert_eq!(call(&host.cfg, "hook.add", |r| r.hook = Some(h)).await?.code, "ok");
    let rem = Reminder { id: "ev".to_owned(), prompt: "step done, sync board".to_owned(), trigger_event: "goal_step".to_owned(), ..Reminder::default() };
    assert_eq!(call(&host.cfg, "reminder.add", |r| r.reminder = Some(rem)).await?.code, "ok");
    assert_eq!(call(&host.cfg, "goal.set", |r| r.goal = Some(goal(3))).await?.code, "ok");
    assert_eq!(call(&host.cfg, "goal.advance", |_| {}).await?.code, "ok");
    assert_eq!(call(&host.cfg, "goal.advance", |_| {}).await?.code, "ok");
    let st = wait_state(&host.cfg, Duration::from_secs(10), |s| {
        s.reminders.iter().any(|r| r.id == "ev" && r.fired_count == 2)
    })
    .await?;
    assert!(st.reminders.iter().any(|r| r.id == "ev" && !r.once));
    assert_eq!(call(&host.cfg, "goal.advance", |_| {}).await?.code, "ok");
    let deadline = Instant::now() + Duration::from_secs(10);
    let text = loop {
        let text = std::fs::read_to_string(&out).unwrap_or_default();
        if !text.is_empty() || Instant::now() > deadline {
            break text;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(text.trim(), "goal_completed goal_completed hooks-ev");
    let st = status(&host.cfg).await?.state;
    assert!(st.wake_hooks.iter().any(|h| h.id == "h-cmd" && h.fired_count == 1));
    stop(host).await?;
    Ok(())
}

// Claim: unknown wake events and target-less hooks are refused with
// `invalid_wake_hook` and leave the hook list unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invalid_hooks_refused() -> TestResult {
    let home = tmp_home()?;
    let host = start(cfg(home.path(), "hooks-bad")?).await?;
    let mut bad = hook("bad", &["teatime"], true);
    bad.command = "true".to_owned();
    assert_eq!(call(&host.cfg, "hook.add", |r| r.hook = Some(bad)).await?.code, "invalid_wake_hook");
    let orphan = hook("orphan", &["goal_step"], true);
    assert_eq!(call(&host.cfg, "hook.add", |r| r.hook = Some(orphan)).await?.code, "invalid_wake_hook");
    assert!(status(&host.cfg).await?.state.wake_hooks.is_empty());
    stop(host).await?;
    Ok(())
}

// Claim: an in-flight delivery of one-shot hook A never settles a hook B
// that replaced A under the same `id`: after A's slow command succeeds, B is
// still registered, untouched (fired_count 0, no delivery error). Positive
// control: A's own delivery did complete (its marker file exists).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replaced_hook_not_settled_by_old_delivery() -> TestResult {
    let home = tmp_home()?;
    let host = start(cfg(home.path(), "hooks-gen")?).await?;
    let marker = home.path().join("a-done");
    let mut a = hook("same", &["goal_step"], true);
    a.command = format!("sleep 1.5; touch '{}'", marker.display());
    assert_eq!(call(&host.cfg, "hook.add", |r| r.hook = Some(a)).await?.code, "ok");
    assert_eq!(call(&host.cfg, "goal.set", |r| r.goal = Some(goal(3))).await?.code, "ok");
    assert_eq!(call(&host.cfg, "goal.advance", |_| {}).await?.code, "ok");
    tokio::time::sleep(Duration::from_millis(400)).await;
    let mut b = hook("same", &["goal_completed"], true);
    b.command = "true".to_owned();
    assert_eq!(call(&host.cfg, "hook.add", |r| r.hook = Some(b)).await?.code, "ok");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !marker.exists() {
        if Instant::now() > deadline {
            return Err("hook A never ran".into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let st = status(&host.cfg).await?.state;
    let kept = st.wake_hooks.iter().find(|h| h.id == "same").ok_or("replacement hook B was removed by A's delivery")?;
    assert_eq!(kept.events.as_slice(), ["goal_completed".to_owned()]);
    assert_eq!(kept.fired_count, 0);
    assert!(kept.last_delivery_error.is_empty());
    stop(host).await?;
    Ok(())
}

// Claim: a `goal.advance` whose CheckCmd is still running when the goal is
// replaced does not advance the new goal: the stale advance answers
// `goal_not_active` and the replacement stays on its first step. Positive
// control: a goal.advance on the replacement then advances it normally.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_check_does_not_advance_replacement_goal() -> TestResult {
    let home = tmp_home()?;
    let host = start(cfg(home.path(), "check-race")?).await?;
    let mut slow = goal(2);
    if let Some(step) = slow.steps.make_mut().first_mut() {
        step.check_cmd = "sleep 1.5".to_owned();
    }
    assert_eq!(call(&host.cfg, "goal.set", |r| r.goal = Some(slow)).await?.code, "ok");
    let old_id = status(&host.cfg).await?.state.goal.ok_or("no goal")?.spec.id;
    let cfg_adv = host.cfg.clone();
    let advance = tokio::spawn(async move { call(&cfg_adv, "goal.advance", |_| {}).await.map(|r| r.code).map_err(|e| e.to_string()) });
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(call(&host.cfg, "goal.set", |r| r.goal = Some(goal(2))).await?.code, "ok");
    let replacement = status(&host.cfg).await?.state.goal.ok_or("no goal")?;
    assert_ne!(replacement.spec.id, old_id);
    assert_eq!(advance.await??, "goal_not_active");
    let st = status(&host.cfg).await?.state.goal.ok_or("goal vanished")?;
    assert_eq!(st.spec.id, replacement.spec.id);
    assert_eq!(st.current_index, 0);
    assert_eq!(call(&host.cfg, "goal.advance", |_| {}).await?.code, "ok");
    assert_eq!(status(&host.cfg).await?.state.goal.ok_or("goal vanished")?.current_index, 1);
    stop(host).await?;
    Ok(())
}
