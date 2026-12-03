<!-- axiloom-spec-sync: key=CONF-006 type=conformance state=accepted rev_no=1 rev_id=rev_tuqywzxyah2mxks3viygpestzq -->

> **Key:** `CONF-006` · **Type:** `conformance` · **State:** `accepted` · **Support:** `supported` · **Revision:** `r1` (`rev_tuqywzxyah2mxks3viygpestzq`)
> **Grounded On:** [SPEC-010](./SPEC-010.md)

# CONF-006: Verified Sanctuary Core FSM & Lean 4.36.0 Kernel Axiom Conformance Suite (SPEC-010)

- **Governing SPEC:** `SPEC-010`
- **Vector Path (`props.vector_path`):** `docs/conformance/CONF-006-core-fsm.json`
- **Runner Tool (`props.runner_tool`):** `TOOL-004` (`rust-test --remote work-mac` `test` + `prop` + `proof`)

## Executable Positive & Negative Test Vectors (`CORE-V01`..`CORE-V18`)
1. **Unbounded Monotonic Mailbox & Zero-Loss Compaction (`CORE-V01`..`CORE-V05`):** Verifies `seq=31 -> 32` and `seq=128 -> 129` compaction beyond legacy 32-record and 128-write ceilings, fail-closed `sequence_exhausted` at `u64::MAX`, fail-closed `queue_capacity_exceeded` when zero `applied` slots exist or when `notification_active == true`.
2. **Fence & Delivery Admission Safety (`CORE-V06`..`CORE-V09`):** Verifies `Open + Idle + !Frozen + !Stopped + !SecurityStopped` admits, while `Held` (`fence_held`), `Unknown` (`reconciliation_required`), and `Frozen` (`session_frozen`) refuse deterministically.
3. **Irreversible Latches & No `Unknown` Stall Trap (`CORE-V10`..`CORE-V12`):** Verifies `security-stop` cannot be cleared by reconciliation (`security_stopped`), transient `InputState::Unknown` reconciles safely to `Idle` when runner is healthy, and `AccessMode::Locked` is strictly immutable (`locked_access_immutable`).
4. **GoalChain, Quiescence, WakeHooks, Reminders & Freeze Round-Trip (`CORE-V13`..`CORE-V18`):** Verifies step advance & `nudges_sent` reset, bounded `max_nudges -> Exhausted` (`emit_stalled`), True Quiescence rejection when `background_work > 0`, one-shot WakeHook retention on `Failed` delivery, repeatable event-triggered Reminder retention on `Delivered`, and `Freeze`/`Unfreeze` fence round-trip.

## Mandatory Lean 4.36.0 Formal Proof Gate (`CheckAxioms.lean`)
All 10 theorems (`SanctuaryCore.Proofs.*`, `HS-THM-001`..`HS-THM-010`) MUST compile cleanly via `scripts/verify-lean.sh` and `rust-test --remote work-mac proof` with `0 sorry`, `0 admit`, `0 bv_decide`, `0 noncomputable`, `0` custom `axiom`, and transitive kernel axioms strictly within `{propext, Classical.choice, Quot.sound}`.
