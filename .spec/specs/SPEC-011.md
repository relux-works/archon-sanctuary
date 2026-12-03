<!-- axiloom-spec-sync: key=SPEC-011 type=spec state=accepted rev_no=1 rev_id=rev_x5772yytupegg46oieec4va66m -->

> **Key:** `SPEC-011` · **Type:** `spec` · **State:** `accepted` · **Support:** `supported` · **Revision:** `r1` (`rev_x5772yytupegg46oieec4va66m`)
> **Grounded On:** [AXIOM-001](./AXIOM-001.md)
> **Supports:** [CONF-007](./CONF-007.md)

# SPEC-011: Thin Rust Shell (`sanctuary-{wire,store,transport,cli,conformance}`), Wire Parity, Zero FD-Leak `--detach` & Bidirectional Go<->Rust Interop

## 1. Abstract, Scope & Non-Goals

This specification defines the thin, panic-free, `#![forbid(unsafe_code)]` Rust shell crates wrapping the formally verified `sanctuary-core` (`SPEC-010`) to deliver a 100% drop-in replacement `haligward-sanctuary` binary (`darwin/arm64` and `linux`) that preserves full CLI, UDS (`host.sock` / `runner.sock`), TLS 1.3, `state.json`, WakeHook, and `runtime-provider/v1` compatibility while permanently eliminating real-world Go daemon scars.

The key words `MUST`, `MUST NOT`, `REQUIRED`, `SHALL`, `SHOULD`, and `MAY` are to be interpreted as described in RFC 2119 and RFC 8174.

**Scope:**
- Workspace crate topology: `crates/sanctuary-core` (`#![no_std]`), `crates/sanctuary-wire` (shared closed/compat wire & `state.json` DTOs + Go-exact notice digest), `crates/sanctuary-store` (atomic `0600`/`0700` `flock` + `state.pending` persistence), `crates/sanctuary-transport` (UDS `LOCAL_PEERCRED`/`SO_PEERCRED` ACLs, 26-op NDJSON RPC server/client, TLS 1.3 `rustls` mutual Ed25519, zero FD-leak `--detach` daemonizer, native PTY multiplexer + `tmux` driver, bounded async WakeHooks & Reminders host runtime), `crates/sanctuary-cli` (drop-in `haligward-sanctuary` CLI), and `crates/sanctuary-conformance` (executable `CONF-006`/`CONF-007` vector & bidirectional Go<->Rust interop harness).
- Permanent remediation of production scars: nested `--detach` env leak & inherited FD leaks, fake-success detach exit 0, stale socket / dead-runner reclaim without losing `GoalChain`/`WakeHooks`/`Reminders`, synchronous WakeHook/`CheckCmd` stalls on `status` RPCs, `stop` failing on native PTY sessions, `runner.MaxWrites=128` ceiling, and headless reminder coalescing sequence corruption.
- Live safety invariant: all tests, soak runs, and staged release builds MUST execute strictly inside isolated `/tmp` homes and MUST NEVER disrupt live Sanctuary sessions or overwrite `~/.local/bin/haligward-sanctuary`.

**Non-Goals & Out-of-Scope Boundaries:**
- Replacing live operator binaries in `~/.local/bin` (staged arm64 artifact + SHA-256 handed off to an out-of-scope system administrator).
- Implementing external harness flag compilers, model catalogs, or native protocol drivers (delegated via `runtime-provider/v1` CLI boundary to an out-of-scope `RuntimeProvider`, e.g., `haligward-pantheon`).
- Implementing OS user/group seat provisioning or external credential proxies (out of scope).

## 2. Terminology & Numbered Rule Inventory

- `HS-RSHELL-001` (`decided`): **Workspace Safety & Zero-Panic Discipline:** All workspace crates MUST compile under Rust Edition 2024 with `[workspace.lints.rust] unsafe_code = "forbid"` and `[workspace.lints.clippy] unwrap_used = "deny", expect_used = "deny", panic = "deny"`. Library crates MUST use `thiserror` v2 typed errors; `anyhow` is permitted solely in binary entrypoints (`sanctuary-cli`, `sanctuary-conformance`). Every state mutation in the shell MUST branch strictly on `sanctuary-core` verdicts.
- `HS-RSHELL-002` (`decided`): **Exact Go `state.json` & Notice Digest Parity:** `sanctuary-wire` MUST deserialize and emit `state.json` schemas 100% compatible with the Go implementation (`version` 1..4, `execution`, `runner_instance`, `adapter`, `selection`, `saved_selection`, `revert_on_event`, `epoch`, `sequence`, `fence`, `records`, `stop_requested`, `input_state` with wire value `"security-stop"`, `security_stopped`, `protocol` with PascalCase `ap.View`/`ap.Attention`/`ap.Usage`, `goal` tolerating/emitting RFC3339 timestamps including Go zero `"0001-01-01T00:00:00Z"`, `wake_hooks`, `reminders`, `pending_interactive`, `features`, `frozen*`, etc.). `digest_notice_mode` MUST compute exact SHA-256 over Go-identical JSON serialization (`{"Notice":{...},"Selection":{...}}` and `{"Mode":"work-reference","Notice":{...},"Selection":{...}}` including Go HTML escaping of `<`, `>`, `&`) so Go and Rust pass `store.read()` cross-verification bidirectionally.
- `HS-RSHELL-003` (`decided`): **Atomic Durable `state.json` Persistence (`sanctuary-store`):** Session state directories MUST enforce `0700` permissions (`state_directory_not_private`) and exclusive `flock(LOCK_EX|LOCK_NB)` on regular `0600` `O_NOFOLLOW` `host.lock` (`host_already_active`). Writes MUST follow `state.pending` (`O_CREAT|O_EXCL|O_NOFOLLOW`, `0600`) + `sync_all` -> temp file (`0600`) + `sync_all` -> atomic `rename` to `state.json` -> parent dir `sync_all` -> unlink `state.pending`. Enforcing `state.json <= 65,536` B MUST remain fail-closed (`state_capacity_exceeded`), and `PendingInteractive` MUST enforce bounded eviction/capacity checks before serialization so a host never bricks its own `state.json`.
- `HS-RSHELL-004` (`decided`): **Closed 26-Op UDS & TLS 1.3 Wire Parity (`sanctuary-transport`):** `host.sock` MUST enforce `localipc.MaxFrame = 65,536` B single-line NDJSON, strict unknown-field rejection on server inbound decoding (`#[serde(deny_unknown_fields)]`), additive-tolerant response decoding on clients, `32`-slot non-streaming RPC concurrency with immediate slot release on streaming `wait`/`attach`, `16`-slot `wait` subscriber cap with two-phase `WaitDelivery`/`WaitAck`, exact 26 `Request.Op` dispatch (`status`..`unfreeze`), default `0600` same-UID + opt-in `0660` group ACL with kernel `LOCAL_PEERCRED`/`SO_PEERCRED` + NSS group fallback + client anti-squatting `st.Uid == peerUID`, and TLS 1.3 (`rustls`, zero OpenSSL) mutual Ed25519 `authorized_keys` authentication when `access_mode == "remote"`.
- `HS-RSHELL-005` (`decided`): **Zero FD-Leak & Nested-Safe `--detach` Daemonization:** `haligward-sanctuary start --detach` MUST:
  1. Mark every inherited file descriptor `>= 3` with `FD_CLOEXEC` before spawning the detached daemon child so zero caller pipes or sockets leak across `exec`.
  2. Redirect child stdin to `/dev/null` (capturing piped `--plan` stdin to a private `0600` temp file beforehand when `--plan` is omitted), stdout/stderr to `<state_dir>/host.log`, and call `setsid()` in the detached child to detach cleanly from the controlling terminal.
  3. Explicitly scrub `HALIGWARD_SANCTUARY_DETACHED` and `ARCHON_SANCTUARY_DETACHED` from the detached daemon's environment immediately after reading the internal detach flag so grandchildren spawned inside a detached session NEVER hang when invoking `start --detach`.
  4. Wait for BOTH daemon child liveness AND a live `status` RPC response on `host.sock` (up to `5s`); if the child exits early or `host.sock` never becomes healthy, `start --detach` MUST exit non-zero (`daemon_start_failed`) with the child log tail rather than printing fake `"ok"`.
- `HS-RSHELL-006` (`decided`): **Safe Stale Socket Reclaim & Survivor Continuity (`CHG-002`):** Before binding `host.sock` or `runner.sock`, `sanctuary-transport` MUST acquire exclusive `host.lock` (`flock(LOCK_EX|LOCK_NB)`). Once `host.lock` is held, a stale socket file that fails non-blocking `connect()` (`ECONNREFUSED` / `ENOENT`) MAY be unlinked and re-bound safely. `--fresh` MUST NEVER unlink an actively `flock`-held `host.lock` (failing closed with `host_already_active`). Restarting a session after a dead runner PID MUST allow reclaiming with a new `runner_instance` while preserving persisted `GoalChain`, `WakeHooks`, `Reminders`, and monotonic `sequence` without requiring `--fresh`.
- `HS-RSHELL-007` (`decided`): **Elimination of Legacy Control-Plane Scars:**
  1. **Unbounded Lifetime Delivery:** `runner` and `host` MUST compact `applied` writes/records while maintaining strictly monotonic `u64` sequences (eliminating `MaxRecords=32` and `runner.MaxWrites=128` ceilings). Headless reminder coalescing MUST NEVER renumber existing records' sequences.
  2. **Non-Blocking `status` & Async WakeHook Retry:** Read-only `status` / `goal.status` RPCs MUST NEVER run synchronous `CheckCmd` subprocesses or block on WakeHook retry backoff. WakeHook retries MUST run asynchronously in bounded per-hook tasks, include `"stale_session"` in the transient retry code set alongside `"host_unavailable"`/`ECONNREFUSED`/`ENOENT`/`EOF`, remove `once == true` hooks ONLY after confirmed delivery, and record observable `last_delivery_error` on exhaustion.
  3. **Input-State Default & Native Stop:** Headless/tmux `json-fixture` sessions without explicit `--input-state` MUST initialize `input_state = "idle"` (not deadlocked `"unknown"`). `stop` MUST cleanly terminate BOTH the runner and any active `NativeBackend` PTY child process and exit the host daemon loop so `up --restart` succeeds reliably.
  4. **Goal Advance Parity:** `goal.advance` MUST deliver the next step notice via Tier-1 `wait` / interactive queue when active (falling back to headless enqueue otherwise) and MUST fire `goal_step` / `goal_completed` WakeHooks consistently with automatic quiescence transitions.
- `HS-RSHELL-008` (`decided`): **Drop-In CLI & Compat Environment Surface (`sanctuary-cli`):** The Rust binary `haligward-sanctuary` MUST implement the complete CLI command tree (`start`, `serve`, `up`, `list`, `doctor`, `guide`, `status`, `inspect`, `features`, `wait`, `enqueue`, `send`, `observe`, `stop`, `request`, `rules`, `goal`, `hooks`, `reminders`, `model`, `freeze`, `unfreeze`, `switch-mode`, `attach`, and internal `__nop-runner`), preserving exact flag names, exit codes (`wait`: `0`/`124`/`1`/`2`; `doctor`: `0`/`1`/`2`), `--json` output, `HALIGWARD_*` > `ARCHON_*` > `CURATOR_*` env/home precedence, dual-prefix `HALIGWARD_WAKE_*` + `ARCHON_WAKE_*` / `selection.env`, and external `runtime-provider/v1` CLI delegation (`launch-compile`, `drift`, `driver`).
- `HS-RSHELL-009` (`decided`): **Bidirectional Go<->Rust Interop & Live Safety:** `crates/sanctuary-conformance` MUST execute live cross-process interop tests in BOTH directions inside isolated `/tmp` session homes:
  - Go daemon <-> Rust CLI (`status`, `enqueue`, `wait`, `goal`, `hooks`, `reminders`, `freeze`/`unfreeze`, `stop`).
  - Rust daemon <-> Go CLI (same matrix, strict decoding on both sides).
  - Cross-engine `state.json` restart/reopen continuity (Go writes `state.json` -> Rust opens & increments epoch; Rust writes `state.json` -> Go opens & verifies digests).
  - Every `VECTOR` and `SUMMARY` output line MUST tag `[backend=live]` or `[backend=mock]` and enforce `SANCTUARY_REQUIRE_LIVE=1` fail-closed when live binaries are missing.
- `HS-RSHELL-010` (`decided`): **Staged Release Artifact & Cutover Safety:** Final release builds (`cargo build --release --bin haligward-sanctuary` for `aarch64-apple-darwin`) MUST be staged to a dedicated staging path with verified SHA-256 checksum and Go-vs-Rust benchmark measurements (binary size, startup latency, UDS RPC p50/p99, memory RSS). No automated step MAY modify `~/.local/bin/haligward-sanctuary` or signal live operator Sanctuary sessions.

## 3. State Machine, Verdict Semantics & Data Model

### Architecture & Ownership
```
[CLI / Remote TLS 1.3 / UDS Client]
        | (64 KiB NDJSON, PeerUID/GID or Ed25519 mTLS)
        v
[sanctuary-transport] (Async Tokio Server, Wait/Attach Streams, Native PTY / Tmux, Async WakeHooks/Reminders)
        | (branch strictly on core verdicts)
        v
[sanctuary-core] (#![no_std], Lean 4.36.0 proven FSM)  <--->  [sanctuary-wire] (Go-compat DTOs & SHA-256 Digest)
        |
        v
[sanctuary-store] (0700 dir, 0600 flock host.lock, state.pending -> temp -> fsync -> rename)
```

### Three-Valued Verdict Semantics
- **`Admit`:** Peer credentials / mTLS verified, inbound JSON passes strict `deny_unknown_fields`, epoch matches on mutating ops, `sanctuary-core` returns `Ok` -> persist atomically via `sanctuary-store`, reply `{"code":"ok",...}`.
- **`Refuse`:** Unknown field, oversized frame (`> 65,536` B), unauthorized peer, stale epoch, core invariant refusal, or missing live daemon -> zero mutation, deterministic refusal code.
- **`Close`:** `stop`, `security-stop`, fatal `state.pending` corruption, or PTY child exit -> drain active streams cleanly, release `host.lock`, exit daemon.

## 4. Closed Wire / CLI / Config Contract & Deterministic Refusal Codes

- **Shared Wire Crate (`sanctuary-wire`):** Single source of truth for `State`, `Record`, `Notice`, `Selection`, `GoalStatus`, `WakeHook`, `Reminder`, `InteractiveQueueItem`, `Features`, `GlobalConfig`, `Request`, `Response`, `WaitDelivery`, `WaitAck`, `AttachFrame`, `LaunchSpec`, `RuntimeSnapshot`, `RunnerRequest`, `RunnerResponse`, and `digest_notice_mode`.
- **New Deterministic Refusal Codes (extending `REG-001`):** `sequence_exhausted`, `session_frozen`, `fence_held`, `not_quiescent`, `already_frozen`, `not_frozen`, `timestamp_overflow`, `daemon_start_failed`.
- **RuntimeProvider (`runtime-provider/v1`):** Response bound `<= 262,144` B (`256 KiB`, per `SPEC-009` `HS-WIRE-009`), invoked strictly via `Command::new(binary).args(...)` (zero shell interpolation).

## 5. Honest Threat Model & Security Invariants

- **Zero `unsafe` in Workspace:** Enforced at compile time via `[workspace.lints.rust] unsafe_code = "forbid"`. All OS primitives (`flock`, `LOCAL_PEERCRED`/`SO_PEERCRED`, `setsid`, `FD_CLOEXEC`, PTY, `termios`) use vetted safe Rust wrappers audited by `cargo audit` & `cargo deny --locked check`.
- **Pure-Rust Post-Quantum-Ready Crypto Posture:** Remote transport uses `rustls` TLS 1.3 with mutual Ed25519 authentication (`deny.toml` bans `openssl`, `openssl-sys`, `native-tls`, `rsa`, `md-5`, `sha-1`). Self-goal tokens compared via `subtle::ConstantTimeEq` and wrapped in `zeroize::Zeroizing`.
- **FD-Leak & Symlink Defense:** `O_NOFOLLOW` + `0700`/`0600` permission checks prevent local symlink redirection; pre-exec `FD_CLOEXEC` sweep prevents detached daemons from holding caller tool pipes open; anti-squatting `st.Uid == peerUID` blocks cross-UID socket impersonation.
- **Live Fleet Isolation:** All automated suites run inside freshly generated `/tmp/sanctuary-test-*` homes with explicit `--home` / `--socket` / `--state`; `~/.archon/sanctuary`, `~/.haligward/sanctuary`, `~/.curator/session-host`, and `~/.local/bin` are never written.

## 6. Conformance Matrix & Verification Gates

| Rule IDs | Verification Target | Conformance Suite |
|---|---|---|
| `HS-RSHELL-001..003` | `sanctuary-wire` Go digest/schema vectors, `sanctuary-store` atomic/flock/`state.pending` tests | `CONF-007` |
| `HS-RSHELL-004` | UDS 26-op dispatch, `deny_unknown_fields`, `0600`/`0660` PeerCred, TLS 1.3 mTLS, `wait` 2-phase ACK | `CONF-007` |
| `HS-RSHELL-005..006` | Zero FD-leak `--detach` pipe-EOF test, nested `--detach` test, early-exit failure test, stale-socket reclaim | `CONF-007` |
| `HS-RSHELL-007..008` | >200 sequential notices soak (beating 32 & 128 ceilings), async WakeHook retry (`stale_session`), repeatable event reminder, native PTY `stop` | `CONF-007` |
| `HS-RSHELL-009..010` | Live bidirectional Go<->Rust CLI/daemon & `state.json` interop (`[backend=live]`), Go vs Rust benchmark table | `CONF-007` |

- **Mandatory Gates:** `rust-test --remote work-mac lint`, `test`, `prop`, `security`, `proof`; live `/tmp` Go<->Rust interop suite; `axiloom validate --strict` (`0/0`); `make spec-sync`.
