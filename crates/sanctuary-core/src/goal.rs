//! Multi-step `GoalChain` FSM and True Quiescence guard (`HS-VCORE-007`, `HS-VCORE-008`).

use crate::types::{CoreError, GoalAction, GoalState, InputState};

/// Goal chain progress.
#[cfg_attr(feature = "debug", derive(Debug, PartialEq, Eq))]
#[derive(Clone, Copy)]
pub struct GoalChainState {
    pub state: GoalState,
    /// Index of the current step (`< step_count` while well-formed).
    pub current_index: u32,
    pub step_count: u32,
    /// Nudges sent for the current step.
    pub nudges_sent: u32,
    pub max_nudges: u32,
    /// Idle duration required before the session counts as quiescent.
    pub grace_ms: u64,
}

/// Next chain state plus the action the shell must perform.
#[cfg_attr(feature = "debug", derive(Debug, PartialEq, Eq))]
#[derive(Clone, Copy)]
pub struct GoalStepOutcome {
    pub state: GoalChainState,
    pub action: GoalAction,
}

/// Shell observation used by the quiescence guard.
#[cfg_attr(feature = "debug", derive(Debug, PartialEq, Eq))]
#[derive(Clone, Copy)]
pub struct QuiescenceProbe {
    pub input_state: InputState,
    /// Descendant / background work items still running.
    pub background_work: u32,
    pub frozen: bool,
    pub elapsed_idle_ms: u64,
}

/// True Quiescence: idle input, no background work, not frozen, idle for at least `grace_ms`.
///
/// ```
/// use sanctuary_core::*;
/// let p = QuiescenceProbe { input_state: InputState::Idle, background_work: 0, frozen: false, elapsed_idle_ms: 500 };
/// assert!(is_truly_quiescent(p, 500));
/// assert!(!is_truly_quiescent(QuiescenceProbe { background_work: 1, ..p }, 500));
/// ```
pub fn is_truly_quiescent(probe: QuiescenceProbe, grace_ms: u64) -> bool {
    matches!(probe.input_state, InputState::Idle)
        && probe.background_work == 0
        && !probe.frozen
        && probe.elapsed_idle_ms >= grace_ms
}

/// Refuses with `InvalidGoalSpec` unless the value is at least `1`.
pub fn check_positive_u32(value: u32) -> Result<(), CoreError> {
    if value == 0 {
        Err(CoreError::InvalidGoalSpec)
    } else {
        Ok(())
    }
}

/// Refuses with `InvalidGoalSpec` unless `grace_ms >= 1`.
pub fn check_positive_grace(grace_ms: u64) -> Result<(), CoreError> {
    if grace_ms == 0 {
        Err(CoreError::InvalidGoalSpec)
    } else {
        Ok(())
    }
}

/// Starts a goal chain at step `0`. Requires `step_count`, `max_nudges` and `grace_ms` to be `>= 1`.
pub fn goal_set(step_count: u32, max_nudges: u32, grace_ms: u64) -> Result<GoalChainState, CoreError> {
    check_positive_u32(step_count)?;
    check_positive_u32(max_nudges)?;
    check_positive_grace(grace_ms)?;
    Ok(GoalChainState {
        state: GoalState::Active,
        current_index: 0,
        step_count,
        nudges_sent: 0,
        max_nudges,
        grace_ms,
    })
}

/// Refuses with `GoalNotActive` unless the chain is `Active`.
pub fn check_goal_active(state: GoalState) -> Result<(), CoreError> {
    match state {
        GoalState::Active => Ok(()),
        _ => Err(CoreError::GoalNotActive),
    }
}

/// Refuses with `GoalPredicateUnmet` unless the step predicate holds.
pub fn check_predicate(predicate_ok: bool) -> Result<(), CoreError> {
    if predicate_ok {
        Ok(())
    } else {
        Err(CoreError::GoalPredicateUnmet)
    }
}

/// Refuses with `InvalidGoalSpec` unless `current_index < step_count`.
pub fn check_index_in_range(chain: GoalChainState) -> Result<(), CoreError> {
    if chain.current_index < chain.step_count {
        Ok(())
    } else {
        Err(CoreError::InvalidGoalSpec)
    }
}

/// Refuses with `InvalidGoalSpec` unless `nudges_sent < max_nudges`.
pub fn check_nudges_in_range(chain: GoalChainState) -> Result<(), CoreError> {
    if chain.nudges_sent < chain.max_nudges {
        Ok(())
    } else {
        Err(CoreError::InvalidGoalSpec)
    }
}

/// Advances past the current step once its predicate holds. The final step transitions the
/// chain to `Satisfied`.
pub fn goal_advance(chain: GoalChainState, predicate_ok: bool) -> Result<GoalStepOutcome, CoreError> {
    check_goal_active(chain.state)?;
    check_predicate(predicate_ok)?;
    check_index_in_range(chain)?;
    let next = chain.current_index + 1;
    if next < chain.step_count {
        Ok(GoalStepOutcome {
            state: GoalChainState {
                state: GoalState::Active,
                current_index: next,
                step_count: chain.step_count,
                nudges_sent: 0,
                max_nudges: chain.max_nudges,
                grace_ms: chain.grace_ms,
            },
            action: GoalAction::AdvanceStep,
        })
    } else {
        Ok(GoalStepOutcome {
            state: GoalChainState {
                state: GoalState::Satisfied,
                current_index: chain.current_index,
                step_count: chain.step_count,
                nudges_sent: 0,
                max_nudges: chain.max_nudges,
                grace_ms: chain.grace_ms,
            },
            action: GoalAction::CompleteGoal,
        })
    }
}

/// Refuses with `NotQuiescent` unless the probe is truly quiescent for `grace_ms`.
pub fn check_quiescent(probe: QuiescenceProbe, grace_ms: u64) -> Result<(), CoreError> {
    if is_truly_quiescent(probe, grace_ms) {
        Ok(())
    } else {
        Err(CoreError::NotQuiescent)
    }
}

/// Sends one nudge for the current step. The `max_nudges`-th nudge exhausts the chain and
/// emits `EmitStalled`.
pub fn goal_nudge(chain: GoalChainState, probe: QuiescenceProbe) -> Result<GoalStepOutcome, CoreError> {
    check_goal_active(chain.state)?;
    check_quiescent(probe, chain.grace_ms)?;
    check_nudges_in_range(chain)?;
    let next = chain.nudges_sent + 1;
    if next < chain.max_nudges {
        Ok(GoalStepOutcome {
            state: GoalChainState {
                state: GoalState::Active,
                current_index: chain.current_index,
                step_count: chain.step_count,
                nudges_sent: next,
                max_nudges: chain.max_nudges,
                grace_ms: chain.grace_ms,
            },
            action: GoalAction::SendNudge,
        })
    } else {
        Ok(GoalStepOutcome {
            state: GoalChainState {
                state: GoalState::Exhausted,
                current_index: chain.current_index,
                step_count: chain.step_count,
                nudges_sent: next,
                max_nudges: chain.max_nudges,
                grace_ms: chain.grace_ms,
            },
            action: GoalAction::EmitStalled,
        })
    }
}
