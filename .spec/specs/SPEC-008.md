<!-- axiloom-spec-sync: key=SPEC-008 type=spec state=accepted rev_no=1 rev_id=rev_re7dvnd7t7n2o3fqjt5cdlymcu -->

> **Key:** `SPEC-008` · **Type:** `spec` · **State:** `accepted` · **Support:** `supported` · **Revision:** `r1` (`rev_re7dvnd7t7n2o3fqjt5cdlymcu`)
> **Grounded On:** [SPEC-001](./SPEC-001.md)
> **Supports:** [CONF-004](./CONF-004.md), [REG-001](./REG-001.md)

# SPEC-008: Cross-UID 0660 Group Socket ACL, Kernel LOCAL_PEERCRED Verification & MaxRecords Applied-Record Compaction

## 1. Abstract, Scope & Non-Goals
This specification defines two production hardening contracts for multi-UID OS-isolated agent fleets: (1) opt-in cross-UID Unix domain socket ACLs (`0660`, shared group e.g. `haligward-ipc`, `/opt/haligward/run/<execution>/host.sock`) backed by kernel `LOCAL_PEERCRED` (Darwin) / `SO_PEERCRED` (Linux) mutual authentication (`internal/localipc`); and (2) monotonic `MaxRecords` applied-record compaction (`internal/sessionhost/host.go`, `store.go`) preventing long-lived supervised sessions from exhausting their 32-record ring after 32 lifetime delivered notices.

The key words `MUST`, `MUST NOT`, `REQUIRED`, `SHALL`, `SHOULD`, and `MAY` are to be interpreted as described in RFC 2119 and RFC 8174.

**Non-Goals & Out-of-Scope Boundaries:** Creating OS users, managing `haligward-ipc` group membership, and provisioning `/opt/haligward/seats/<seat>` belong to an out-of-scope seat provider (e.g., `haligward-seat`). Sanctuary enforces strictly socket permissions, kernel peer credentials, and state-journal invariants.

## 2. Terminology & Numbered Rule Inventory
- `HS-IPC-001` (`decided`): **Default Private Mode (`0600`):** Without explicit opt-in group ACL, `localipc.Listen` MUST bind mode `0600` inside a `0700` directory and accept ONLY connections where kernel `peerUID == hostUID`.
- `HS-IPC-002` (`decided`): **Opt-In Cross-UID Group Mode (`0660`):** Setting socket mode `0660` MUST require a non-empty valid `SocketGroup` (`socket_group_required` / `unknown_socket_group:<name>`), MUST forbid world permission bits (`perm & 0o007 != 0`) on BOTH socket and parent directory (`socket_directory_not_private`), and MUST set `0770` + `chgrp` on the socket directory. Any mode other than `0600` or `0660` MUST be refused (`invalid_socket_mode`).
- `HS-IPC-003` (`decided`): **Server-Side Kernel Peer Auth (`PeerAllowed`):** On Darwin (`SYS_GETSOCKOPT(fd, SOL_LOCAL=0, LOCAL_PEERCRED=1)` validating `Version == 0` and `0 <= GroupsN <= 16`) and Linux (`SO_PEERCRED`), a cross-UID peer MUST be admitted iff `acl.AllowGroup == true` AND (`acl.AllowedGID` is in `peerGIDs` OR NSS `UIDInGroup(peerUID, acl.AllowedGID)` succeeds); otherwise close immediately with `peer_refused`.
- `HS-IPC-004` (`decided`): **Client-Side Anti-Confused-Deputy Verification (`VerifyClientPeer`):** Before transmitting any RPC on a cross-UID socket, the client MUST verify: target is `ModeSocket`, `perm & 0o007 == 0 && perm & 0o060 == 0o060`, parent dir `perm & 0o007 == 0`, kernel `peerUID == stat(socket).Uid` (prevents socket squatting), AND both client and peer belong to `stat(socket).Gid`; else refuse `host_peer_refused`.
- `HS-IPC-005` (`decided`): **Socket Path Bounds:** Socket paths MUST be absolute and `<= 100` bytes (`invalid_socket_path`) to prevent silent `sun_path` truncation on macOS/Linux.
- `HS-IPC-006` (`decided`): **`MaxRecords` Applied-Record Compaction:** `MaxRecords = 32` bounds `len(state.Records)` and keeps `state.json <= 64 KiB`. On `Enqueue`, when `len(records) >= MaxRecords` and `state.Notification == nil`, Sanctuary MUST compact ONLY leading records whose `State == "applied"` (`needDrop = len(records) - MaxRecords + 1`). If `len(records) >= MaxRecords` remains (all slots occupied by `queued`/`unknown` records, or `Notification != nil`), `Enqueue` MUST fail closed with `queue_capacity_exceeded`.
- `HS-IPC-007` (`decided`): **Monotonic Contiguous Sequence Invariant:** Compaction MUST NOT reset or decrement `Record.Sequence` or `State.Sequence` (the runner rejects repeated sequence numbers). Remaining records MUST retain contiguous monotonically increasing sequences (`records[0].Sequence >= 1` and `records[i].Sequence == records[i-1].Sequence + 1` with `State.Sequence == records[len-1].Sequence`), verified strictly by `store.read()`.
- `HS-IPC-008` (`decided`): **ID-Keyed In-Flight Settlement:** After releasing `h.mu` across runner I/O during `deliver()`, the host MUST re-locate the in-flight record by `record.Notice.ID` rather than a cached slice index so concurrent compaction or urgent insertion can never corrupt an adjacent record.

## 3. State Machine, Verdict Semantics & Data Model
- **Peer Verification Verdict:** `Admit` (same-UID OR verified group member + `st.Uid == peerUID`); `Refuse` (`peer_refused`, `host_peer_refused`, `invalid_peer_identity`, `socket_directory_not_private`, `socket_group_required`).
- **Queue Compaction State:** `len < 32` -> append `Sequence++`; `len == 32 && records[0].State == "applied" && Notification == nil` -> evict leading `applied`, append `Sequence++`; `len == 32 && records[0].State != "applied"` -> refuse `queue_capacity_exceeded`.

## 4. Closed Wire / CLI / Config Contract & Deterministic Refusal Codes
- **CLI Flags:** `--socket <path>`, `--socket-group <group>`, `--socket-mode 0600|0660`, `--supervisor-socket <path>` (cross-UID WakeHook delivery).
- **Refusal Codes:** `invalid_socket_path`, `invalid_socket_mode`, `socket_group_required`, `invalid_socket_group`, `unknown_socket_group:<name>`, `socket_directory_not_private`, `peer_refused`, `host_peer_refused`, `invalid_peer_identity`, `invalid_peer_socket`, `unsupported_platform`, `queue_capacity_exceeded`, `state_corrupt`.

## 5. Honest Threat Model & Security Invariants
- **Socket Squatting / Confused Deputy:** In a group-writable `2770` directory (`/opt/haligward/run`), a rogue member of `haligward-ipc` might attempt to impersonate another seat's socket. Mitigation: `VerifyClientPeer` enforces `st.Uid == peerUID`, and per-seat subdirectories (`/opt/haligward/run/<seat>`) isolate ownership.
- **macOS 16-Group `xucred` Truncation:** macOS `LOCAL_PEERCRED` returns at most 16 supplementary groups; `PeerAllowed` and `VerifyClientPeer` fall back to OS NSS group lookup (`UIDInGroup`) so legitimate users in >16 groups are not spuriously rejected while non-members remain hard-refused.
- **Runner Sequence Replay Protection:** Keeping compacted sequences strictly monotonic preserves runner deduplication and crash-recovery guarantees without loosening `store.go` integrity checks.

## 6. Conformance Matrix & Verification Gates
| Rule IDs | Verification Target | Conformance Suite |
|---|---|---|
| `HS-IPC-001..005` | `internal/localipc/{acl,transport,identity_darwin,identity_linux}_test.go` | `CONF-004` |
| `HS-IPC-006..008` | `internal/sessionhost/host_test.go` (`TestQueueFenceAndCapacity`, `TestAppliedRecordsCompactBeyondMaxRecords`) | `CONF-004` |
- Gate: `go vet ./... && go test -race -count=1 ./internal/localipc/... ./internal/sessionhost/...`.
