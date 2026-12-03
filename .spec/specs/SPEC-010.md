<!-- axiloom-spec-sync: key=SPEC-010 type=spec state=accepted rev_no=1 rev_id=rev_wiql2tq2cotqyqfeebehaj56sq -->

> **Key:** `SPEC-010` · **Type:** `spec` · **State:** `accepted` · **Support:** `supported` · **Revision:** `r1` (`rev_wiql2tq2cotqyqfeebehaj56sq`)
> **Grounded On:** [AXIOM-001](./AXIOM-001.md)
> **Supports:** [CONF-006](./CONF-006.md)

# SPEC-010: Verified Sanctuary Protocol Core (Rust Edition 2024 `#![no_std]` + Lean 4.36.0 Formal Proofs)

## 1. Abstract, Scope & Non-Goals

This specification defines the formally verified deterministic protocol core (`crates/sanctuary-core`) and its machine-checked Lean 4.36.0 proof corpus (`lean/SanctuaryCore/`) for Haligward Sanctuary. The core isolates all safety-critical session-host state transitions inside a `#![no_std]`, `#![forbid(unsafe_code)]`, zero-I/O, zero-dependency Rust crate extracted cleanly via `Charon` -> `Aeneas` -> `Lean 4.36.0` with zero `sorry`, zero `admit`, zero `bv_decide`, and kernel axiom hygiene restricted strictly to `{propext, Classical.choice, Quot.sound}`.

The key words `MUST`, `MUST NOT`, `REQUIRED`, `SHALL`, `SHOULD`, and `MAY` are to be interpreted as described in RFC 2119 and RFC 8174.

**Scope:**
- Unbounded monotonic `u64` mailbox sequence progression and zero-loss applied-record compaction (permanently eliminating both the legacy 32-record lifetime ceiling and the 128-write runner ceiling, as well as headless reminder coalescing sequence renumbering).
- Deterministic fence state machine (`open`, `held`, `unknown`) and explicit delivery admission guards.
- `input_state` lifecycle (`idle`, `busy`, `draft`, `approval`, `unknown`, `security-stop`), irreversible `security_stopped` / `locked` access latches, and safe recovery from transient `unknown` stalls without re-opening a security stop.
- Multi-step `GoalChain` transition engine (`inactive`, `active`, `satisfied`, `completed`, `exhausted`), True Quiescence soundness (`idle` + `background_work == 0` + `!frozen` + `elapsed_idle_ms >= grace_ms`), and bounded `max_nudges` termination.
- `WakeHook` firing predicates, trigger-key deduplication, frozen suppression, and exact one-shot (`once == true`, removed strictly on confirmed delivery) vs. repeatable (`once == false`) retention semantics.
- `Reminder` due calculation (periodic `every_secs`, one-shot `after_secs`, event-triggered `trigger_event`), checked timestamp arithmetic, and repeatable event-triggered reminder retention.
- `Freeze` / `Unfreeze` round-trip semantics preserving `pre_freeze_fence`, `stop_requested`, and `security_stopped`.

**Non-Goals & Out-of-Scope Boundaries:**
- OS I/O, Unix domain sockets, TLS 1.3 transport, PTY allocation, filesystem persistence, and subprocess execution belong to the thin shell crates governed by `SPEC-011`.
- Agent harness CLI flag compilation, model catalogs, and native session drivers belong to an out-of-scope `RuntimeProvider` (`SPEC-009`, e.g., `haligward-pantheon`).
- OS user/group seat provisioning and credential proxying belong to out-of-scope seat and proxy subsystems.

## 2. Terminology & Numbered Rule Inventory

- `HS-VCORE-001` (`decided`): **Pure `#![no_std]` Zero-Unsafe Extraction Boundary:** `crates/sanctuary-core` MUST declare `#![no_std]` and `#![forbid(unsafe_code)]`, MUST carry zero runtime dependencies, MUST gate `#[derive(Debug, PartialEq, Eq)]` behind `#[cfg_attr(feature = "debug", derive(...))]` (default `debug` feature enabled for Rust callers; extracted via `charon cargo --preset=aeneas -- --no-default-features`), and MUST express bitmask/limit constants as precomputed integer/hex literals (zero `1 << k` shifts in `pub const`).
- `HS-VCORE-002` (`decided`): **Unbounded Monotonic `u64` Mailbox Sequence:** `next_sequence` MUST advance strictly by `+1` on every admitted enqueue (`1..=u64::MAX`) without wrapping or decrementing. When `current_sequence == u64::MAX`, enqueue MUST fail closed with `CoreError::SequenceExhausted` (`sequence_exhausted`). Sequence numbers MUST NEVER be reset or renumbered during compaction or reminder coalescing.
- `HS-VCORE-003` (`decided`): **Zero-Loss Applied-Record Compaction:** A bounded active window (`max_records`, default `32`) MAY retain at most `max_records` records in `state.json`. When `record_count >= max_records`, compaction MAY evict ONLY records whose `RecordState == Applied` (and ONLY when `notification_active == false`); it MUST NEVER evict `Queued` or `Unknown` records. If no `Applied` record can be compacted while `record_count >= max_records`, admission MUST fail closed with `CoreError::QueueCapacityExceeded` (`queue_capacity_exceeded`).
- `HS-VCORE-004` (`decided`): **Fence & Delivery Admission Safety:** Notice delivery admission (`admit_delivery`) MUST return `Ok` iff `fence == Open`, `frozen == false`, `stop_requested == false`, `security_stopped == false`, and `input_state == Idle`. Any other state MUST fail closed with the exact deterministic refusal code in precedence order: `security_stopped` > `session_stopped` > `session_frozen` > `reconciliation_required` (`Fence::Unknown`) > `fence_held` (`Fence::Held`) > `input_ineligible` (`input_state != Idle`).
- `HS-VCORE-005` (`decided`): **Irreversible Security-Stop & Locked-Access Latches:** Setting `security_stopped = true` or `input_state = SecurityStop` MUST latch both fields irreversibly; no subsequent `reconcile_input_state`, `set_input_state`, `release_fence`, or `unfreeze` call MAY clear `security_stopped`. Once `access_mode == Locked`, any attempt to raise access mode (`set_access_mode`) MUST fail closed with `CoreError::LockedAccessImmutable` (`locked_access_immutable`), and any attempt to exceed `global_max_access` MUST fail closed with `CoreError::AccessExceedsGlobalCeiling` (`access_exceeds_global_ceiling`).
- `HS-VCORE-006` (`decided`): **No `input_state == Unknown` Stall Trap:** `reconcile_input_state` MUST permit transitioning `InputState::Unknown` -> `InputState::Idle` (and `Fence::Unknown` -> `Fence::Open` via `reconcile_fence`) ONLY when `security_stopped == false`, `stop_requested == false`, and the shell supplies an explicit verified healthy-runner signal (`runner_healthy == true`, `in_flight_unknown == 0`). When `security_stopped == true`, reconciliation MUST fail closed with `security_stopped`.
- `HS-VCORE-007` (`decided`): **Multi-Step `GoalChain` Progress & Bounded Termination:** `goal_set` MUST require `step_count >= 1`, `grace_ms >= 1`, and `max_nudges >= 1`. `goal_advance` MUST fail closed (`goal_not_active`) unless `goal_state == Active`, and MUST fail closed (`goal_predicate_unmet`) if `predicate_ok == false`. When `current_index + 1 < step_count`, advancing MUST increment `current_index` by `1` and reset `nudges_sent = 0`; on the final step, it MUST transition `goal_state = Satisfied` (`completed = true`). `goal_nudge` MUST require True Quiescence (`HS-VCORE-008`); when `nudges_sent + 1 < max_nudges`, it MUST increment `nudges_sent`; when `nudges_sent + 1 >= max_nudges`, it MUST transition `goal_state = Exhausted` and emit `GoalAction::EmitStalled`.
- `HS-VCORE-008` (`decided`): **True Quiescence Soundness:** `is_truly_quiescent` MUST return `true` iff `input_state == InputState::Idle` AND `background_work == 0` AND `frozen == false` AND `elapsed_idle_ms >= grace_ms`. Any non-idle input state, non-zero descendant/background work count, frozen flag, or sub-grace elapsed duration MUST evaluate `false`.
- `HS-VCORE-009` (`decided`): **`WakeHook` Firing, Deduplication & One-Shot Delivery Safety:** `evaluate_wake_hook` MUST return `WakeDecision::Skip` when `frozen == true`, `wake_hooks_enabled == false`, the event bitmask does not match, or `last_trigger_key == trigger_key`. Otherwise it MUST return `WakeDecision::Fire`. Hook settlement (`settle_wake_hook`) MUST record `last_trigger_key` and increment `fired_count` ONLY on `DeliveryOutcome::Delivered`, MUST mark `once == true` hooks for removal ONLY on `Delivered` (preserving them on `Failed` for retry or observable error recording), and MUST preserve `once == false` hooks unconditionally across distinct trigger keys.
- `HS-VCORE-010` (`decided`): **`Reminder` Due Calculation & Event-Triggered Retention:** `evaluate_reminder` MUST return `ReminderDecision::Skip` when `disabled`, `frozen == true`, or `reminders_enabled == false`. Periodic/one-shot timed reminders (`every_secs > 0` or `after_secs > 0`) MUST fire iff `now_ms >= next_fire_ms`. Event-triggered reminders (`trigger_event != None`) MUST fire on matching event. On confirmed `Delivered`: (1) if `once == true`, mark for removal; (2) if `!once && every_secs > 0`, compute `next_fire_ms = checked_add(now_ms, checked_mul(every_secs, 1000))` (failing closed with `timestamp_overflow` on overflow); (3) if `!once && trigger_event != None && every_secs == 0`, RETAIN the reminder active (`Retain`, fixing the legacy disappearing event-reminder defect). On `Failed`, ALWAYS retain regardless of `once`.
- `HS-VCORE-011` (`decided`): **Freeze / Unfreeze Fence Round-Trip:** `freeze` MUST fail closed (`already_frozen`) if `frozen == true`, MUST save `pre_freeze_fence = fence`, set `frozen = true`, and preserve `security_stopped` and `stop_requested`. `unfreeze` MUST fail closed (`not_frozen`) if `frozen == false`, clear `frozen = false`, and restore `fence = pre_freeze_fence` without weakening `security_stopped` or `stop_requested`.
- `HS-VCORE-012` (`decided`): **Mandatory Lean 4.36.0 Theorem Corpus & Axiom Gate:** Every build of `lean/SanctuaryCore/` MUST pass `lake build` with `0 sorry`, `0 admit`, `0 bv_decide`, `0 native_decide`, `0 noncomputable`, `0` custom `axiom`, and `CheckAxioms.lean` confirming all 10 theorems (`HS-THM-001`..`HS-THM-010`) use strictly a subset of `{propext, Classical.choice, Quot.sound}`.

## 3. State Machine, Verdict Semantics & Data Model

### Core Types (`crates/sanctuary-core/src/types.rs`)
- `Fence`: `Open | Held | Unknown`
- `InputState`: `Idle | Busy | Draft | Approval | Unknown | SecurityStop`
- `RecordState`: `Queued | Unknown | Applied`
- `AccessMode`: `Locked (1) | Local (2) | Remote (3)`
- `GoalState`: `Inactive | Active | Satisfied | Completed | Exhausted`
- `WakeEventBit` (precomputed hex literals, zero shifts): `QUIESCENT = 0x0001`, `GOAL_STEP = 0x0002`, `GOAL_COMPLETED = 0x0004`, `GOAL_STALLED = 0x0008`, `UNSTUCK = 0x0010`, `INTERVENTION_NEEDED = 0x0020`, `DEFAULT_SUPERVISOR_MASK = 0x002C` (`0x0020 | 0x0008 | 0x0004`, excluding `QUIESCENT`).
- `DeliveryOutcome`: `Delivered | Failed`
- `CoreError` (closed enum): `SequenceExhausted`, `QueueCapacityExceeded`, `SecurityStopped`, `SessionStopped`, `SessionFrozen`, `ReconciliationRequired`, `FenceHeld`, `InputIneligible`, `LockedAccessImmutable`, `AccessExceedsGlobalCeiling`, `InvalidGoalSpec`, `GoalNotActive`, `GoalPredicateUnmet`, `NotQuiescent`, `AlreadyFrozen`, `NotFrozen`, `InvalidReminderSchedule`, `TimestampOverflow`, `InvalidCompaction`, `RunnerUnhealthy`.

### Three-Valued Verdict Semantics
- **`Admit` (`Ok(next_state)`):** Guard checks pass; pure deterministic transition produces the next state value.
- **`Refuse` (`Err(CoreError)`):** Precondition violated; zero mutation; deterministic refusal code returned.
- **`Close` (`SecurityStop` / `StopRequested` / `Satisfied` / `Exhausted` / `Remove`):** Irreversible terminal latches or one-shot resource retirement.

## 4. Closed Wire / CLI / Config Contract & Deterministic Refusal Codes

All `CoreError` variants map 1-to-1 to closed `REG-001` / `SPEC-011` wire refusal codes:
- `SequenceExhausted` -> `sequence_exhausted`
- `QueueCapacityExceeded` -> `queue_capacity_exceeded`
- `SecurityStopped` -> `security_stopped`
- `SessionStopped` -> `session_stopped`
- `SessionFrozen` -> `session_frozen`
- `ReconciliationRequired` -> `reconciliation_required`
- `FenceHeld` -> `fence_held`
- `InputIneligible` -> `input_ineligible`
- `LockedAccessImmutable` -> `locked_access_immutable`
- `AccessExceedsGlobalCeiling` -> `access_exceeds_global_ceiling`
- `InvalidGoalSpec` -> `invalid_goal_objective`
- `GoalNotActive` -> `goal_not_active`
- `GoalPredicateUnmet` -> `goal_predicate_unmet`
- `NotQuiescent` -> `not_quiescent`
- `AlreadyFrozen` / `NotFrozen` -> `already_frozen` / `not_frozen`
- `InvalidReminderSchedule` -> `invalid_reminder_schedule`
- `TimestampOverflow` -> `timestamp_overflow`
- `RunnerUnhealthy` -> `runner_unavailable`

## 5. Honest Threat Model & Security Invariants

- **Formal TCB Minimization:** Extraction runs strictly with `--no-default-features` so `core::fmt` never injects opaque axioms. No `unsafe`, no panics, no unchecked arithmetic (`checked_add` / explicit bounds only).
- **No Unbounded Loops or Resource Exhaustion:** Every mailbox compaction checks non-applied retention bounds; `GoalChain` nudges terminate deterministically at `max_nudges`; `u64::MAX` sequence saturation fails closed rather than wrapping to `0` (which would break runner replay detection).
- **No Privilege Escalation or Latch Bypass:** `Locked` access and `SecurityStopped` are mathematically proven irreversible in Lean 4 across all core state transition functions.
- **Residual Boundary Risks:** The Lean 4 proofs establish soundness of the extracted pure FSM; OS syscall fidelity, filesystem durability, and network/TLS framing remain verified empirically via `CONF-007`, property tests, and adversarial review.

## 6. Conformance Matrix & Verification Gates

| Rule / Theorem | Lean 4 Theorem (`SanctuaryCore.Proofs`) | Verification Suite |
|---|---|---|
| `HS-VCORE-002` / `HS-THM-001` | `mailbox_seq_strictly_monotonic` | `CONF-006`, `rust-test proof` |
| `HS-VCORE-003` / `HS-THM-002` | `mailbox_compaction_zero_loss` | `CONF-006`, `rust-test proof` |
| `HS-VCORE-004` / `HS-THM-003` | `fence_delivery_safety` | `CONF-006`, `rust-test proof` |
| `HS-VCORE-005` / `HS-THM-004` | `security_stop_and_locked_irreversible` | `CONF-006`, `rust-test proof` |
| `HS-VCORE-006` / `HS-THM-005` | `input_state_reconcile_soundness` | `CONF-006`, `rust-test proof` |
| `HS-VCORE-007` / `HS-THM-006` | `goal_chain_progress_and_termination` | `CONF-006`, `rust-test proof` |
| `HS-VCORE-008` / `HS-THM-007` | `quiescence_guard_soundness` | `CONF-006`, `rust-test proof` |
| `HS-VCORE-009` / `HS-THM-008` | `wakehook_dedup_and_once_safety` | `CONF-006`, `rust-test proof` |
| `HS-VCORE-010` / `HS-THM-009` | `reminder_due_and_retention_soundness` | `CONF-006`, `rust-test proof` |
| `HS-VCORE-011` / `HS-THM-010` | `freeze_unfreeze_fence_roundtrip` | `CONF-006`, `rust-test proof` |

- **Mandatory Gates (offloaded to `work-mac` via `rust-test --remote work-mac`):** `lint` (`clippy -D warnings`), `test` (nextest + doctests), `prop` (proptest FSM invariants), `security` (`cargo audit` + `cargo deny --locked check`), `proof` (`scripts/verify-lean.sh` + `lake build` + `CheckAxioms.lean`).
