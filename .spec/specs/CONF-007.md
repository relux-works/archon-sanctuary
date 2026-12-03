<!-- axiloom-spec-sync: key=CONF-007 type=conformance state=accepted rev_no=1 rev_id=rev_3zmkp4p3qvopau5coebflw2oqm -->

> **Key:** `CONF-007` · **Type:** `conformance` · **State:** `accepted` · **Support:** `supported` · **Revision:** `r1` (`rev_3zmkp4p3qvopau5coebflw2oqm`)
> **Grounded On:** [SPEC-011](./SPEC-011.md)

# CONF-007: Thin Rust Shell, Atomic Persistence, UDS/TLS 1.3 Wire Parity, Zero FD-Leak `--detach` & Bidirectional Go<->Rust Interop Suite (SPEC-011)

- **Governing SPEC:** `SPEC-011`
- **Vector Path (`props.vector_path`):** `docs/conformance/CONF-007-rust-shell-interop.json`
- **Runner Tool (`props.runner_tool`):** `TOOL-005` (`crates/sanctuary-conformance` + `rust-test --remote work-mac`)

## Executable Conformance & Interop Vectors (`SHELL-V01`..`SHELL-V10`)
1. **Go-Exact Wire & Notice Digest Parity (`SHELL-V01`):** Verifies `sanctuary-wire` SHA-256 `digest_notice_mode` matches Go `digestNoticeMode` byte-for-byte across synthetic (with `<`, `>`, `&` HTML escaping) and `work-reference` payloads, plus `state.json` round-trips including PascalCase `Protocol` fields and `"0001-01-01T00:00:00Z"` timestamps.
2. **Atomic Durable Store (`SHELL-V02`):** Verifies `0700` dir enforcement (`state_directory_not_private`), `0600` `flock` (`host_already_active`), and fail-closed `state.pending` detection (`state_update_unknown`).
3. **26-Op UDS & TLS 1.3 mTLS (`SHELL-V03`..`SHELL-V05`):** Verifies `deny_unknown_fields` (`invalid_frame`), `> 64 KiB` rejection (`frame_too_large`), stale epoch (`stale_session`), Tier-1 `wait` 2-phase ACK without starving concurrent RPCs, `0600`/`0660` PeerCred ACL, and TLS 1.3 mutual Ed25519 `authorized_keys` admit/reject.
4. **Zero FD-Leak `--detach` & Stale Socket Reclaim (`SHELL-V06`..`SHELL-V07`):** Verifies pipe write-end FDs `>= 3` receive immediate EOF on `start --detach`, nested `start --detach` succeeds without hanging, early-exit child returns non-zero `daemon_start_failed`, stale sockets reclaim safely while preserving `GoalChain`/`WakeHooks`/`Reminders`, and `--fresh` refuses when a live `host.lock` is held.
5. **Unbounded Seq Soak & Scar Elimination (`SHELL-V08`..`SHELL-V09`):** Runs `> 200` sequential notices past legacy `32`/`128` ceilings, coalesces reminders without sequence corruption, retries WakeHooks asynchronously on `stale_session`, preserves repeatable event reminders, and cleanly stops native PTY sessions.
6. **Live Bidirectional Go<->Rust Interop (`SHELL-V10`):** Executes live `/tmp`-isolated Go daemon <-> Rust CLI, Rust daemon <-> Go CLI, and cross-engine `state.json` restart parity with mandatory `[backend=live]` tags and `SANCTUARY_REQUIRE_LIVE=1`.
