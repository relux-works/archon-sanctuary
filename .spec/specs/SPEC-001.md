<!-- axiloom-spec-sync: key=SPEC-001 type=spec state=accepted rev_no=3 rev_id=rev_5hkfbx2m3jwgrq7dfhwoivdzhy -->

> **Key:** `SPEC-001` · **Type:** `spec` · **State:** `accepted` · **Support:** `supported` · **Revision:** `r3` (`rev_5hkfbx2m3jwgrq7dfhwoivdzhy`)
> **Grounded On:** [AXIOM-001](./AXIOM-001.md)
> **Supports:** [CONF-003](./CONF-003.md), [REG-001](./REG-001.md), [SPEC-008](./SPEC-008.md), [SPEC-009](./SPEC-009.md)

# SPEC-001: Independent Host-Runner Core, Crash-Durable State Journal & Debug-Attach Contract

## 1. Abstract, Scope & Non-Goals
This specification defines the foundational two-process architecture of Haligward Sanctuary (`internal/runner`, `internal/sessionhost` core & `store.go`, `internal/sessionhost/debug_*.go`): survivor continuity across host restarts, bounded unread output custody, crash-durable atomic state persistence, and the bounded debug-attach inspection/writer contract.

The key words `MUST`, `MUST NOT`, `REQUIRED`, `SHALL`, `SHOULD`, and `MAY` are to be interpreted as described in RFC 2119 and RFC 8174.

**Non-Goals & Out-of-Scope Boundaries:** Agent CLI flag compilation, harness capability probing, and native session-driver implementations belong to an out-of-scope `RuntimeProvider` (`SPEC-009`). OS user isolation and credential proxying belong to out-of-scope seat and proxy providers.

## 2. Terminology & Numbered Rule Inventory
- `HS-CORE-001` (`decided`): **Two-Process Boundary (NI-1):** The child process MUST be owned by a dedicated runner process exposing a private Unix socket (`runner.sock`); the runner MUST maintain a bounded `69,633`-byte unread output ring and kernel child birth identity (`child_birth`).
- `HS-CORE-002` (`decided`): **Survivor Continuity (NI-2):** Reopening or restarting the session host against a live runner MUST increment `state.epoch` (`epoch + 1`), re-claim the runner without terminating the child process, and reject stale-epoch requests with `stale_session`.
- `HS-CORE-003` (`decided`): **Bounded Arbitrary UTF-8 Payloads (NI-3):** Notice `prompt` and `reference` fields MUST accept arbitrary valid UTF-8 up to `32,768` bytes without shell escaping or control-character corruption.
- `HS-CORE-004` (`decided`): **Crash-Durable Persistence (`store.go`):** Every state mutation MUST write `state.pending` (`O_CREATE|O_EXCL|O_NOFOLLOW`, `0600`) + `fsync`, write `state.json` (<= `65,536` B `localipc.MaxFrame`) + `fsync`, rename atomically, `fsync` directory, and unlink `state.pending`. A surviving `state.pending` on reopen MUST fail closed with `state_update_unknown`.
- `HS-CORE-005` (`decided`): **Private State Directory & Flock:** The session state directory MUST have mode `0700` (`state_directory_not_private`), and an exclusive `flock` on regular `0600` `O_NOFOLLOW` lockfile MUST prevent concurrent host instances (`host_already_active`).
- `HS-CORE-006` (`decided`): **In-Flight Delivery Marker & Fence:** Before writing a notice to the runner, the host MUST persist `record.State = "unknown"` while releasing the state mutex across I/O. Unacknowledged writes MUST transition `state.Fence` to `"unknown"` (`reconciliation_required`) and MUST NEVER silently replay.
- `HS-CORE-007` (`decided`): **Environment Home Precedence:** Default Sanctuary home MUST resolve strictly in order: `HALIGWARD_SANCTUARY_HOME` > `ARCHON_SANCTUARY_HOME` > `CURATOR_SESSION_HOST_HOME` > `~/.haligward/sanctuary` > `~/.archon/sanctuary`.
- `HS-DBG-001` (`decided`): **Debug-Attach Bounded Custody:** Volatile output tail MUST be capped at `8 MiB / 15m`; private debug journal MUST be `0600`, capped at `4 MiB`, and purged at session retirement. Terminal/busy deadlines MUST enforce `15m` / `30m`.
- `HS-DBG-002` (`decided`): **Debug-Attach Capability Grants & Writer Lease:** Attach grants MUST use 256-bit capabilities scoped to closed rights (`view`, `writer_control`, `text`, `native_response`, `stop`), a `60s` writer lease (`<= 20s` renew), and writer FSM states `{automatic, claimed, held, stopped}`.
- `HS-DBG-003` (`decided`): **Closed Debug Refusal Envelopes:** Public launch-status refusals (`V00`–`V08`, `urn:relux:task-board:session-launch-status` v1.0.0) and host-private refusals (`V09`–`V23`, `host-debug-attach/1`) MUST return exact deterministic codes without leaking transcript contents.

## 3. State Machine, Verdict Semantics & Data Model
### Core FSMs
- **`State.Fence`:** `open <-> held`; unacknowledged runner I/O -> `unknown` (blocks delivery until reconciliation).
- **`Record.State`:** `queued -> unknown -> applied` (or `unknown -> queued` + `Fence=held` on freeze).
- **`InputState`:** `{idle, busy, draft, approval, unknown, security_stop}` (`security_stop` REQUIRES `SecurityStopped == true`).
- **`Debug.WriterState`:** `{automatic, claimed, held, stopped}`.

### Three-Valued Verdict Semantics
- **`Admit`:** Valid lock, private `0700` dir, intact `state.json` (`Sequence` contiguous, digest verified), and valid runner claim -> host enters serving state.
- **`Refuse`:** Missing/corrupt state, leftover `state.pending`, stale epoch, unknown fence, invalid debug grant, or `<= 0` / `> 60s` server timeout fails closed with exact code.
- **`Close`:** `stop` / `SecurityStopped` closes notice admission (`session_stopped` / `security_stopped`) and terminates cleanly after draining I/O.

## 4. Closed Wire / CLI / Config Contract & Deterministic Refusal Codes
- **Store Refusals:** `invalid_state_directory`, `state_directory_not_private`, `state_lock_unavailable`, `invalid_state_lock`, `host_already_active`, `state_update_unknown`, `state_missing`, `state_unreadable`, `state_not_private`, `state_corrupt`, `state_capacity_exceeded`, `state_write_failed`, `state_sync_unknown`.
- **Host / Runner Refusals:** `stale_session`, `reconciliation_required`, `session_stopped`, `security_stopped`, `epoch_exhausted`, `runner_claim_refused`, `runner_unavailable`, `runner_closed`, `child_pipe_failed`, `child_start_failed`, `child_birth_unavailable`, `identify_conflict`.
- **Debug-Attach Public (`V00`–`V08`):** `session_generation_stale`, `attach_not_enabled`, `attach_capability_unsupported`, `attach_admission_conflict`, `attach_unauthorized`, `attach_grant_revoked`, `attach_binding_unavailable`, `attach_binding_conflict`, `attach_in_use`.
- **Debug-Attach Host-Private (`V09`–`V23`):** `input_writer_required`, `input_busy`, `input_observation_stale`, `input_fenced`, `input_stopped`, `input_invalid`, `input_conflict`, `input_capacity_exceeded`, `input_storage_unavailable`, `input_effect_unknown`, `input_operation_unsupported`, `interaction_unsupported`, `interaction_stale`, `interaction_owner_required`, `input_right_required`.

## 5. Honest Threat Model & Security Invariants
- **Symlink & Permission Substitution:** All state and lock file opens MUST pass `O_NOFOLLOW` and enforce `0700` dir / `0600` file permissions so untrusted local users cannot redirect host writes.
- **No Lock Across Blocking I/O:** `h.mu` MUST NOT be held across runner RPCs or subprocess waits, preventing control-plane deadlocks while preserving crash safety via persisted `unknown` state.
- **PID Reuse Spoofing:** Runner identity verification MUST validate kernel child birth timestamp (`child_birth`) rather than PID alone.

## 6. Conformance Matrix & Verification Gates
| Rule IDs | Verification Target | Conformance Suite |
|---|---|---|
| `HS-CORE-001..007` | `internal/runner/*_test.go`, `internal/sessionhost/{host,crash,protocol}_test.go` | `CONF-003` |
| `HS-DBG-001..003` | `internal/sessionhost/debug_{attach,input,rights,sinks,recovery,observer}_test.go` | `CONF-003` |
- Gate: `go vet ./... && go test -race -count=1 ./internal/runner/... ./internal/sessionhost/...`.
