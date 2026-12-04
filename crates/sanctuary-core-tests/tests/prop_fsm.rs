//! Property tests: FSM invariants over random command traces, checked against independent
//! reference models (wide integer arithmetic and explicit counters) rather than the code itself.

use proptest::prelude::*;
use sanctuary_core::*;

fn fence_s() -> impl Strategy<Value = Fence> {
    prop_oneof![Just(Fence::Open), Just(Fence::Held), Just(Fence::Unknown)]
}

fn input_s() -> impl Strategy<Value = InputState> {
    prop_oneof![
        Just(InputState::Idle),
        Just(InputState::Busy),
        Just(InputState::Draft),
        Just(InputState::Approval),
        Just(InputState::Unknown),
        Just(InputState::SecurityStop),
    ]
}

fn access_s() -> impl Strategy<Value = AccessMode> {
    prop_oneof![Just(AccessMode::Locked), Just(AccessMode::Local), Just(AccessMode::Remote)]
}

fn guard_s() -> impl Strategy<Value = SessionGuardState> {
    (fence_s(), fence_s(), input_s(), access_s(), any::<bool>(), any::<bool>(), any::<bool>()).prop_map(
        |(fence, pre_freeze_fence, input_state, access_mode, frozen, stop_requested, security_stopped)| {
            SessionGuardState {
                fence,
                pre_freeze_fence,
                input_state,
                access_mode,
                frozen,
                stop_requested,
                security_stopped,
            }
        },
    )
}

fn command_s() -> impl Strategy<Value = GuardCommand> {
    prop_oneof![
        Just(GuardCommand::HoldFence),
        Just(GuardCommand::ReleaseFence),
        Just(GuardCommand::MarkFenceUnknown),
        Just(GuardCommand::TriggerSecurityStop),
        Just(GuardCommand::RequestStop),
        input_s().prop_map(GuardCommand::SetInputState),
        (any::<bool>(), 0u32..3).prop_map(|(h, n)| GuardCommand::ReconcileInputState(h, n)),
        (any::<bool>(), 0u32..3).prop_map(|(h, n)| GuardCommand::ReconcileFence(h, n)),
        (access_s(), access_s()).prop_map(|(r, g)| GuardCommand::SetAccessMode(r, g)),
        Just(GuardCommand::Freeze),
        Just(GuardCommand::Unfreeze),
    ]
}

fn rank(m: AccessMode) -> u8 {
    match m {
        AccessMode::Locked => 1,
        AccessMode::Local => 2,
        AccessMode::Remote => 3,
    }
}

#[derive(Clone, Copy, Debug)]
enum MailOp {
    Enqueue,
    MarkApplied,
    Compact,
    ToggleNotification,
}

fn mail_op_s() -> impl Strategy<Value = MailOp> {
    prop_oneof![
        4 => Just(MailOp::Enqueue),
        3 => Just(MailOp::MarkApplied),
        1 => Just(MailOp::Compact),
        1 => Just(MailOp::ToggleNotification),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, ..ProptestConfig::default() })]

    // Claim: admission succeeds iff open && !frozen && !stopped && !security_stopped && idle, for
    // every guard state (reference predicate written independently of the precedence chain).
    #[test]
    fn admit_iff_all_conditions(s in guard_s()) {
        let model = matches!(s.fence, Fence::Open) && !s.frozen && !s.stop_requested
            && !s.security_stopped && matches!(s.input_state, InputState::Idle);
        prop_assert_eq!(admit_delivery(s).is_ok(), model);
    }

    // Claim: across random command traces the security latch, the `SecurityStop` input latch and
    // the `Locked` access latch never clear, stop requests are never withdrawn, and admitted
    // access changes never exceed the requested ceiling.
    #[test]
    fn guard_latches_irreversible(start in guard_s(), cmds in proptest::collection::vec(command_s(), 1..40)) {
        let mut s = start;
        for cmd in cmds {
            let before = s;
            // Refusals return no state, so the trace keeps `before` unchanged.
            if let Ok(next) = apply_guard_command(s, cmd) {
                if before.security_stopped { prop_assert!(next.security_stopped); }
                if matches!(before.input_state, InputState::SecurityStop) {
                    prop_assert_eq!(next.input_state, InputState::SecurityStop);
                }
                if matches!(before.access_mode, AccessMode::Locked) {
                    prop_assert_eq!(next.access_mode, AccessMode::Locked);
                }
                if let GuardCommand::SetAccessMode(r, g) = cmd {
                    prop_assert!(rank(r) <= rank(g));
                }
                if before.stop_requested { prop_assert!(next.stop_requested); }
                s = next;
            }
        }
    }

    // Claim (regression for the `Unknown -> Held -> Open` bypass): from every guard state,
    // `mark_fence_unknown -> hold_fence` refuses with `ReconciliationRequired`, and so does the
    // follow-up `release_fence`.
    #[test]
    fn hold_after_mark_unknown_refuses(s in guard_s()) {
        let unknown = mark_fence_unknown(s);
        prop_assert_eq!(hold_fence(unknown), Err(CoreError::ReconciliationRequired));
        prop_assert_eq!(
            apply_guard_command(unknown, GuardCommand::HoldFence),
            Err(CoreError::ReconciliationRequired)
        );
        prop_assert!(release_fence(unknown).is_err());
    }

    // Claim: starting from any state that satisfies the reachable frozen-fence invariant
    // (`frozen -> fence == pre_freeze_fence`), across random command traces an `Unknown` fence
    // leaves `Unknown` only through `ReconcileFence` with a healthy runner and zero unknown
    // in-flight records, and the invariant is preserved. Limit: inconsistent directly-built
    // states are covered by the unit test `hold_fence_refuses_unknown_fence`, not here.
    #[test]
    fn unknown_fence_leaves_only_via_reconcile(
        start in guard_s(),
        cmds in proptest::collection::vec(command_s(), 1..40),
    ) {
        let mut s = if start.frozen {
            SessionGuardState { pre_freeze_fence: start.fence, ..start }
        } else {
            start
        };
        for cmd in cmds {
            let before = s;
            if let Ok(next) = apply_guard_command(s, cmd) {
                if matches!(before.fence, Fence::Unknown) && !matches!(next.fence, Fence::Unknown) {
                    prop_assert!(matches!(cmd, GuardCommand::ReconcileFence(true, 0)), "{:?}", cmd);
                    prop_assert!(!before.frozen && !before.security_stopped && !before.stop_requested);
                }
                if next.frozen {
                    prop_assert_eq!(next.fence, next.pre_freeze_fence);
                }
                s = next;
            }
        }
    }

    // Claim: freeze followed by unfreeze restores the fence and every latch, from any unfrozen state.
    #[test]
    fn freeze_round_trip(s in guard_s()) {
        let s = SessionGuardState { frozen: false, ..s };
        let back = freeze_session(s).and_then(unfreeze_session);
        prop_assert_eq!(
            back.map(|b| (b.fence, b.frozen, b.security_stopped, b.stop_requested, b.input_state, b.access_mode)),
            Ok((s.fence, false, s.security_stopped, s.stop_requested, s.input_state, s.access_mode))
        );
    }

    // Claim: against an explicit counter model, the mailbox sequence grows by exactly one per
    // admitted enqueue, the window never exceeds `max_records`, and non-applied records are never
    // evicted (they only leave via `mark_applied`); refusals leave the state untouched.
    #[test]
    fn mailbox_model(max in 1u32..6, ops in proptest::collection::vec(mail_op_s(), 1..120)) {
        let mut s = MailboxState { sequence: 0, record_count: 0, applied_count: 0, max_records: max, notification_active: false };
        let mut pending: u32 = 0;
        let mut next_seq: u64 = 0;
        for op in ops {
            let before = s;
            match op {
                MailOp::Enqueue => match enqueue_record(s) {
                    Ok(o) => {
                        next_seq += 1;
                        pending += 1;
                        prop_assert_eq!(o.assigned_sequence, next_seq);
                        prop_assert!(o.evicted_applied <= 1);
                        s = o.state;
                    }
                    Err(e) => {
                        prop_assert_eq!(e, CoreError::QueueCapacityExceeded);
                        prop_assert!(before.record_count == max && (before.applied_count == 0 || before.notification_active));
                    }
                },
                MailOp::MarkApplied => if let Ok(n) = mark_applied(s) {
                    pending -= 1;
                    s = n;
                } else {
                    prop_assert_eq!(before.applied_count, before.record_count);
                },
                MailOp::Compact => if let Ok(n) = compact_one_applied(s) { s = n },
                MailOp::ToggleNotification => s.notification_active = !s.notification_active,
            }
            prop_assert_eq!(s.sequence, next_seq);
            prop_assert!(s.applied_count <= s.record_count && s.record_count <= max);
            prop_assert_eq!(s.record_count - s.applied_count, pending);
        }
    }

    // Claim: `compute_next_fire_ms` equals the wide-integer model `now + secs * 1000` whenever it
    // fits in `u64`, and fails closed with `TimestampOverflow` exactly when it does not.
    #[test]
    fn next_fire_matches_u128_model(now in any::<u64>(), secs in prop_oneof![0u64..100_000, any::<u64>(), (MAX_REMINDER_SECS - 5)..=(MAX_REMINDER_SECS + 5)]) {
        let model = u128::from(now) + u128::from(secs) * 1000;
        match compute_next_fire_ms(now, secs) {
            Ok(v) => prop_assert_eq!(u128::from(v), model),
            Err(e) => {
                prop_assert_eq!(e, CoreError::TimestampOverflow);
                prop_assert!(model > u128::from(u64::MAX));
            }
        }
    }

    // Claim: goal chains terminate: any trace of quiescent nudges and advances reaches a terminal
    // state within `step_count * max_nudges + step_count` admitted steps, nudges never exceed
    // `max_nudges`, and the index stays within `step_count`.
    #[test]
    fn goal_chain_terminates(steps in 1u32..5, max in 1u32..5, advance in proptest::collection::vec(any::<bool>(), 1..200)) {
        let probe = QuiescenceProbe { input_state: InputState::Idle, background_work: 0, frozen: false, elapsed_idle_ms: 1 };
        let Ok(mut g) = goal_set(steps, max, 1) else { return Err(TestCaseError::fail("goal_set refused")); };
        let mut admitted = 0u32;
        for adv in advance {
            let r = if adv { goal_advance(g, true) } else { goal_nudge(g, probe) };
            match r {
                Ok(o) => {
                    admitted += 1;
                    prop_assert!(o.state.nudges_sent <= o.state.max_nudges);
                    prop_assert!(o.state.current_index < o.state.step_count);
                    g = o.state;
                }
                Err(e) => {
                    prop_assert_eq!(e, CoreError::GoalNotActive);
                    prop_assert!(matches!(g.state, GoalState::Satisfied | GoalState::Exhausted));
                }
            }
            prop_assert!(admitted <= steps * max + steps);
        }
    }

    // Claim: wake-hook settlement never retires on `Failed` and never mutates the hook then; on
    // `Delivered` it retires exactly `once` hooks and deduplicates the delivered key.
    #[test]
    fn wake_hook_settlement(mask in 1u32..=WAKE_ALL_MASK, once in any::<bool>(), fired in any::<u32>(),
                            last in any::<u64>(), has in any::<bool>(), key in any::<u64>()) {
        let h = WakeHookState { event_mask: mask, once, fired_count: fired, last_trigger_key: last, has_fired: has };
        let f = settle_wake_hook(h, key, DeliveryOutcome::Failed);
        prop_assert_eq!(f, WakeSettleOutcome { state: h, remove: false });
        let d = settle_wake_hook(h, key, DeliveryOutcome::Delivered);
        prop_assert_eq!(d.remove, once);
        prop_assert_eq!(d.state.fired_count, fired.saturating_add(1));
        prop_assert_eq!(evaluate_wake_hook(d.state, mask, key, false, true), WakeDecision::Skip);
    }

    // Claim: reminder settlement on `Failed` always retains the reminder unchanged, and repeatable
    // event reminders are always retained on `Delivered`.
    #[test]
    fn reminder_retention(once in any::<bool>(), every in 0u64..10_000, bit in 0u32..=WAKE_ALL_MASK,
                          next in any::<u64>(), fired in any::<u32>(), now in 0u64..1_000_000_000) {
        let r = ReminderState { enabled: true, once, every_secs: every, after_secs: 0, trigger_event_bit: bit, next_fire_ms: next, fired_count: fired };
        prop_assert_eq!(settle_reminder(r, now, DeliveryOutcome::Failed), Ok(ReminderSettleOutcome { state: r, remove: false }));
        if !once && every == 0 && bit != 0 {
            prop_assert_eq!(settle_reminder(r, now, DeliveryOutcome::Delivered).map(|o| o.remove), Ok(false));
        }
        if once {
            prop_assert_eq!(settle_reminder(r, now, DeliveryOutcome::Delivered).map(|o| o.remove), Ok(true));
        }
    }
}
