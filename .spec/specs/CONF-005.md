<!-- axiloom-spec-sync: key=CONF-005 type=conformance state=accepted rev_no=1 rev_id=rev_coqj3f42gcema25zddnuuiijau -->

> **Key:** `CONF-005` · **Type:** `conformance` · **State:** `accepted` · **Support:** `supported` · **Revision:** `r1` (`rev_coqj3f42gcema25zddnuuiijau`)
> **Grounded On:** [SPEC-009](./SPEC-009.md)

# CONF-005: SessionHost CLI/UDS Wire Contract & Abstract RuntimeProvider Replaceability Suite (SPEC-009)

- **Governing SPEC:** `SPEC-009` (`HS-WIRE-001..009`), `REG-001`
- **Vector Paths (`props.vector_path`):** `internal/sessionhost/server_test.go,internal/sessionhost/up_test.go,internal/sessionhost/doctor_test.go,internal/sessionhost/runtime_provider_test.go`
- **Runner Tool (`props.runner_tool`):** `TOOL-002` (`go test -race -count=1 ./internal/sessionhost/... ./internal/sanctuarycli/...`)

## Positive & Negative Test Vectors
1. **26-Op UDS Wire Contract:** Verify strict `DisallowUnknownFields`, 64 KiB frame bound, epoch guard (`stale_session`), `unsupported_operation`, and non-starving `wait`/`attach` slot release.
2. **Zero Go-Module Coupling & Mock Provider (`figantheon`):** Verify `up`, `doctor`, and protocol driver invocation work identically against mock `figantheon` binary implementing `runtime-provider/v1` and fail closed (`runtime_provider_unavailable`/`runtime_provider_failed`) when missing or malformed.
