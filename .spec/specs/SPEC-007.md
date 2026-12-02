# SPEC-007: Post-Reboot WakeHook Resilience (Bounded Backoff Retry) and Sanctuary Doctor (HS-RES-001..005)

<!-- axiloom-spec-sync: key=SPEC-007 type=spec state=accepted rev_no=2 rev_id=rev_4aqw3fdh4kuglpz4cwnwi2mgmm -->

> **Key:** `SPEC-007` · **Type:** `spec` · **State:** `accepted` · **Support:** `supported` · **Revision:** `r2` (`rev_4aqw3fdh4kuglpz4cwnwi2mgmm`)
> **Grounded On:** [AXIOM-001](./AXIOM-001.md)

## 1. Abstract, Scope & Non-Goals
Governs post-reboot WakeHook delivery resilience and diagnostic auditing in `haligward-sanctuary` (CTO RETR-014).

Scope:
- Bounded backoff retry on transient target IPC transport errors in `Host.FireWakeHooks` (`internal/sessionhost/wakehooks.go`) preserving instant non-blocking shutdown on caller or host context cancellation.
- `haligward-sanctuary doctor` (`internal/sessionhost/doctor.go`, `internal/sanctuarycli/doctor.go`) auditing active `host.sock` liveness, WakeHook target reachability/delivery errors, corrupt state files, and broken symlinks across session directories.
- Public-by-default hygiene hardening (`.axiloom.json` gitignored, portable `axiloom` lookup in `internal/goal/proctree.go`).

Non-Goals:
- Infinite retry loops or retrying non-transient semantic refusals (`access_locked`, `invalid_request`, `frozen`).

## 2. Terminology & Numbered Rule Inventory
Keywords MUST, MUST NOT, REQUIRED, SHALL, SHOULD, MAY follow RFC 2119 / RFC 8174.
- `HS-RES-001` (decided): Bounded Transient Retry — `FireWakeHooks` MUST retry `target_execution` deliveries on transient transport errors (`host_unavailable`, `ECONNREFUSED`, `ENOENT`, `EOF`, `host_request_unknown`, `host_response_unknown`, `epoch_mismatch`) using bounded exponential backoff (default `[250ms, 500ms, 1s, 2s, 4s]`, max 6 attempts).
- `HS-RES-002` (decided): Non-Blocking Shutdown & Isolation — Retry waits MUST cancel immediately on caller `ctx.Done()` or host `h.ctx.Done()`, MUST respect caller deadlines without starving sibling hooks (concurrent per-hook dispatch), and MUST NOT retry non-transient codes such as `access_locked`.
- `HS-RES-003` (decided): Recovery & Failure Observability — Retry recovery MUST clear `WakeHook.LastDeliveryError` and emit a recovery diagnostic; exhausted retries MUST record the concrete transport error and attempt count on `WakeHook.LastDeliveryError`.
- `HS-RES-004` (decided): Sanctuary Doctor Audit Surface — `haligward-sanctuary doctor [--home] [--execution] [--active-only] [--json] [--strict] [--timeout]` MUST audit `host.sock` liveness (`corrupt_state_json`, `host_unhealthy_status`, `host_dead_runner_alive`, `stale_host_socket`), `WakeHooks` (`wakehook_missing_target`, `wakehook_target_unreachable`, `wakehook_delivery_error`), and broken symlinks (`broken_symlink`, bounded non-following walk avoiding cycles).
- `HS-RES-005` (decided): Deterministic Exit Contract — `doctor` MUST exit `0` when `error_count == 0` (and `warn_count == 0` under `--strict`), `1` when findings violate the gate, and `2` on invalid flags.

## 3. State Machine, Three-Valued Verdict Semantics & Data Model
- **Admit**: Healthy sessions or transient target recovery within backoff -> exit `0` / empty `LastDeliveryError`.
- **Refuse**: Non-transient target rejection -> single attempt, record exact code; `doctor` errors (or warnings with `--strict`) -> exit `1`.
- **Close**: Context cancellation during retry aborts immediately without blocking host shutdown.

## 4. Wire / CLI / Config / Registry Contract
- CLI: `haligward-sanctuary doctor [--home <dir>] [--execution <id>] [--active-only] [--json] [--strict] [--timeout <dur>]`.
- JSON: `DoctorReport` (`home_dir`, `checked_at`, `sessions_total`, `active_sessions`, `healthy`, `error_count`, `warn_count`, `findings[]`, `sessions[]`).

## 5. Honest Threat Model, Security & Access Control Invariants
- Never follow directory symlinks during broken-symlink scans (prevents infinite cycles and escaping session directories).
- Never commit `.axiloom.json`, credentials, personal paths, or external employer/client names to public repositories.

## 6. Conformance Matrix, Vector Suites & Mutation/Race Gates
- Verified via `internal/sessionhost/wakehooks_test.go` and `internal/sessionhost/doctor_test.go` under `go test -race -count=1 ./...` on `work-mac`, cross-host binary SHA-256 parity, and live `doctor` execution.
- Maturity: `live-verified`.
