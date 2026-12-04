//! Unit tests for the `GoalChain` FSM and True Quiescence (`HS-VCORE-007`, `HS-VCORE-008`).

use sanctuary_core::*;

fn quiet() -> QuiescenceProbe {
    QuiescenceProbe {
        input_state: InputState::Idle,
        background_work: 0,
        frozen: false,
        elapsed_idle_ms: DEFAULT_GRACE_MS,
    }
}

fn chain(step_count: u32, max_nudges: u32) -> Result<GoalChainState, CoreError> {
    goal_set(step_count, max_nudges, DEFAULT_GRACE_MS)
}

// Claim: `goal_set` starts an `Active` chain at step 0 and rejects zero steps, zero nudges, or a
// zero grace period with `InvalidGoalSpec`.
#[test]
fn goal_set_validates_spec() {
    let g = chain(3, DEFAULT_MAX_NUDGES);
    assert_eq!(
        g,
        Ok(GoalChainState {
            state: GoalState::Active,
            current_index: 0,
            step_count: 3,
            nudges_sent: 0,
            max_nudges: DEFAULT_MAX_NUDGES,
            grace_ms: DEFAULT_GRACE_MS,
        })
    );
    assert_eq!(goal_set(0, 1, 1), Err(CoreError::InvalidGoalSpec));
    assert_eq!(goal_set(1, 0, 1), Err(CoreError::InvalidGoalSpec));
    assert_eq!(goal_set(1, 1, 0), Err(CoreError::InvalidGoalSpec));
    assert_eq!(goal_set(1, 1, 1).map(|g| g.state), Ok(GoalState::Active));
    assert_eq!(CoreError::InvalidGoalSpec.as_code(), "invalid_goal_objective");
}

// Claim: advancing walks every step with nudges reset, and the final step completes the chain as
// `Satisfied`; afterwards the chain refuses with `GoalNotActive`.
#[test]
fn advance_walks_steps_then_satisfies() -> Result<(), CoreError> {
    let g = chain(2, 10)?;
    let g = goal_nudge(g, quiet())?.state;
    assert_eq!(g.nudges_sent, 1);
    let o = goal_advance(g, true)?;
    assert_eq!((o.state.state, o.state.current_index, o.state.nudges_sent, o.action), (GoalState::Active, 1, 0, GoalAction::AdvanceStep));
    let o = goal_advance(o.state, true)?;
    assert_eq!((o.state.state, o.action), (GoalState::Satisfied, GoalAction::CompleteGoal));
    assert_eq!(goal_advance(o.state, true), Err(CoreError::GoalNotActive));
    assert_eq!(goal_nudge(o.state, quiet()), Err(CoreError::GoalNotActive));
    Ok(())
}

// Claim: an unmet predicate refuses `GoalPredicateUnmet` without mutating anything; a corrupt
// index (`current_index >= step_count`) refuses `InvalidGoalSpec`.
#[test]
fn advance_refusals() -> Result<(), CoreError> {
    let g = chain(2, 10)?;
    assert_eq!(goal_advance(g, false), Err(CoreError::GoalPredicateUnmet));
    let corrupt = GoalChainState { current_index: 2, ..g };
    assert_eq!(goal_advance(corrupt, true), Err(CoreError::InvalidGoalSpec));
    let inactive = GoalChainState { state: GoalState::Inactive, ..g };
    assert_eq!(goal_advance(inactive, true), Err(CoreError::GoalNotActive));
    Ok(())
}

// Claim: nudges terminate: exactly `max_nudges` nudges are sent, the last one exhausts the chain
// with `EmitStalled`, and no further nudge is possible.
#[test]
fn nudges_terminate_at_max() -> Result<(), CoreError> {
    let mut g = chain(1, 3)?;
    let mut actions = Vec::new();
    for _ in 0..3 {
        let o = goal_nudge(g, quiet())?;
        actions.push(o.action);
        g = o.state;
    }
    assert_eq!(actions, [GoalAction::SendNudge, GoalAction::SendNudge, GoalAction::EmitStalled]);
    assert_eq!((g.state, g.nudges_sent), (GoalState::Exhausted, 3));
    assert_eq!(goal_nudge(g, quiet()), Err(CoreError::GoalNotActive));
    Ok(())
}

// Claim: a nudge requires True Quiescence and refuses `NotQuiescent` for each violated condition.
#[test]
fn nudge_requires_quiescence() -> Result<(), CoreError> {
    let g = chain(1, 3)?;
    for probe in [
        QuiescenceProbe { input_state: InputState::Busy, ..quiet() },
        QuiescenceProbe { background_work: 1, ..quiet() },
        QuiescenceProbe { frozen: true, ..quiet() },
        QuiescenceProbe { elapsed_idle_ms: DEFAULT_GRACE_MS - 1, ..quiet() },
    ] {
        assert_eq!(goal_nudge(g, probe), Err(CoreError::NotQuiescent), "{probe:?}");
    }
    assert!(goal_nudge(g, quiet()).is_ok());
    Ok(())
}

// Claim: quiescence is exactly idle && no background work && not frozen && elapsed >= grace,
// including the inclusive grace boundary.
#[test]
fn quiescence_truth_table() {
    assert!(is_truly_quiescent(quiet(), DEFAULT_GRACE_MS));
    assert!(!is_truly_quiescent(quiet(), DEFAULT_GRACE_MS + 1));
    for s in [InputState::Busy, InputState::Draft, InputState::Approval, InputState::Unknown, InputState::SecurityStop] {
        assert!(!is_truly_quiescent(QuiescenceProbe { input_state: s, ..quiet() }, 1));
    }
    assert!(!is_truly_quiescent(QuiescenceProbe { background_work: 1, ..quiet() }, 1));
    assert!(!is_truly_quiescent(QuiescenceProbe { frozen: true, ..quiet() }, 1));
}

// Claim: a corrupt nudge counter (`nudges_sent >= max_nudges`) refuses instead of overflowing.
#[test]
fn nudge_counter_overflow_refused() -> Result<(), CoreError> {
    let g = GoalChainState { nudges_sent: u32::MAX, max_nudges: u32::MAX, ..chain(1, 1)? };
    assert_eq!(goal_nudge(g, quiet()), Err(CoreError::InvalidGoalSpec));
    Ok(())
}
