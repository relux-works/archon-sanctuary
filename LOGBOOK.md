# Flight Logbook

> Institutional memory. Concise, factual, high-signal.
> Newest entries first. One block per insight.

## 2026-12-04

### 0423 — Rust CLI and conformance harness verification
- MILESTONE: `crates/sanctuary-cli/` implements the requested command/flag surface, native terminal filters, and pinned transport/store integration; `crates/sanctuary-conformance/` implements vector execution, isolated bidirectional process fixtures, and Go/Rust benchmark reporting.
- VALIDATION: `rust-test --remote work-mac lint`, `test`, and `security` each exited 0. Executable conformance: CORE-V01..V18 and SHELL-V01..V02 passed; eight process vectors explicitly skipped with backend tags.
- LIMIT: Transport remains stubbed in this worktree. Live SHELL-V03..V10 and benchmark measurements require the merged binaries and were not run.
- SCOPE: CLI/conformance, lockfile reconciliation, and `.cargo/config.toml` forcing test TMPDIR to `/tmp`; protected Rust crates, Go, Lean, and live operator sessions unchanged.

### 0417 — Darwin terminal restoration sets PENDIN
- FINDING: Restoring saved canonical termios on a newly allocated macOS PTY sets the kernel PENDIN bit; all input/output/control flags, control characters, and speeds otherwise match the saved values.
- FIX: `crates/sanctuary-cli/src/terminal.rs` tests RAII restoration on an error path, comparing every saved setting while excluding only PENDIN from local flags.
- SCOPE: Newly allocated test PTY; no operator terminal or live Sanctuary session touched.

### 0330 — Wire/store review corrections
- FINDING: The 0316 parity milestone covered its listed fixtures, not all Go inputs: wake strings, request dispatch and persisted-state validation had gaps.
- FIX: `crates/sanctuary-wire/src/model.rs` retains free-form wake strings; `crates/sanctuary-store/src/session.rs` validates journal metadata and refuses unsafe destinations before the marker.
- FIX: `crates/sanctuary-store/src/config.rs` separates home-file permissions from strict per-session privacy; empty placeholder re-exports were removed to restore workspace lint.
- VALIDATION: Remote lint and test passed after the review fixes.

### 0316 — Rust wire and durable store match the Go oracle
- MILESTONE: `crates/sanctuary-store/tests/go_reference.rs` checks the actual Go digest function, eight SHA-256 vectors, 18 schemas, pretty protocol checkpoints, selection.env bytes, and bidirectional state persistence in Rust tempdirs via a Go compiler overlay.
- FINDING: Go parity requires HTML/Unicode-separator escaping, nil-slice preservation, PascalCase driver fields, zero timestamps, and opaque checkpoint key/number preservation.
- SCOPE: `sanctuary-wire`, `sanctuary-store`; no Go, core, transport, CLI, conformance, Lean, or live-session changes.

### 0316 — Workspace Clippy results differ with a fresh target directory
- ANOMALY: Required remote `rust-test lint` returned 0; a fresh-target `cargo clippy --workspace --all-targets -- -D warnings` returned 101 on five existing unused re-exports in `crates/sanctuary-core/src/lib.rs:11`.
- VALIDATION: Targeted wire/store Clippy returned 0; required remote `rust-test test` returned 0; 17 scoped tests plus the explicit Go oracle passed.
- STATUS: Core re-exports remain unchanged under the wire/store scope restriction; workspace lint requires independent verification after core implementation.

## 2026-11-16

### Private input custody is a two-record transaction, not a flag
- FINDING: A replacement that merely marked a nonempty private journal failed could neither prove nor disprove an issued effect, and blocked the stop/revoke frames that cleanup needs.
- FIX: Journal frames reference the snapshot by sequence/digest; replacement reconstructs counters and receipts, turns an issued marker without receipt into an unknown effect, retains frames with no snapshot reference as unknown, terminates an unframed tail and marks the journal torn. Torn/unknown state holds new effects and automatic delivery; stop, revocation and controls stay reachable.
- VALIDATION LIMIT: Inert fixture effects and owned same-UID files only; no native adapter, launcher or alarm sink is exercised.

## 2026-10-29

### Admission is an execution binding, not a host-controller lifetime
- FINDING: PID and session timestamps cannot identify the retained execution, and a valid lease observation can become invalid while an adapter prepares input.
- FIX: Bind an internal synthetic record to full kernel birth/boot/UID/image identity, fixed execution metadata and a matching bound lease. Revalidate immediately before writes, persist proof/revisions, and latch observation loss across host replacement.
- VALIDATION LIMIT: Owned synthetic processes and injected leases only. The Darwin image hash identifies an interpreter for script-hosted programs; it does not attest script contents, confer signal authority or provide real launcher/Curator integration.

### 2127 — Transport termination must cancel the effect, not only set a flag
- FINDING: A reserved writer can resume after EOF and still enter stdin; a backpressured writer can complete later. Separately, an outbox loop can ignore EOF already present in a write reply and send its next action before polling.
- FIX: Close the actual stdin writer before publishing output termination, canceling pending I/O without waiting on write serialization. Keep uncertain receipts. Retire a valid reply receipt and persist the closed host fence before considering the next action.
- VALIDATION: A deterministic reservation barrier reproduces a post-EOF payload; a real filled pipe exercises cancellation before its reader is released, with live-output controls and receipt-only controller replacement. A two-action initialization reply fixture catches the missing host fence. Previously committed pipe bytes cannot be withdrawn.

### 2111 — Output EOF and process exit are different observations
- FINDING: A child can close stdout while keeping stdin open and remaining alive. Process-exit status alone leaves an old idle checkpoint eligible for another write into a dead observation transport.
- FIX: Runner protocol 3 exposes output termination independently, wakes tail readers and closes further writes. The host feeds that termination into the adapter EOF path and retains a closed fence across replacement. Protocol 2 runners are refused for this path.
- VALIDATION: A synthetic live child closing only stdout reproduces the old open/idle fence, then passes with the fix. Live output supplies a positive control; a collector read-error fixture shares the closed transport invariant. These are bounded same-user fixtures, not deployment confinement.

### 2038 — Native command receipts and turns need separate identities
- FINDING: A queued protocol command can be accepted before a native turn exists. Storing that command receipt as the turn ID makes a later valid completion impossible to correlate.
- FIX: The shared transition and durable notice record distinguish native receipt and turn IDs. Synthetic Codex, Claude stream-json and Muse MSP contract fixtures pair valid completion with wrong receipt/input/session rejection and verify rejected facts change neither state nor disk.
- LIMIT: Claude/Muse examples are schematic contract vectors, not native qualification. Codex 0.164.0 has separate disposable two-turn native evidence.

### 2035 — Recovery must observe uncertain writes without resending them
- FINDING: A host may die after journal commit but before recording a pipe-write reply. Reissuing an absent outbox action during recovery creates an effect that the prior execution never proved.
- FIX: Authenticated runner write receipts are read-only and payload-digest bound. Replacement reconciles only recorded writes; missing/unknown input remains fenced and conflicting receipts close processing. Transport acknowledgement, native acceptance and successful completion remain separate.
- VALIDATION: Synthetic child recovery covers written/missing/conflicting effects. Intentional resend and acceptance-as-completion plants each trigger the specific negative assertion. Raw incoming output stays out of the durable checkpoint.

### 1855 — Accepted connections must share the shutdown admission boundary
- FINDING: Closing a listener does not dispose of a connection already returned by accept but not yet registered. A late controller could escape the shutdown connection sweep and retain an unbounded idle read.
- FIX: Registration and shutdown synchronize on the same lock; closed runners reject registration and claims. A deterministic accepted-connection interleaving is paired with live controller admission and bounded shutdown.
- VALIDATION LIMIT: Fixture same-user sockets; this does not establish cross-user isolation or a real harness lifecycle.

### 1825 — Darwin child reap and signal serialization
- FINDING: Go 1.25.5 `os/wait_unimp.go` returns false for Darwin's waitability precheck; retaining an `os.Process` alone does not close its concurrent wait/signal PID-reuse window.
- FIX: `internal/runner/runner.go` serializes nonblocking `wait4` and signals; the child PID remains allocated until that reaper consumes exit, then its handle is retired. No stored-PID adoption.
- SCOPE: Synthetic M1 children only; launcher process-incarnation proof and process-tree containment remain separate qualification.
