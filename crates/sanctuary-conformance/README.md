# Executable conformance and benchmarks

`sanctuary-conformance` executes all 18 CONF-006 FSM vectors directly against
`sanctuary-core`, and CONF-007 wire/store checks against their real libraries.
Live process vectors run only when executable binaries are supplied. Missing
backends print `SKIP [backend=mock]`, never a passing mock result. Every `VECTOR`
and `SUMMARY` line carries an explicit backend tag. Here `live` means the actual
implementation: core/wire/store library calls, or real subprocess/socket tests.

```sh
cargo run --locked -p sanctuary-conformance -- --suite all
SANCTUARY_REQUIRE_LIVE=1 cargo run --locked -p sanctuary-conformance -- \
  --suite shell --go-bin /tmp/stage/go-sanctuary \
  --rust-bin /tmp/stage/haligward-sanctuary --bench
```

`--suite` accepts `core`, `shell`, or `all` (default). Vector paths resolve in
this order: `--vectors-dir`, `SANCTUARY_VECTORS_DIR`, runtime
`CARGO_MANIFEST_DIR`, compiled manifest directory. Manifest directories resolve
to the workspace's `docs/conformance`; explicit vector directories are used as
supplied. The harness refuses missing/duplicate/unknown vector IDs and compares
every expected core result field, including refusal codes.

| Vector | Executed assertions |
|---|---|
| SHELL-V01 | Go-oracle SHA-256 values, HTML/Unicode escaping, state schema, nil slices and zero time |
| SHELL-V02 | Durable reopen, failed-write preservation, pending marker, exclusive flock, 0700/0600 modes |
| SHELL-V03 | Unknown top-level/nested fields, oversized frames, unknown op, stale epoch, zero mutation |
| SHELL-V04 | Blocking wait, concurrent status, normal/urgent delivery, retention until ACK, unacked disconnect, timeout exit |
| SHELL-V05 | Negotiated TLS 1.3, Ed25519 signature, authorized/unauthorized/anonymous client certificates, TLS 1.2 refusal, CLI TLS status |
| SHELL-V06 | Inheritable pipe fd >=3 EOF while host lives, real nested detach from a host hook with piped plan, early-child-exit refusal |
| SHELL-V07 | Live-lock `--fresh` refusal, stale host/runner socket recovery, retained records/goals/hooks/reminders, increasing epoch |
| SHELL-V08 | 205 contiguous applied notices, runner writes beyond 128, bounded compaction, reminder coalescing without renumbering |
| SHELL-V09 | Controlled stale_session retry, failure retention/error observability, responsive status/goal.status, repeatable event reminders, native PTY child/host stop |
| SHELL-V10 | Go daemon/Rust CLI and Rust daemon/Go CLI command matrices, wait/ACK both ways, state handoff/reopen both ways |

Each process fixture gets an empty environment, explicit home/socket/state and
workspace paths inside a fresh `/tmp` tempdir, private files, bounded I/O, and
owned-child cleanup. A controlled UDS target in V09 injects the transient refusal
against the real source daemon. No test consults or signals operator sessions.
The full live integration test is ignored by default and requires
`SANCTUARY_GO_BIN` and `SANCTUARY_RUST_BIN` when explicitly enabled.

`--bench` requires both binaries. The Markdown table reports file sizes, median
cold-process `guide` and `features list` latency over 10 invocations, nearest-rank
p50/p99 UDS `status` latency over 100 connections, and host-only RSS via `ps`.
Timings include process launch and output capture; subprocess completion polling
has a 200 µs interval. The suite does not install or replace either binary.

The transport functions in the CLI worktree are stubs. Live vectors and the
benchmark must be run on the merged transport implementation; compiling the
fixtures is not evidence that those live vectors passed.
