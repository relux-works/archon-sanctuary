//! Unit tests for the session guard FSM (`HS-VCORE-004`, `-005`, `-006`, `-011`).

use sanctuary_core::*;

fn open_idle() -> SessionGuardState {
    SessionGuardState {
        fence: Fence::Open,
        pre_freeze_fence: Fence::Open,
        input_state: InputState::Idle,
        access_mode: AccessMode::Local,
        frozen: false,
        stop_requested: false,
        security_stopped: false,
    }
}

// Claim: an open, idle, unfrozen, unstopped session admits delivery (positive control).
#[test]
fn admit_open_idle() {
    assert_eq!(admit_delivery(open_idle()), Ok(()));
}

// Claim: each single blocking condition yields its own refusal code.
#[test]
fn admit_single_blockers() {
    let s = open_idle();
    let cases = [
        (SessionGuardState { security_stopped: true, ..s }, CoreError::SecurityStopped),
        (SessionGuardState { input_state: InputState::SecurityStop, ..s }, CoreError::SecurityStopped),
        (SessionGuardState { stop_requested: true, ..s }, CoreError::SessionStopped),
        (SessionGuardState { frozen: true, ..s }, CoreError::SessionFrozen),
        (SessionGuardState { fence: Fence::Unknown, ..s }, CoreError::ReconciliationRequired),
        (SessionGuardState { fence: Fence::Held, ..s }, CoreError::FenceHeld),
        (SessionGuardState { input_state: InputState::Busy, ..s }, CoreError::InputIneligible),
        (SessionGuardState { input_state: InputState::Draft, ..s }, CoreError::InputIneligible),
        (SessionGuardState { input_state: InputState::Approval, ..s }, CoreError::InputIneligible),
        (SessionGuardState { input_state: InputState::Unknown, ..s }, CoreError::InputIneligible),
    ];
    for (state, want) in cases {
        assert_eq!(admit_delivery(state), Err(want), "{state:?}");
    }
}

// Claim: with every blocker set at once the highest-precedence code wins, and peeling blockers
// off one at a time walks the documented precedence order.
#[test]
fn admit_precedence_order() {
    let mut s = SessionGuardState {
        fence: Fence::Unknown,
        pre_freeze_fence: Fence::Unknown,
        input_state: InputState::Busy,
        access_mode: AccessMode::Local,
        frozen: true,
        stop_requested: true,
        security_stopped: true,
    };
    assert_eq!(admit_delivery(s), Err(CoreError::SecurityStopped));
    s.security_stopped = false;
    assert_eq!(admit_delivery(s), Err(CoreError::SessionStopped));
    s.stop_requested = false;
    assert_eq!(admit_delivery(s), Err(CoreError::SessionFrozen));
    s.frozen = false;
    assert_eq!(admit_delivery(s), Err(CoreError::ReconciliationRequired));
    s.fence = Fence::Held;
    assert_eq!(admit_delivery(s), Err(CoreError::FenceHeld));
    s.fence = Fence::Open;
    assert_eq!(admit_delivery(s), Err(CoreError::InputIneligible));
    s.input_state = InputState::Idle;
    assert_eq!(admit_delivery(s), Ok(()));
}

// Claim: once security-stopped, no command clears `security_stopped` or `SecurityStop`, and
// reconciliation / input changes / fence release fail closed with `SecurityStopped`.
#[test]
fn security_stop_is_irreversible() {
    let s = trigger_security_stop(open_idle());
    assert!(s.security_stopped);
    assert_eq!(s.input_state, InputState::SecurityStop);
    assert_eq!(reconcile_input_state(s, true, 0), Err(CoreError::SecurityStopped));
    assert_eq!(reconcile_fence(s, true, 0), Err(CoreError::SecurityStopped));
    assert_eq!(set_input_state(s, InputState::Idle), Err(CoreError::SecurityStopped));
    assert_eq!(hold_fence(s).and_then(release_fence), Err(CoreError::SecurityStopped));
    let thawed = freeze_session(s).and_then(unfreeze_session);
    assert_eq!(thawed.map(|t| (t.security_stopped, t.input_state)), Ok((true, InputState::SecurityStop)));
}

// Claim: observing `SecurityStop` through `set_input_state` latches both security fields.
#[test]
fn set_input_security_stop_latches_both() {
    let s = set_input_state(open_idle(), InputState::SecurityStop);
    assert_eq!(s.map(|s| (s.security_stopped, s.input_state)), Ok((true, InputState::SecurityStop)));
}

// Claim: `Locked` access is immutable (any other request refuses), `Locked -> Locked` is an
// idempotent no-op, and no mode may exceed the global ceiling.
#[test]
fn access_mode_latch_and_ceiling() {
    let locked = SessionGuardState { access_mode: AccessMode::Locked, ..open_idle() };
    assert_eq!(set_access_mode(locked, AccessMode::Local, AccessMode::Remote), Err(CoreError::LockedAccessImmutable));
    assert_eq!(set_access_mode(locked, AccessMode::Remote, AccessMode::Remote), Err(CoreError::LockedAccessImmutable));
    assert_eq!(set_access_mode(locked, AccessMode::Locked, AccessMode::Remote), Ok(locked));
    let local = open_idle();
    assert_eq!(set_access_mode(local, AccessMode::Remote, AccessMode::Local), Err(CoreError::AccessExceedsGlobalCeiling));
    assert_eq!(
        set_access_mode(local, AccessMode::Remote, AccessMode::Remote).map(|s| s.access_mode),
        Ok(AccessMode::Remote)
    );
    assert_eq!(
        set_access_mode(local, AccessMode::Locked, AccessMode::Locked).map(|s| s.access_mode),
        Ok(AccessMode::Locked)
    );
}

// Claim: `Unknown -> Idle` happens only via reconciliation with a healthy runner and zero
// unknown in-flight records; `set_input_state` refuses that edge; stop requests block recovery.
#[test]
fn unknown_input_recovers_only_via_healthy_reconcile() {
    let s = SessionGuardState { input_state: InputState::Unknown, ..open_idle() };
    assert_eq!(set_input_state(s, InputState::Idle), Err(CoreError::ReconciliationRequired));
    assert_eq!(reconcile_input_state(s, false, 0), Err(CoreError::RunnerUnhealthy));
    assert_eq!(reconcile_input_state(s, true, 1), Err(CoreError::RunnerUnhealthy));
    let stopped = SessionGuardState { stop_requested: true, ..s };
    assert_eq!(reconcile_input_state(stopped, true, 0), Err(CoreError::SessionStopped));
    assert_eq!(reconcile_input_state(s, true, 0).map(|s| s.input_state), Ok(InputState::Idle));
    assert_eq!(set_input_state(s, InputState::Busy).map(|s| s.input_state), Ok(InputState::Busy));
}

// Claim: an `Unknown` fence opens only via `reconcile_fence` (not `release_fence`) and not while
// frozen; held fences are released by `release_fence`.
#[test]
fn unknown_fence_recovers_only_via_reconcile() {
    let s = mark_fence_unknown(open_idle());
    assert_eq!(release_fence(s), Err(CoreError::ReconciliationRequired));
    assert_eq!(reconcile_fence(s, false, 0), Err(CoreError::RunnerUnhealthy));
    let frozen = SessionGuardState { frozen: true, ..s };
    assert_eq!(reconcile_fence(frozen, true, 0), Err(CoreError::SessionFrozen));
    assert_eq!(reconcile_fence(s, true, 0).map(|s| s.fence), Ok(Fence::Open));
    assert_eq!(hold_fence(open_idle()).and_then(release_fence).map(|s| s.fence), Ok(Fence::Open));
}

// Claim: freeze saves the fence and unfreeze restores it; double freeze / unfreeze refuse;
// a fence change while frozen is the one restored.
#[test]
fn freeze_unfreeze_round_trip() {
    let held = SessionGuardState { fence: Fence::Held, ..open_idle() };
    assert_eq!(hold_fence(open_idle()), Ok(held));
    let frozen = freeze_session(held);
    assert_eq!(frozen.map(|f| (f.frozen, f.pre_freeze_fence)), Ok((true, Fence::Held)));
    assert_eq!(frozen.and_then(freeze_session), Err(CoreError::AlreadyFrozen));
    assert_eq!(unfreeze_session(held), Err(CoreError::NotFrozen));
    assert_eq!(frozen.and_then(unfreeze_session).map(|s| (s.fence, s.frozen)), Ok((Fence::Held, false)));
    assert_eq!(frozen.and_then(release_fence), Err(CoreError::SessionFrozen));
    let marked = frozen.map(mark_fence_unknown).and_then(unfreeze_session);
    assert_eq!(marked.map(|s| s.fence), Ok(Fence::Unknown));
}

// Claim: `apply_guard_command` dispatches to the named transition (spot check of each arm).
#[test]
fn apply_guard_command_dispatch() {
    let s = open_idle();
    assert_eq!(apply_guard_command(s, GuardCommand::HoldFence), hold_fence(s));
    let unknown = mark_fence_unknown(s);
    assert_eq!(apply_guard_command(unknown, GuardCommand::HoldFence), Err(CoreError::ReconciliationRequired));
    assert_eq!(apply_guard_command(s, GuardCommand::MarkFenceUnknown), Ok(mark_fence_unknown(s)));
    assert_eq!(apply_guard_command(s, GuardCommand::ReleaseFence), release_fence(s));
    assert_eq!(apply_guard_command(s, GuardCommand::TriggerSecurityStop), Ok(trigger_security_stop(s)));
    assert_eq!(apply_guard_command(s, GuardCommand::RequestStop), Ok(request_stop(s)));
    assert_eq!(
        apply_guard_command(s, GuardCommand::SetInputState(InputState::Busy)),
        set_input_state(s, InputState::Busy)
    );
    assert_eq!(apply_guard_command(s, GuardCommand::ReconcileInputState(true, 0)), reconcile_input_state(s, true, 0));
    assert_eq!(apply_guard_command(s, GuardCommand::ReconcileFence(false, 0)), reconcile_fence(s, false, 0));
    assert_eq!(
        apply_guard_command(s, GuardCommand::SetAccessMode(AccessMode::Remote, AccessMode::Local)),
        Err(CoreError::AccessExceedsGlobalCeiling)
    );
    assert_eq!(apply_guard_command(s, GuardCommand::Freeze), freeze_session(s));
    assert_eq!(apply_guard_command(s, GuardCommand::Unfreeze), Err(CoreError::NotFrozen));
}

// Claim (regression for the `Unknown -> Held -> Open` reconciliation bypass): `hold_fence` refuses
// an `Unknown` fence with `ReconciliationRequired`, also while frozen and also when only the saved
// pre-freeze fence is `Unknown`, so `mark_fence_unknown -> hold_fence -> release_fence` never
// opens the fence and the state stays `Unknown` until `reconcile_fence` succeeds.
#[test]
fn hold_fence_refuses_unknown_fence() {
    let unknown = mark_fence_unknown(open_idle());
    assert_eq!(hold_fence(unknown), Err(CoreError::ReconciliationRequired));
    assert_eq!(hold_fence(unknown).and_then(release_fence), Err(CoreError::ReconciliationRequired));
    assert_eq!(release_fence(unknown), Err(CoreError::ReconciliationRequired));
    assert_eq!(admit_delivery(unknown), Err(CoreError::ReconciliationRequired));

    // Frozen with an `Unknown` fence (reachable: freeze then mark unknown, or mark then freeze).
    let frozen_unknown = freeze_session(open_idle()).map(mark_fence_unknown);
    assert_eq!(frozen_unknown.and_then(hold_fence), Err(CoreError::ReconciliationRequired));
    let unknown_then_frozen = freeze_session(unknown);
    assert_eq!(unknown_then_frozen.and_then(hold_fence), Err(CoreError::ReconciliationRequired));
    assert_eq!(
        unknown_then_frozen.and_then(unfreeze_session).and_then(hold_fence),
        Err(CoreError::ReconciliationRequired)
    );

    // Frozen with a `Held` fence but an `Unknown` saved fence (only constructible directly).
    let saved_unknown = SessionGuardState {
        fence: Fence::Held,
        pre_freeze_fence: Fence::Unknown,
        frozen: true,
        ..open_idle()
    };
    assert_eq!(hold_fence(saved_unknown), Err(CoreError::ReconciliationRequired));
    // The saved fence is irrelevant once unfrozen (freeze overwrites it).
    let stale_saved = SessionGuardState { frozen: false, ..saved_unknown };
    assert_eq!(hold_fence(stale_saved).map(|s| s.fence), Ok(Fence::Held));

    // Positive controls: known fences hold, frozen holds update the saved fence, and a healthy
    // reconciliation is the one route back to a holdable fence.
    assert_eq!(hold_fence(open_idle()).map(|s| s.fence), Ok(Fence::Held));
    let held = SessionGuardState { fence: Fence::Held, ..open_idle() };
    assert_eq!(hold_fence(held), Ok(held));
    let frozen_open = freeze_session(open_idle());
    assert_eq!(
        frozen_open.and_then(hold_fence).map(|s| (s.fence, s.pre_freeze_fence, s.frozen)),
        Ok((Fence::Held, Fence::Held, true))
    );
    let reconciled = reconcile_fence(unknown, true, 0);
    assert_eq!(reconciled.and_then(hold_fence).map(|s| s.fence), Ok(Fence::Held));
}
