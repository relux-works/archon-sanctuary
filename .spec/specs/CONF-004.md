<!-- axiloom-spec-sync: key=CONF-004 type=conformance state=accepted rev_no=2 rev_id=rev_umdhbqwjn6uwrbh65s2pugp3xa -->

> **Key:** `CONF-004` · **Type:** `conformance` · **State:** `accepted` · **Support:** `supported` · **Revision:** `r2` (`rev_umdhbqwjn6uwrbh65s2pugp3xa`)
> **Grounded On:** [SPEC-008](./SPEC-008.md)

# CONF-004: Cross-UID 0660 Socket ACL, LOCAL_PEERCRED & MaxRecords Compaction Conformance Suite (SPEC-008)

- **Governing SPEC:** `SPEC-008` (`HS-IPC-001..008`), `REG-001`
- **Vector Paths (`props.vector_path`):** `internal/localipc/acl_test.go,internal/localipc/identity_darwin_test.go,internal/localipc/identity_linux_test.go,internal/sessionhost/host_test.go`
- **Runner Tool (`props.runner_tool`):** `TOOL-003` (`go test -race -count=1 ./internal/localipc/... ./internal/sessionhost/...`)

## Positive & Negative Test Vectors
1. **0660 ACL & Kernel Peer Auth:** Verify `socket_group_required` when 0660 lacks group, world-bit rejection (`socket_directory_not_private`), same-UID + group-member admission, non-member refusal (`peer_refused`), and client `st.Uid == peerUID` anti-squatting (`host_peer_refused`).
2. **`MaxRecords` Compaction:** Verify 32 queued notices refuse #33 with `queue_capacity_exceeded` (`TestQueueFenceAndCapacity`), while 42 lifetime applied notices compact cleanly with contiguous monotonic sequences (`11..42`) and reload cleanly across restart (`TestAppliedRecordsCompactBeyondMaxRecords`).
