<!-- axiloom-spec-sync: key=SPEC-009 type=spec state=accepted rev_no=1 rev_id=rev_4am4odoozwkr4wdtvrncxlvnze -->

> **Key:** `SPEC-009` · **Type:** `spec` · **State:** `accepted` · **Support:** `supported` · **Revision:** `r1` (`rev_4am4odoozwkr4wdtvrncxlvnze`)
> **Grounded On:** [SPEC-001](./SPEC-001.md), [SPEC-003](./SPEC-003.md)
> **Supports:** [CONF-005](./CONF-005.md), [REG-001](./REG-001.md)

# SPEC-009: SessionHost CLI & UDS Wire Contract and Abstract RuntimeProvider Consumer Boundary

## 1. Abstract, Scope & Non-Goals
This specification defines: (1) the closed **SessionHost CLI & UDS NDJSON Wire Contract** (`session-host/v1`) exposed by `haligward-sanctuary` so external orchestrators, profile managers, and seat tools can manage supervised sessions without Go module coupling; and (2) the abstract **out-of-scope `RuntimeProvider` Consumer Boundary** (`runtime-provider/v1`) invoked by `haligward-sanctuary` (`up`, `doctor`, `start`, and native protocol drivers) via subprocess CLI rather than importing any external runtime Go module.

The key words `MUST`, `MUST NOT`, `REQUIRED`, `SHALL`, `SHOULD`, and `MAY` are to be interpreted as described in RFC 2119 and RFC 8174.

**Non-Goals & Out-of-Scope Boundaries:** Implementing harness adapters, model catalogs, or CLI flag compilation (e.g., an external `RuntimeProvider` such as `haligward-pantheon` or mock `figantheon`), profile composition (e.g., `haligward`), OS seat provisioning (e.g., `haligward-seat`), and credential proxies are strictly **out of scope**.

## 2. Terminology & Numbered Rule Inventory
- `HS-WIRE-001` (`decided`): **UDS Frame & Codec Contract:** Every control RPC over `host.sock` MUST use single-line NDJSON (`<= 65,536` B `localipc.MaxFrame`). Server inbound decoding MUST reject unknown JSON fields (`DisallowUnknownFields`); client response decoding MUST be additive-tolerant (`ReadCompat`).
- `HS-WIRE-002` (`decided`): **Closed 26-Op UDS Surface:** The server MUST dispatch exactly 26 operations: `status`, `observe`, `enqueue`, `hold`, `release`, `stop`, `goal.set`, `goal.clear`, `goal.status`, `goal.advance`, `switch_mode`, `wait`, `attach`, `hook.add`, `hook.list`, `hook.remove`, `hook.clear`, `reminder.add`, `reminder.list`, `reminder.remove`, `reminder.clear`, `model.set`, `model.revert`, `model.status`, `freeze`, `unfreeze`. Any other `op` MUST return `unsupported_operation`.
- `HS-WIRE-003` (`decided`): **Epoch-Guarded Mutations:** Read-only ops (`status`, `observe`, `goal.status`, `hook.list`, `reminder.list`) MAY omit epoch; all state-mutating ops MUST match `request.Execution == state.Execution && request.Epoch == state.Epoch` or fail closed with `stale_session`.
- `HS-WIRE-004` (`decided`): **Streaming Slot Release:** Blocking streaming ops (`wait`, `attach`) MUST release their concurrency slot (cap `32` concurrent non-streaming RPCs) before entering streaming loops so control RPCs (`status`, `enqueue`, `stop`) never starve.
- `HS-WIRE-005` (`decided`): **Closed CLI Surface (`haligward-sanctuary`):** The CLI MUST expose `start`, `serve`, `up`, `list`, `doctor`, `guide`, `status`, `inspect`, `features`, `wait`, `observe`, `enqueue`/`send`, `stop`, `request`, `rules`, `goal`, `hooks`, `reminders`, `model`, `freeze`, `unfreeze`, `switch-mode`, and `attach`, supporting `--json` structured stdout where applicable.
- `HS-WIRE-006` (`decided`): **Abstract `RuntimeProvider` Subprocess Boundary:** `haligward-sanctuary` MUST NOT import any external runtime-adapter Go module in `go.mod`. Whenever `up`, `doctor`, or a protocol-driven session requires launch compilation, capability-drift inspection, or a native session driver, Sanctuary MUST resolve the configured `runtime_provider` executable (env `HALIGWARD_RUNTIME_PROVIDER` > machine config `providers.runtime_provider` > PATH `haligward-pantheon`) and invoke the closed `runtime-provider/v1` CLI wire contract (`launch-compile`, `drift`, `driver`).
- `HS-WIRE-007` (`decided`): **Local Schema Ownership for `launch.json` / `runtime.json`:** `haligward-sanctuary` MUST parse and validate `launch-spec/v1` (`launch.json`) and `seat-runtime/v1` (`runtime.json`) via its own closed local schema codec (`DisallowUnknownFields`) and delegate harness-specific flag compilation to the configured `runtime_provider`.
- `HS-WIRE-008` (`decided`): **Builtin Fixture Adapter Independence:** The deterministic `json-fixture` notice/protocol adapter used for self-tests and headless fixture supervision MUST remain self-contained inside `haligward-sanctuary` with zero external runtime module dependencies.
- `HS-WIRE-009` (`decided`): **Provider Fail-Closed & Drop-In Replaceability:** If the configured `runtime_provider` binary is missing, exits non-zero, or emits malformed JSON, `up`/`doctor`/`start` MUST fail closed with a structured provider error (`runtime_provider_unavailable` / `runtime_provider_failed`). Any compliant mock binary (e.g., `figantheon`) MUST work identically as a drop-in replacement.

## 3. State Machine, Verdict Semantics & Data Model
- **RPC Lifecycle:** `Accept -> PeerAllowed -> ReadLine(<=64KiB) -> EpochCheck -> Dispatch -> WriteResponseLine -> Close` (or upgrade to `wait`/`attach` stream).
- **RuntimeProvider Subprocess Lifecycle:** `ResolveProviderBinary -> Exec(argv, stdin JSON, timeout) -> DecodeEnvelope("runtime-provider/v1") -> ApplyResult | FailClosed`.

## 4. Closed Wire / CLI / Config Contract & Deterministic Refusal Codes
- **Provider Resolution Order:** `--runtime-provider` flag > `HALIGWARD_RUNTIME_PROVIDER` env > machine config `providers.runtime_provider` > default `"haligward-pantheon"`.
- **Refusal Codes:** `unsupported_operation`, `stale_session`, `frame_too_large`, `invalid_frame`, `peer_refused`, `host_unavailable`, `wait_capacity_exceeded`, `attach_use_tmux`, `runtime_provider_unavailable`, `runtime_provider_failed`, `runtime_provider_invalid_response`.

## 5. Honest Threat Model & Security Invariants
- **Zero Compile-Time Lock-In:** Decoupling `haligward-sanctuary` from external runtime Go modules eliminates transitive dependency bloat and prevents harness-specific credentials/logic from entering the session-host TCB.
- **No Shell Interpolation:** Invoking `providers.runtime_provider` MUST use `exec.CommandContext(ctx, binary, args...)` with explicit argv and bounded timeouts, never `sh -c`.
- **Bounded Subprocess Output:** Responses from external `runtime_provider` invocations MUST be bounded (`<= 256 KiB` per frame/response) to prevent memory exhaustion.

## 6. Conformance Matrix & Verification Gates
| Rule IDs | Verification Target | Conformance Suite |
|---|---|---|
| `HS-WIRE-001..005` | `internal/sessionhost/{server,delivery_conformance,interactive_backend_conformance}_test.go` | `CONF-005` |
| `HS-WIRE-006..009` | `internal/sessionhost/{up,doctor,runtime_provider}_test.go` (incl. `figantheon` mock provider replaceability test) | `CONF-005` |
- Gate: `go vet ./... && go test -race -count=1 ./...` with ZERO `haligward-pantheon` entry in `go.mod`.
