//! `Reminder` scheduling, due evaluation, and settlement (`HS-VCORE-010`).
//!
//! Claim: the unchecked raw setter `with_fired` is private (`E0603`); only the settlement
//! functions (`settle_delivered`, `settle_reminder`) advance `fired_count`.
//!
//! ```compile_fail,E0603
//! let _ = sanctuary_core::reminders::with_fired;
//! ```

use crate::hooks::saturating_increment;
use crate::types::{
    CoreError, DeliveryOutcome, MAX_REMINDER_SECS, MAX_U64, MS_PER_SEC, ReminderDecision,
    WAKE_UNDEFINED_BITS,
};

/// Persistent state of one reminder.
#[cfg_attr(feature = "debug", derive(Debug, PartialEq, Eq))]
#[derive(Clone, Copy)]
pub struct ReminderState {
    pub enabled: bool,
    /// One-shot reminder: retired after its first confirmed delivery.
    pub once: bool,
    /// Period in seconds (`0` = not periodic).
    pub every_secs: u64,
    /// Initial delay in seconds (`0` = none).
    pub after_secs: u64,
    /// `WAKE_*` event bit that triggers this reminder (`0` = not event-triggered).
    pub trigger_event_bit: u32,
    /// Absolute due time of timed reminders.
    pub next_fire_ms: u64,
    pub fired_count: u32,
}

/// Reminder state after settlement plus the retirement verdict.
#[cfg_attr(feature = "debug", derive(Debug, PartialEq, Eq))]
#[derive(Clone, Copy)]
pub struct ReminderSettleOutcome {
    pub state: ReminderState,
    pub remove: bool,
}

/// `true` for periodic or delayed (timed) reminders.
pub fn is_timed_reminder(reminder: ReminderState) -> bool {
    reminder.every_secs > 0 || reminder.after_secs > 0
}

/// `true` for event-triggered reminders.
pub fn is_event_reminder(reminder: ReminderState) -> bool {
    reminder.trigger_event_bit != 0
}

/// Refuses with `InvalidReminderSchedule` when `secs` cannot be converted to milliseconds.
pub fn check_secs_in_range(secs: u64) -> Result<(), CoreError> {
    if secs > MAX_REMINDER_SECS {
        Err(CoreError::InvalidReminderSchedule)
    } else {
        Ok(())
    }
}

/// Refuses with `InvalidReminderSchedule` unless the reminder is exactly one of timed or
/// event-triggered and the event bit names only defined `WAKE_*` events.
pub fn check_trigger_kind(reminder: ReminderState) -> Result<(), CoreError> {
    let timed = is_timed_reminder(reminder);
    let event = is_event_reminder(reminder);
    if timed == event {
        Err(CoreError::InvalidReminderSchedule)
    } else if reminder.trigger_event_bit & WAKE_UNDEFINED_BITS != 0 {
        Err(CoreError::InvalidReminderSchedule)
    } else {
        Ok(())
    }
}

/// Validates the reminder schedule.
pub fn validate_reminder_schedule(reminder: ReminderState) -> Result<(), CoreError> {
    check_secs_in_range(reminder.every_secs)?;
    check_secs_in_range(reminder.after_secs)?;
    check_trigger_kind(reminder)
}

/// Refuses with `TimestampOverflow` when `secs * 1000` would overflow `u64`.
pub fn check_secs_convertible(secs: u64) -> Result<(), CoreError> {
    if secs > MAX_REMINDER_SECS {
        Err(CoreError::TimestampOverflow)
    } else {
        Ok(())
    }
}

/// Refuses with `TimestampOverflow` when `now_ms + delta_ms` would overflow `u64`.
pub fn check_add_room(now_ms: u64, delta_ms: u64) -> Result<(), CoreError> {
    if now_ms > MAX_U64 - delta_ms {
        Err(CoreError::TimestampOverflow)
    } else {
        Ok(())
    }
}

/// Checked `now_ms + secs * 1000`.
///
/// ```
/// use sanctuary_core::*;
/// assert_eq!(compute_next_fire_ms(1000, 2).ok(), Some(3000));
/// assert_eq!(compute_next_fire_ms(MAX_U64, 1).err(), Some(CoreError::TimestampOverflow));
/// ```
pub fn compute_next_fire_ms(now_ms: u64, secs: u64) -> Result<u64, CoreError> {
    check_secs_convertible(secs)?;
    let delta_ms = secs * MS_PER_SEC;
    check_add_room(now_ms, delta_ms)?;
    Ok(now_ms + delta_ms)
}

/// Validates the schedule and sets the first due time of a timed reminder
/// (`after_secs` if set, otherwise `every_secs`). Event reminders keep `next_fire_ms`.
pub fn arm_reminder(reminder: ReminderState, now_ms: u64) -> Result<ReminderState, CoreError> {
    validate_reminder_schedule(reminder)?;
    if !is_timed_reminder(reminder) {
        return Ok(reminder);
    }
    let delay_secs = if reminder.after_secs > 0 {
        reminder.after_secs
    } else {
        reminder.every_secs
    };
    let next_fire_ms = compute_next_fire_ms(now_ms, delay_secs)?;
    Ok(ReminderState {
        enabled: reminder.enabled,
        once: reminder.once,
        every_secs: reminder.every_secs,
        after_secs: reminder.after_secs,
        trigger_event_bit: reminder.trigger_event_bit,
        next_fire_ms,
        fired_count: reminder.fired_count,
    })
}

/// `true` unless the reminder is disabled, the session is frozen, or reminders are disabled.
pub fn reminder_gates_open(reminder: ReminderState, frozen: bool, reminders_enabled: bool) -> bool {
    reminder.enabled && !frozen && reminders_enabled
}

/// Time-driven evaluation: timed reminders fire iff `now_ms >= next_fire_ms`.
pub fn evaluate_reminder_time(
    reminder: ReminderState,
    now_ms: u64,
    frozen: bool,
    reminders_enabled: bool,
) -> ReminderDecision {
    if !reminder_gates_open(reminder, frozen, reminders_enabled) {
        ReminderDecision::Skip
    } else if !is_timed_reminder(reminder) {
        ReminderDecision::Skip
    } else if now_ms >= reminder.next_fire_ms {
        ReminderDecision::Fire
    } else {
        ReminderDecision::Skip
    }
}

/// Event-driven evaluation: event reminders fire on a matching event bit.
pub fn evaluate_reminder_event(
    reminder: ReminderState,
    event_bit: u32,
    frozen: bool,
    reminders_enabled: bool,
) -> ReminderDecision {
    if !reminder_gates_open(reminder, frozen, reminders_enabled) {
        ReminderDecision::Skip
    } else if reminder.trigger_event_bit & event_bit == 0 {
        ReminderDecision::Skip
    } else {
        ReminderDecision::Fire
    }
}

/// Copies the reminder with an incremented `fired_count`. Unchecked raw setter: private.
fn with_fired(reminder: ReminderState, next_fire_ms: u64) -> ReminderState {
    ReminderState {
        enabled: reminder.enabled,
        once: reminder.once,
        every_secs: reminder.every_secs,
        after_secs: reminder.after_secs,
        trigger_event_bit: reminder.trigger_event_bit,
        next_fire_ms,
        fired_count: saturating_increment(reminder.fired_count),
    }
}

/// Settles a confirmed delivery.
pub fn settle_delivered(
    reminder: ReminderState,
    now_ms: u64,
) -> Result<ReminderSettleOutcome, CoreError> {
    if reminder.once {
        Ok(ReminderSettleOutcome {
            state: with_fired(reminder, reminder.next_fire_ms),
            remove: true,
        })
    } else if reminder.every_secs > 0 {
        let next_fire_ms = compute_next_fire_ms(now_ms, reminder.every_secs)?;
        Ok(ReminderSettleOutcome {
            state: with_fired(reminder, next_fire_ms),
            remove: false,
        })
    } else {
        // Repeatable event reminders stay armed; a delayed-only reminder has no next due time.
        Ok(ReminderSettleOutcome {
            state: with_fired(reminder, reminder.next_fire_ms),
            remove: !is_event_reminder(reminder),
        })
    }
}

/// Settles one delivery attempt. `Failed` always retains the reminder unchanged.
///
/// ```
/// use sanctuary_core::*;
/// let r = ReminderState { enabled: true, once: false, every_secs: 0, after_secs: 0,
///     trigger_event_bit: WAKE_GOAL_STEP, next_fire_ms: 0, fired_count: 0 };
/// let o = settle_reminder(r, 1000, DeliveryOutcome::Delivered).ok().map(|o| (o.remove, o.state.fired_count));
/// assert_eq!(o, Some((false, 1)));
/// ```
pub fn settle_reminder(
    reminder: ReminderState,
    now_ms: u64,
    outcome: DeliveryOutcome,
) -> Result<ReminderSettleOutcome, CoreError> {
    match outcome {
        DeliveryOutcome::Failed => Ok(ReminderSettleOutcome {
            state: reminder,
            remove: false,
        }),
        DeliveryOutcome::Delivered => settle_delivered(reminder, now_ms),
    }
}
