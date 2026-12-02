<!-- axiloom-spec-sync: key=CONF-003 type=conformance state=accepted rev_no=2 rev_id=rev_hohosraeexjlmgzq4hk62flna4 -->

> **Key:** `CONF-003` · **Type:** `conformance` · **State:** `accepted` · **Support:** `supported` · **Revision:** `r2` (`rev_hohosraeexjlmgzq4hk62flna4`)
> **Grounded On:** [SPEC-001](./SPEC-001.md), [SPEC-003](./SPEC-003.md), [SPEC-004](./SPEC-004.md)

# CONF-003: Host-Runner Core, Debug-Attach, Supervision, Unstuck & WakeHook Conformance Suite (SPEC-001, SPEC-003, SPEC-004)

- **Governing SPECs:** `SPEC-001`, `SPEC-003`, `SPEC-004`, `REG-001`
- **Vector Paths (`props.vector_path`):** `internal/runner/runner_test.go,internal/goal/goal_test.go,internal/unstuck/unstuck_test.go,internal/sessionhost/host_test.go,internal/sessionhost/crash_test.go,internal/sessionhost/debug_attach_test.go,internal/sessionhost/reminders_test.go,internal/sessionhost/wakehooks_test.go,internal/sessionhost/freeze_test.go`
- **Runner Tool (`props.runner_tool`):** `TOOL-003` (`go test -race -count=1 ./internal/runner/... ./internal/goal/... ./internal/unstuck/... ./internal/sessionhost/...`)

## Positive & Negative Test Vectors
1. **Crash Durability & Survivor Continuity:** Verify `state.pending` fail-closed (`state_update_unknown`), epoch increment on host reopen, 69,633B unread ring custody, and `child_birth` identity validation.
2. **Debug-Attach V00–V23:** Verify 256-bit capability grants, `60s` writer lease enforcement, 4 MiB journal bounds, and all V00–V23 refusal envelopes.
3. **GoalChain, Unstuck & WakeHooks:** Verify True Quiescence (`GraceMs`), self-goal token in `locked` mode, latest-wins reminder coalescing, 8 built-in modal/refusal rules, `DefaultSupervisorWakeEvents` excluding `quiescent`, and freeze/unfreeze restoration.
