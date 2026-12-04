//! Unit tests for `WakeHook` (`HS-VCORE-009`) and `Reminder` (`HS-VCORE-010`) FSMs.

use sanctuary_core::*;

fn hook(once: bool) -> WakeHookState {
    WakeHookState {
        event_mask: DEFAULT_SUPERVISOR_MASK,
        once,
        fired_count: 0,
        last_trigger_key: 0,
        has_fired: false,
    }
}

fn eval(h: WakeHookState, bit: u32, key: u64) -> WakeDecision {
    evaluate_wake_hook(h, bit, key, false, true)
}

// Claim: a hook fires on a subscribed event with a fresh key, including key 0 before any
// delivery, and skips unsubscribed events (`QUIESCENT` is outside the supervisor mask).
#[test]
fn wake_hook_fires_on_matching_event() {
    assert_eq!(eval(hook(false), WAKE_GOAL_STALLED, 0), WakeDecision::Fire);
    assert_eq!(eval(hook(false), WAKE_QUIESCENT, 1), WakeDecision::Skip);
    assert_eq!(DEFAULT_SUPERVISOR_MASK, WAKE_INTERVENTION_NEEDED | WAKE_GOAL_STALLED | WAKE_GOAL_COMPLETED);
    assert_eq!(WAKE_ALL_MASK & WAKE_UNDEFINED_BITS, 0);
    assert_eq!(WAKE_ALL_MASK | WAKE_UNDEFINED_BITS, u32::MAX);
}

// Claim: frozen sessions and disabled wake hooks never fire.
#[test]
fn wake_hook_gates() {
    assert_eq!(evaluate_wake_hook(hook(false), WAKE_GOAL_STALLED, 1, true, true), WakeDecision::Skip);
    assert_eq!(evaluate_wake_hook(hook(false), WAKE_GOAL_STALLED, 1, false, false), WakeDecision::Skip);
}

// Claim: after a confirmed delivery the same trigger key is deduplicated, while a new key fires.
#[test]
fn wake_hook_dedups_delivered_key() {
    let o = settle_wake_hook(hook(false), 42, DeliveryOutcome::Delivered);
    assert!(!o.remove);
    assert_eq!((o.state.fired_count, o.state.last_trigger_key, o.state.has_fired), (1, 42, true));
    assert_eq!(eval(o.state, WAKE_GOAL_STALLED, 42), WakeDecision::Skip);
    assert_eq!(eval(o.state, WAKE_GOAL_STALLED, 43), WakeDecision::Fire);
}

// Claim: `once` hooks are retired only on `Delivered`; `Failed` keeps them unchanged (retry),
// and a failed attempt does not dedup the key.
#[test]
fn once_hook_removed_only_on_delivery() {
    let failed = settle_wake_hook(hook(true), 42, DeliveryOutcome::Failed);
    assert_eq!(failed, WakeSettleOutcome { state: hook(true), remove: false });
    assert_eq!(eval(failed.state, WAKE_GOAL_STALLED, 42), WakeDecision::Fire);
    assert!(settle_wake_hook(hook(true), 42, DeliveryOutcome::Delivered).remove);
}

// Claim: `fired_count` saturates at `u32::MAX` instead of overflowing.
#[test]
fn fired_count_saturates() {
    let h = WakeHookState { fired_count: u32::MAX, ..hook(false) };
    assert_eq!(settle_wake_hook(h, 1, DeliveryOutcome::Delivered).state.fired_count, u32::MAX);
    assert_eq!(saturating_increment(u32::MAX - 1), u32::MAX);
}

fn timed(every_secs: u64, after_secs: u64, once: bool) -> ReminderState {
    ReminderState {
        enabled: true,
        once,
        every_secs,
        after_secs,
        trigger_event_bit: 0,
        next_fire_ms: 0,
        fired_count: 0,
    }
}

fn event(once: bool) -> ReminderState {
    ReminderState { trigger_event_bit: WAKE_GOAL_STEP, ..timed(0, 0, once) }
}

// Claim: schedules must be exactly one of timed or event-driven, use defined event bits, and stay
// within `MAX_REMINDER_SECS`; valid timed and event schedules are accepted.
#[test]
fn schedule_validation() {
    assert_eq!(validate_reminder_schedule(timed(60, 0, false)), Ok(()));
    assert_eq!(validate_reminder_schedule(timed(0, 5, true)), Ok(()));
    assert_eq!(validate_reminder_schedule(event(false)), Ok(()));
    assert_eq!(validate_reminder_schedule(timed(0, 0, false)), Err(CoreError::InvalidReminderSchedule));
    let mixed = ReminderState { trigger_event_bit: WAKE_GOAL_STEP, ..timed(60, 0, false) };
    assert_eq!(validate_reminder_schedule(mixed), Err(CoreError::InvalidReminderSchedule));
    let undefined = ReminderState { trigger_event_bit: 0x0040, ..timed(0, 0, false) };
    assert_eq!(validate_reminder_schedule(undefined), Err(CoreError::InvalidReminderSchedule));
    assert_eq!(validate_reminder_schedule(timed(MAX_REMINDER_SECS, 0, false)), Ok(()));
    assert_eq!(validate_reminder_schedule(timed(MAX_REMINDER_SECS + 1, 0, false)), Err(CoreError::InvalidReminderSchedule));
}

// Claim: arming sets the first due time from `after_secs` (else `every_secs`) and leaves event
// reminders untouched.
#[test]
fn arm_reminder_sets_first_due_time() {
    assert_eq!(arm_reminder(timed(60, 5, false), 1_000).map(|r| r.next_fire_ms), Ok(6_000));
    assert_eq!(arm_reminder(timed(60, 0, false), 1_000).map(|r| r.next_fire_ms), Ok(61_000));
    assert_eq!(arm_reminder(event(false), 1_000), Ok(event(false)));
    assert_eq!(arm_reminder(timed(60, 0, false), MAX_U64), Err(CoreError::TimestampOverflow));
}

// Claim: timed reminders fire iff `now >= next_fire_ms` (inclusive) and never through the
// event path; event reminders fire only on a matching bit and never through the time path.
#[test]
fn reminder_due_evaluation() {
    let r = ReminderState { next_fire_ms: 5_000, ..timed(60, 0, false) };
    assert_eq!(evaluate_reminder_time(r, 4_999, false, true), ReminderDecision::Skip);
    assert_eq!(evaluate_reminder_time(r, 5_000, false, true), ReminderDecision::Fire);
    assert_eq!(evaluate_reminder_event(r, WAKE_GOAL_STEP, false, true), ReminderDecision::Skip);
    let e = event(false);
    assert_eq!(evaluate_reminder_event(e, WAKE_GOAL_STEP, false, true), ReminderDecision::Fire);
    assert_eq!(evaluate_reminder_event(e, WAKE_UNSTUCK, false, true), ReminderDecision::Skip);
    assert_eq!(evaluate_reminder_time(e, MAX_U64, false, true), ReminderDecision::Skip);
}

// Claim: disabled reminders, frozen sessions, and globally disabled reminders never fire.
#[test]
fn reminder_gates() {
    let r = timed(60, 0, false);
    let off = ReminderState { enabled: false, ..r };
    assert_eq!(evaluate_reminder_time(off, 1, false, true), ReminderDecision::Skip);
    assert_eq!(evaluate_reminder_time(r, 1, true, true), ReminderDecision::Skip);
    assert_eq!(evaluate_reminder_time(r, 1, false, false), ReminderDecision::Skip);
    assert_eq!(evaluate_reminder_event(event(false), WAKE_GOAL_STEP, true, true), ReminderDecision::Skip);
    assert_eq!(evaluate_reminder_time(r, 1, false, true), ReminderDecision::Fire);
}

// Claim: settlement retains repeatable event reminders, re-arms periodic ones at exactly
// `now + every * 1000`, retires `once` and delay-only reminders, and keeps everything on `Failed`.
#[test]
fn reminder_settlement() {
    let kept = settle_reminder(event(false), 1_000, DeliveryOutcome::Delivered);
    assert_eq!(kept.map(|o| (o.remove, o.state.fired_count)), Ok((false, 1)));
    let periodic = settle_reminder(timed(60, 0, false), 1_000, DeliveryOutcome::Delivered);
    assert_eq!(periodic.map(|o| (o.remove, o.state.next_fire_ms)), Ok((false, 61_000)));
    assert_eq!(settle_reminder(event(true), 1, DeliveryOutcome::Delivered).map(|o| o.remove), Ok(true));
    assert_eq!(settle_reminder(timed(0, 5, false), 1, DeliveryOutcome::Delivered).map(|o| o.remove), Ok(true));
    for r in [event(true), event(false), timed(60, 0, true), timed(60, 0, false)] {
        assert_eq!(settle_reminder(r, 1, DeliveryOutcome::Failed), Ok(ReminderSettleOutcome { state: r, remove: false }));
    }
}

// Claim: periodic re-arming fails closed with `TimestampOverflow` exactly when
// `now + every * 1000` exceeds `u64::MAX` (both sides of the boundary).
#[test]
fn reminder_rearm_overflow_boundary() {
    let r = timed(1, 0, false);
    assert_eq!(settle_reminder(r, MAX_U64 - 1_000, DeliveryOutcome::Delivered).map(|o| o.state.next_fire_ms), Ok(MAX_U64));
    assert_eq!(settle_reminder(r, MAX_U64 - 999, DeliveryOutcome::Delivered), Err(CoreError::TimestampOverflow));
    let huge = timed(MAX_REMINDER_SECS + 1, 0, false);
    assert_eq!(settle_reminder(huge, 0, DeliveryOutcome::Delivered), Err(CoreError::TimestampOverflow));
    assert_eq!(compute_next_fire_ms(0, MAX_REMINDER_SECS), Ok(MAX_REMINDER_SECS * MS_PER_SEC));
    assert_eq!(MAX_REMINDER_SECS, u64::MAX / 1000);
}
