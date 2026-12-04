//! `WakeHook` firing, trigger-key deduplication, and one-shot settlement (`HS-VCORE-009`).

use crate::types::{DeliveryOutcome, MAX_U32, WakeDecision};

/// Persistent state of one wake hook.
#[cfg_attr(feature = "debug", derive(Debug, PartialEq, Eq))]
#[derive(Clone, Copy)]
pub struct WakeHookState {
    /// `WAKE_*` event bits this hook subscribes to.
    pub event_mask: u32,
    /// One-shot hook: retired after its first confirmed delivery.
    pub once: bool,
    pub fired_count: u32,
    /// Trigger key of the last confirmed delivery (meaningful only when `has_fired`).
    pub last_trigger_key: u64,
    pub has_fired: bool,
}

/// Hook state after settlement plus the retirement verdict.
#[cfg_attr(feature = "debug", derive(Debug, PartialEq, Eq))]
#[derive(Clone, Copy)]
pub struct WakeSettleOutcome {
    pub state: WakeHookState,
    pub remove: bool,
}

/// `true` when the hook already delivered for `trigger_key`.
pub fn is_duplicate_trigger(hook: WakeHookState, trigger_key: u64) -> bool {
    hook.has_fired && hook.last_trigger_key == trigger_key
}

/// Decides whether the hook fires for `event_bit` / `trigger_key`.
///
/// Skips while frozen, while wake hooks are disabled, on a non-matching event, or on a
/// trigger key that was already delivered.
pub fn evaluate_wake_hook(
    hook: WakeHookState,
    event_bit: u32,
    trigger_key: u64,
    frozen: bool,
    wake_hooks_enabled: bool,
) -> WakeDecision {
    if frozen {
        WakeDecision::Skip
    } else if !wake_hooks_enabled {
        WakeDecision::Skip
    } else if hook.event_mask & event_bit == 0 {
        WakeDecision::Skip
    } else if is_duplicate_trigger(hook, trigger_key) {
        WakeDecision::Skip
    } else {
        WakeDecision::Fire
    }
}

/// Increments a counter, saturating at `MAX_U32`.
pub fn saturating_increment(value: u32) -> u32 {
    if value == MAX_U32 { MAX_U32 } else { value + 1 }
}

/// Settles one delivery attempt.
///
/// `Delivered` records the trigger key, increments `fired_count` and retires `once` hooks;
/// `Failed` leaves the hook untouched and never retires it.
///
/// ```
/// use sanctuary_core::*;
/// let h = WakeHookState { event_mask: WAKE_QUIESCENT, once: true, fired_count: 0, last_trigger_key: 0, has_fired: false };
/// assert!(!settle_wake_hook(h, 42, DeliveryOutcome::Failed).remove);
/// assert!(settle_wake_hook(h, 42, DeliveryOutcome::Delivered).remove);
/// ```
pub fn settle_wake_hook(
    hook: WakeHookState,
    trigger_key: u64,
    outcome: DeliveryOutcome,
) -> WakeSettleOutcome {
    match outcome {
        DeliveryOutcome::Failed => WakeSettleOutcome {
            state: hook,
            remove: false,
        },
        DeliveryOutcome::Delivered => WakeSettleOutcome {
            state: WakeHookState {
                event_mask: hook.event_mask,
                once: hook.once,
                fired_count: saturating_increment(hook.fired_count),
                last_trigger_key: trigger_key,
                has_fired: true,
            },
            remove: hook.once,
        },
    }
}
