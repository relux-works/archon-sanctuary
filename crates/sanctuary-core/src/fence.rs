//! Session guard FSM: fence, delivery admission, input-state lifecycle, security/locked
//! latches, and freeze round-trip (`HS-VCORE-004`, `-005`, `-006`, `-011`).
//!
//! The unchecked raw setters are private, so every public state change goes through a guard.
//! Claim: the raw setters are unreachable from outside the crate (`E0603`: private item).
//!
//! ```compile_fail,E0603
//! let _ = sanctuary_core::fence::with_fence;
//! ```
//!
//! ```compile_fail,E0603
//! let _ = sanctuary_core::fence::with_input_state;
//! ```
//!
//! Positive control: a guarded transition at the same module path resolves.
//!
//! ```
//! let _ = sanctuary_core::fence::hold_fence;
//! ```

use crate::types::{AccessMode, CoreError, Fence, InputState, access_rank};

/// Safety-relevant guard state of one session.
#[cfg_attr(feature = "debug", derive(Debug, PartialEq, Eq))]
#[derive(Clone, Copy)]
pub struct SessionGuardState {
    pub fence: Fence,
    /// Fence saved by `freeze_session`, restored by `unfreeze_session`.
    pub pre_freeze_fence: Fence,
    pub input_state: InputState,
    pub access_mode: AccessMode,
    pub frozen: bool,
    pub stop_requested: bool,
    pub security_stopped: bool,
}

/// One guard transition, dispatched by `apply_guard_command`.
#[cfg_attr(feature = "debug", derive(Debug, PartialEq, Eq))]
#[derive(Clone, Copy)]
pub enum GuardCommand {
    HoldFence,
    ReleaseFence,
    MarkFenceUnknown,
    TriggerSecurityStop,
    RequestStop,
    SetInputState(InputState),
    ReconcileInputState(bool, u32),
    ReconcileFence(bool, u32),
    SetAccessMode(AccessMode, AccessMode),
    Freeze,
    Unfreeze,
}

/// `true` when either latch field records a security stop.
pub fn is_security_latched(state: SessionGuardState) -> bool {
    state.security_stopped || matches!(state.input_state, InputState::SecurityStop)
}

/// Refuses with `SecurityStopped` once the security latch is set.
pub fn check_not_security_stopped(state: SessionGuardState) -> Result<(), CoreError> {
    if is_security_latched(state) {
        Err(CoreError::SecurityStopped)
    } else {
        Ok(())
    }
}

/// Refuses with `SessionStopped` once a stop was requested.
pub fn check_not_stop_requested(state: SessionGuardState) -> Result<(), CoreError> {
    if state.stop_requested {
        Err(CoreError::SessionStopped)
    } else {
        Ok(())
    }
}

/// Refuses with `SessionFrozen` while the session is frozen.
pub fn check_not_frozen(state: SessionGuardState) -> Result<(), CoreError> {
    if state.frozen {
        Err(CoreError::SessionFrozen)
    } else {
        Ok(())
    }
}

/// Refuses with `ReconciliationRequired` (`Unknown`) or `FenceHeld` (`Held`) unless the fence is open.
pub fn check_fence_open(current: Fence) -> Result<(), CoreError> {
    match current {
        Fence::Open => Ok(()),
        Fence::Unknown => Err(CoreError::ReconciliationRequired),
        Fence::Held => Err(CoreError::FenceHeld),
    }
}

/// Refuses with `InputIneligible` unless the input is `Idle`.
pub fn check_input_idle(input_state: InputState) -> Result<(), CoreError> {
    match input_state {
        InputState::Idle => Ok(()),
        _ => Err(CoreError::InputIneligible),
    }
}

/// Admits notice delivery iff the fence is open, the session is not frozen, stopped or
/// security-stopped, and the input is idle.
///
/// Precedence: `security_stopped` > `session_stopped` > `session_frozen` >
/// `reconciliation_required` > `fence_held` > `input_ineligible`.
pub fn admit_delivery(state: SessionGuardState) -> Result<(), CoreError> {
    check_not_security_stopped(state)?;
    check_not_stop_requested(state)?;
    check_not_frozen(state)?;
    check_fence_open(state.fence)?;
    check_input_idle(state.input_state)
}

/// Replaces the fence; while frozen the saved fence is replaced too so `unfreeze_session`
/// restores the newer value. Unchecked raw setter: private so no public path can bypass the
/// fence guards.
fn with_fence(state: SessionGuardState, next_fence: Fence) -> SessionGuardState {
    let pre_freeze_fence = if state.frozen {
        next_fence
    } else {
        state.pre_freeze_fence
    };
    SessionGuardState {
        fence: next_fence,
        pre_freeze_fence,
        input_state: state.input_state,
        access_mode: state.access_mode,
        frozen: state.frozen,
        stop_requested: state.stop_requested,
        security_stopped: state.security_stopped,
    }
}

/// Refuses with `ReconciliationRequired` for an `Unknown` fence.
pub fn check_fence_known(current: Fence) -> Result<(), CoreError> {
    match current {
        Fence::Unknown => Err(CoreError::ReconciliationRequired),
        Fence::Open | Fence::Held => Ok(()),
    }
}

/// Refuses with `ReconciliationRequired` when a frozen session saved an `Unknown` fence.
pub fn check_saved_fence_known(state: SessionGuardState) -> Result<(), CoreError> {
    if state.frozen {
        check_fence_known(state.pre_freeze_fence)
    } else {
        Ok(())
    }
}

/// Holds the fence.
///
/// Refuses `ReconciliationRequired` while the fence (or, when frozen, the saved fence) is
/// `Unknown`: only `reconcile_fence` may leave `Unknown`, so `Unknown -> Held -> Open` cannot
/// bypass reconciliation.
pub fn hold_fence(state: SessionGuardState) -> Result<SessionGuardState, CoreError> {
    check_fence_known(state.fence)?;
    check_saved_fence_known(state)?;
    Ok(with_fence(state, Fence::Held))
}

/// Marks the fence `Unknown` (lost runner acknowledgement). Always admitted.
pub fn mark_fence_unknown(state: SessionGuardState) -> SessionGuardState {
    with_fence(state, Fence::Unknown)
}

/// Releases a held fence.
///
/// Refuses `SecurityStopped`, `SessionFrozen`, or `ReconciliationRequired` for an `Unknown`
/// fence (which only `reconcile_fence` may open).
pub fn release_fence(state: SessionGuardState) -> Result<SessionGuardState, CoreError> {
    check_not_security_stopped(state)?;
    check_not_frozen(state)?;
    match state.fence {
        Fence::Unknown => Err(CoreError::ReconciliationRequired),
        Fence::Open | Fence::Held => Ok(with_fence(state, Fence::Open)),
    }
}

/// Latches the security stop: sets `security_stopped` and `input_state = SecurityStop`.
pub fn trigger_security_stop(state: SessionGuardState) -> SessionGuardState {
    SessionGuardState {
        fence: state.fence,
        pre_freeze_fence: state.pre_freeze_fence,
        input_state: InputState::SecurityStop,
        access_mode: state.access_mode,
        frozen: state.frozen,
        stop_requested: state.stop_requested,
        security_stopped: true,
    }
}

/// Latches the stop request.
pub fn request_stop(state: SessionGuardState) -> SessionGuardState {
    SessionGuardState {
        fence: state.fence,
        pre_freeze_fence: state.pre_freeze_fence,
        input_state: state.input_state,
        access_mode: state.access_mode,
        frozen: state.frozen,
        stop_requested: true,
        security_stopped: state.security_stopped,
    }
}

/// Refuses with `ReconciliationRequired` for `Unknown -> Idle`; that edge belongs to
/// `reconcile_input_state`.
pub fn check_not_unknown_to_idle(current: InputState, next: InputState) -> Result<(), CoreError> {
    match (current, next) {
        (InputState::Unknown, InputState::Idle) => Err(CoreError::ReconciliationRequired),
        _ => Ok(()),
    }
}

/// Records an observed input state. `SecurityStop` latches both fields.
///
/// Refuses `SecurityStopped` once latched and `ReconciliationRequired` for `Unknown -> Idle`.
pub fn set_input_state(
    state: SessionGuardState,
    next: InputState,
) -> Result<SessionGuardState, CoreError> {
    check_not_security_stopped(state)?;
    check_not_unknown_to_idle(state.input_state, next)?;
    Ok(with_input_state(state, next))
}

/// Replaces the input state; `SecurityStop` goes through `trigger_security_stop`. Unchecked raw
/// setter: private so no public path can clear the security latch or skip reconciliation.
fn with_input_state(state: SessionGuardState, next: InputState) -> SessionGuardState {
    match next {
        InputState::SecurityStop => trigger_security_stop(state),
        _ => SessionGuardState {
            fence: state.fence,
            pre_freeze_fence: state.pre_freeze_fence,
            input_state: next,
            access_mode: state.access_mode,
            frozen: state.frozen,
            stop_requested: state.stop_requested,
            security_stopped: state.security_stopped,
        },
    }
}

/// Refuses with `RunnerUnhealthy` unless the shell reports a verified healthy runner with
/// zero in-flight records of unknown outcome.
pub fn check_runner_healthy(runner_healthy: bool, in_flight_unknown: u32) -> Result<(), CoreError> {
    if !runner_healthy {
        Err(CoreError::RunnerUnhealthy)
    } else if in_flight_unknown != 0 {
        Err(CoreError::RunnerUnhealthy)
    } else {
        Ok(())
    }
}

/// Shared reconciliation precondition: not security-stopped, not stopped, healthy runner.
pub fn check_reconcile_allowed(
    state: SessionGuardState,
    runner_healthy: bool,
    in_flight_unknown: u32,
) -> Result<(), CoreError> {
    check_not_security_stopped(state)?;
    check_not_stop_requested(state)?;
    check_runner_healthy(runner_healthy, in_flight_unknown)
}

/// Recovers `InputState::Unknown -> Idle` under a verified healthy-runner signal; other input
/// states are returned unchanged.
pub fn reconcile_input_state(
    state: SessionGuardState,
    runner_healthy: bool,
    in_flight_unknown: u32,
) -> Result<SessionGuardState, CoreError> {
    check_reconcile_allowed(state, runner_healthy, in_flight_unknown)?;
    let input_state = match state.input_state {
        InputState::Unknown => InputState::Idle,
        other => other,
    };
    Ok(SessionGuardState {
        fence: state.fence,
        pre_freeze_fence: state.pre_freeze_fence,
        input_state,
        access_mode: state.access_mode,
        frozen: state.frozen,
        stop_requested: state.stop_requested,
        security_stopped: state.security_stopped,
    })
}

/// Recovers `Fence::Unknown -> Open` under a verified healthy-runner signal; refuses while
/// frozen; other fences are returned unchanged.
pub fn reconcile_fence(
    state: SessionGuardState,
    runner_healthy: bool,
    in_flight_unknown: u32,
) -> Result<SessionGuardState, CoreError> {
    check_reconcile_allowed(state, runner_healthy, in_flight_unknown)?;
    check_not_frozen(state)?;
    match state.fence {
        Fence::Unknown => Ok(with_fence(state, Fence::Open)),
        Fence::Open | Fence::Held => Ok(state),
    }
}

/// Refuses with `LockedAccessImmutable` when a `Locked` session would leave `Locked`.
pub fn check_locked_immutable(current: AccessMode, requested: AccessMode) -> Result<(), CoreError> {
    match (current, requested) {
        (AccessMode::Locked, AccessMode::Locked) => Ok(()),
        (AccessMode::Locked, _) => Err(CoreError::LockedAccessImmutable),
        _ => Ok(()),
    }
}

/// Refuses with `AccessExceedsGlobalCeiling` when `requested` ranks above `global_max`.
pub fn check_access_ceiling(requested: AccessMode, global_max: AccessMode) -> Result<(), CoreError> {
    if access_rank(requested) > access_rank(global_max) {
        Err(CoreError::AccessExceedsGlobalCeiling)
    } else {
        Ok(())
    }
}

/// Changes the access mode. `Locked` is immutable; no mode may exceed `global_max`.
pub fn set_access_mode(
    state: SessionGuardState,
    requested: AccessMode,
    global_max: AccessMode,
) -> Result<SessionGuardState, CoreError> {
    check_locked_immutable(state.access_mode, requested)?;
    check_access_ceiling(requested, global_max)?;
    Ok(SessionGuardState {
        fence: state.fence,
        pre_freeze_fence: state.pre_freeze_fence,
        input_state: state.input_state,
        access_mode: requested,
        frozen: state.frozen,
        stop_requested: state.stop_requested,
        security_stopped: state.security_stopped,
    })
}

/// Freezes the session, saving the fence. Refuses `AlreadyFrozen`.
pub fn freeze_session(state: SessionGuardState) -> Result<SessionGuardState, CoreError> {
    if state.frozen {
        return Err(CoreError::AlreadyFrozen);
    }
    Ok(SessionGuardState {
        fence: state.fence,
        pre_freeze_fence: state.fence,
        input_state: state.input_state,
        access_mode: state.access_mode,
        frozen: true,
        stop_requested: state.stop_requested,
        security_stopped: state.security_stopped,
    })
}

/// Unfreezes the session, restoring the saved fence. Refuses `NotFrozen`.
pub fn unfreeze_session(state: SessionGuardState) -> Result<SessionGuardState, CoreError> {
    if !state.frozen {
        return Err(CoreError::NotFrozen);
    }
    Ok(SessionGuardState {
        fence: state.pre_freeze_fence,
        pre_freeze_fence: state.pre_freeze_fence,
        input_state: state.input_state,
        access_mode: state.access_mode,
        frozen: false,
        stop_requested: state.stop_requested,
        security_stopped: state.security_stopped,
    })
}

/// Applies one guard transition.
///
/// ```
/// use sanctuary_core::*;
/// let s = SessionGuardState {
///     fence: Fence::Held, pre_freeze_fence: Fence::Open, input_state: InputState::Idle,
///     access_mode: AccessMode::Local, frozen: false, stop_requested: false, security_stopped: false,
/// };
/// let s = apply_guard_command(s, GuardCommand::TriggerSecurityStop).ok();
/// let s = s.and_then(|s| apply_guard_command(s, GuardCommand::ReconcileInputState(true, 0)).err());
/// assert_eq!(s, Some(CoreError::SecurityStopped));
/// ```
pub fn apply_guard_command(
    state: SessionGuardState,
    command: GuardCommand,
) -> Result<SessionGuardState, CoreError> {
    match command {
        GuardCommand::HoldFence => hold_fence(state),
        GuardCommand::ReleaseFence => release_fence(state),
        GuardCommand::MarkFenceUnknown => Ok(mark_fence_unknown(state)),
        GuardCommand::TriggerSecurityStop => Ok(trigger_security_stop(state)),
        GuardCommand::RequestStop => Ok(request_stop(state)),
        GuardCommand::SetInputState(next) => set_input_state(state, next),
        GuardCommand::ReconcileInputState(healthy, in_flight) => {
            reconcile_input_state(state, healthy, in_flight)
        }
        GuardCommand::ReconcileFence(healthy, in_flight) => {
            reconcile_fence(state, healthy, in_flight)
        }
        GuardCommand::SetAccessMode(requested, global_max) => {
            set_access_mode(state, requested, global_max)
        }
        GuardCommand::Freeze => freeze_session(state),
        GuardCommand::Unfreeze => unfreeze_session(state),
    }
}
