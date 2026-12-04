# Haligward Sanctuary (`haligward-sanctuary`)

Haligward Sanctuary is the session host formerly named Archon Sanctuary. The
canonical command is `haligward-sanctuary`; `archon-sanctuary`,
`curator-session-host` and `swarma-session-host` build the same CLI. Environment
variables resolve as `HALIGWARD_*`, `ARCHON_*`, then `CURATOR_*`, and an existing
`~/.archon/sanctuary` home stays in use until `~/.haligward/sanctuary` exists.
See the [operating skill](agents/skills/haligward-sanctuary/SKILL.md).

A small, pluggable host for agent sessions on macOS. The host manages input
intent, receipts and controller ownership; a separate runner owns one child
process and its stdio transport. Agent environments belong in adapters. Vendor,
model and reasoning selections are opaque strings, with no model catalog in
host core.

**Current scope: M2 Codex protocol prototype and M3-S synthetic admission.**

A [private T4 composition and tagged Linux executable](docs/t4-private-runtime.md)
now run retained T1 creation, T2 handoff and notification-manager cleanup with
explicit injected dependencies. Its runnable target uses inert Source/Core/native
fakes and does not select production caller authority, Source activation or
Host restart adoption.
A separate `curator-host-notification/1` codec validates bounded notification
requests and correlated responses. Private Host-core primitives persist matching
notification intents and exact retry correlation in state version 4, with count,
byte and input gates. Persisted correlation grants no attachment authority;
replacement keeps delivery fenced pending explicit renewed admission. These
primitives feed a private service over one supplied Unix stream. It serializes
strict frames, requires an explicit 1..60000ms call budget, closes on loss and
rejects a second attachment in the same Host lifecycle. Idle waiting consumes
no call budget; expiry or a lost response retains any accepted intent as an
unresolved obligation. A call that expires while waiting for Host admission
cannot begin a new intent. Persistence admitted before expiry may still finish
with an unresolved reply. The service has no public activation or CLI caller.
The optional [manager/broker seam](docs/notification-lifecycle.md) retains one
actual Host across requests under an explicit finite lifetime. It independently
reads the configured member record and selected Core workflow/profile, checks
launch/resume input against the published schema, and rechecks file identity,
revision, physical workspace and complete fragment digest before activation.
A configured broker prepares its actual provider before the Host claims one
socketpair; its live enrollment callback must match the full binding before
service installation. Missing broker or failed admission refuses.
The public Go entry is `manager.Open`; resource-only construction supplies no
ordinary launch/resume admission and therefore cannot activate a broker. That
admission must come from the actual selected manager handler. This is a composition API, with no new
listener or manager wire endpoint. The optional provider adapter, selected
manager wire-handler docking, designated provider child transfer and productive
native notification use still require integration and qualification.
Private ordinary-method preparation now connects complete published requests
to retained pre-child member records, a configured Launcher file/digest and
the closed environment baseline. Its consumed plan is copied data; it starts
no child and grants no production admission. Executable drift and duplicate
attempts refuse. The bounded diagnostic sink retains fixed labels only and
never infers execution phase from stderr or an exit code. The runner now owns
an optional separate stderr collector with that fixed classifier, including
joined cleanup and observations of its actual child PID, Wait and stderr EOF.
The ordinary operation can derive its fixed runner configuration once; that
data still grants no execution authority. Productive ordinary execution, native
initialization and controller ownership transfer remain integration and
qualification work.

A private [attachment lifecycle](docs/notification-lifecycle.md) now claims one
preparation per Host, freezes actual Host identity before endpoint transfer, and
serializes service installation against terminal loss. It requires admitted
manager and live broker checks. The [selected manager handler](docs/selected-manager-handler.md)
now retains ordinary admission and durable operation correlation around the
continuing manager, with an executable plugin transport and inert acceptance
adapters. No productive ordinary owner or provider default is installed.
Broker enrollment, designated child transfer and live notification delivery
remain unqualified.
The host-private part of the [debug attach contract](docs/debug-attach-contract.md)
is implemented behind unexported seams only: immutable admission, registered
manager/owner grants with independent rights, one viewer slot, a bounded
volatile tail, a private 4 MiB journal with receipts and recovery, terminal
facts that block automatic notices until explicit disposition, inert effect
admission, retirement purge and real inert-child descriptor controls. See the
[readiness note](docs/debug-attach-readiness.md); launcher schema, native
text/answer effects, alarm sinks and rollout remain separate units.
A bounded Codex 0.167.0 app-server
adapter supports synthetic no-tool notices and retained-session host replacement.
An explicit [work-reference mode](docs/work-reference.md) submits an admitted
task reference to the workspace workflow. Its source fixtures do not establish
live tool execution, effective app-server permissions or descendant cleanup.
Two synthetic adapters still exercise the same core using JSON and line protocols.
Claude/Muse have interface fixtures only. This is a fresh implementation; it does
not extract or reuse the board session daemon.

The runnable prototype covers bounded input and output, private Unix sockets,
controller epochs, durable queued/unknown/applied receipts, exact retry,
changed-intent conflict, fixture input eligibility, a latched security stop,
owned-child stop and host replacement. See the
[M1 fixture contract](docs/prototype-m1.md) and the
[M2 protocol contract and limitations](docs/prototype-m2.md), and the
[M3-S admission contract](docs/prototype-m3-synthetic.md).

The runner captures its original child's exact kernel birth before starting its
reaper on Darwin with cgo. Failed capture is retained without retry or another
spawn, and does not disable legacy controller operations. Explicit owned,
reaped and wait-unknown states keep inconsistent wait results from retaining
owned-child authority. A separate read-only [identify exchange](docs/runner-identify.md)
offers that original ownership snapshot on Darwin with cgo, using strict
one-shot frames, same-socket peer PID/UID checks and bounded try-locks.
Its unexported qualification client has no command caller. External verifier
integration and hosted-admission qualification remain pending; ownership does
not establish current liveness.

Runner control protocol 4 uses a fixed 69,633-byte retained output backlog and
4096-byte reads with absolute offsets. Successful durable checkpoint acknowledgements
free complete-frame bytes; partial bodies remain replayable. Full backlog applies
pipe backpressure, so cumulative output can exceed the bound without truncation.
See the [output custody contract](docs/prototype-m2.md).

The runner also offers opt-in `--stop-signal term` for cooperative stop of its
original child, with bounded grace/reap/drain phases and retained uncertainty.
The default `none` retains EOF-driven stop. Both receipts concern only the
direct child; [work-reference deployment](docs/work-reference.md) still requires
qualification of the actual wrapper and native cleanup route.

The next slices qualify hosted launch through Curator and the launcher, followed
by Claude Code, Muse and Linux. Hosted launch integration needs
the jointly accepted model-configuration and plan/process-proof contracts. The
fixture protocol is not a replacement for the launcher's closed plugin schema,
home leases or current admission requirements.

## Build and verify

Go 1.25.5 and Python 3 are required. The macOS process observer and race
checks also use cgo and the Apple C toolchain (Xcode Command Line Tools).
Without Darwin/cgo, the process observer explicitly reports unsupported.
Run from the repository root on macOS:

```sh
mkdir -p .temp/prototype/bin .temp/prototype/evidence
GOTOOLCHAIN=local GOWORK=off go build -p 1 -o .temp/prototype/bin/ ./cmd/...
GOMAXPROCS=2 GOTOOLCHAIN=local GOWORK=off go vet -p 1 ./...
GOMAXPROCS=2 GOTOOLCHAIN=local GOWORK=off go test -p 1 -race -count=1 ./...
python3 .scripts/prototype-smoke.py \
  --bin-dir .temp/prototype/bin --report-dir .temp/prototype/evidence
```

The smoke starts only its own synthetic processes, records their PIDs, kills
one owned host per protocol, reconnects a new host to the same runner/child,
checks retry and stale-epoch rejection, and confirms owned-child exit. Both
protocol lanes run even if one fails. The Go process tests also interrupt the
host at dispatch and acknowledgement barriers and verify that uncertainty cannot
replay. Reports and bounded fixture logs go under
`.temp/prototype/evidence/`; temporary private socket/state directories under
`/tmp/session-smoke-*` are removed after the run. No credentials, profiles,
accounts or shared services are accessed.

### Verified protocol core (Rust + Lean 4)

`crates/sanctuary-core` is the `#![no_std]`, `#![forbid(unsafe_code)]`,
zero-dependency session-host state machine defined by
[SPEC-010](docs/spec/SPEC-010.md): mailbox sequence and applied-record
compaction, fence and delivery admission, input-state and security/locked
latches, goal chains and True Quiescence, wake hooks, reminders, and
freeze/unfreeze. `crates/sanctuary-core-tests` holds its unit tests, proptest
FSM invariants and the executable [CONF-006](docs/conformance/CONF-006-core-fsm.json)
vector runner. The crate is extracted with Charon + Aeneas
(`--no-default-features`) into `lean/SanctuaryCore/SanctuaryCore.lean`;
`lean/SanctuaryCore/Proofs.lean` proves the ten `HS-THM-001`..`HS-THM-010`
theorems and `lean/SanctuaryCore/CheckAxioms.lean` fails the build unless they
use only `propext`, `Classical.choice` and `Quot.sound`.

### Rust transport shell (`sanctuary-transport`)

`crates/sanctuary-transport` is the async host runtime defined by
[SPEC-011](docs/spec/SPEC-011.md). It provides:

- the `host.sock` control server: 64 KiB NDJSON frames, strict request
  decoding, the closed 26-op dispatch, a 32-slot RPC semaphore, two-phase
  `wait` and `attach`, `0600`/`0660` peer ACLs, and optional TLS 1.3 mutual
  Ed25519 transport in `remote` access mode;
- the in-process or child runner, with monotonic `u64` write sequences and a
  256-receipt window;
- the native PTY and `tmux` backends;
- WakeHooks, reminders, goal chains, freeze/unfreeze and Auto-Unstuck. Every
  state transition branches on a `sanctuary-core` verdict and is persisted
  through `sanctuary-store`;
- `--detach` daemonization with no file-descriptor leaks, `list`, `doctor`,
  `up` and `runtime-provider/v1` delegation.

Its integration tests (`crates/sanctuary-transport/tests/`) run only inside
fresh `/tmp/sanctuary-test-*` homes. They drive real hosts in-process or
through the test-only `sanctuary-transport-fixture` binary, which is never
shipped.

Heavy Rust and Lean builds run on a remote build host through `rust-test`
(`rust-testing.toml`); replace `HOST` with the configured remote:

```sh
rust-test --remote HOST lint    # cargo clippy --workspace --all-targets -D warnings
rust-test --remote HOST test    # cargo nextest run --workspace + doctests
rust-test --remote HOST prop    # cargo test --workspace (proptest invariants)
rust-test --remote HOST proof   # lake build + axiom gate in lean/
rust-test --remote HOST security  # cargo audit + cargo deny check
scripts/verify-lean.sh          # on the build host: re-extract, hygiene grep, lake build
```

`scripts/verify-lean.sh` regenerates `lean/SanctuaryCore/SanctuaryCore.lean`;
a clean tree must show no diff afterwards. It needs the pinned
`nightly-2026-11-25` toolchain, Charon, Aeneas and elan (Lean 4.36.0).

## Tools

| Tool | Purpose and entry point | Outputs |
| --- | --- | --- |
| Go 1.25.5 | `go build -p 1 -o .temp/prototype/bin/ ./cmd/...`; `go vet -p 1 ./...`; `go test -p 1 -race -count=1 ./...` | Binaries in `.temp/prototype/bin/`; test results on stdout |
| gofmt | `gofmt -l cmd internal` | Paths requiring formatting on stdout |
| Python 3 | `python3 .scripts/prototype-smoke.py --bin-dir .temp/prototype/bin --report-dir .temp/prototype/evidence` | Per-lane reports and fixture logs in the explicit report directory |
| swarma-session-runner | `.temp/prototype/bin/swarma-session-runner -socket PATH -execution ID -io-timeout 1s -stop-signal none < plan.json`; opt-in `-stop-signal term` | Own child/stdin/stdout and a private control socket; bounded direct-child metadata on stdout |
| swarma-session-host | `.temp/prototype/bin/swarma-session-host serve ...`; `request -socket PATH -timeout 2s < request.json` | Private state snapshots and bounded JSON responses; [fixture flags](docs/prototype-m1.md#commands), [opt-in work-reference flags](docs/work-reference.md) |
| session-fixture | `.temp/prototype/bin/session-fixture -protocol json` or `-protocol line` | Synthetic acknowledgements on stdout |
| Codex 0.167.0 app-server | Through an admitted launch plan: `app-server --listen stdio://`; [host adapter flags](docs/prototype-m2.md#commands-and-verification) | Native stdio consumed in memory; bounded metadata/checkpoints in the private host state directory |
| Curator | `curator run codex_cli --native --profile PROFILE --model MODEL --effort EFFORT --permissions native -- app-server --listen stdio://` for an admitted disposable protocol test | Profile-managed environment and credential custody; no credential values or native transcripts in host artifacts |
| macOS process identity | `CGO_ENABLED=1 GOTOOLCHAIN=local go test -run TestOwnedKernelIdentity ./internal/admission` | Test output; reads only the owned test process in this check; no persisted native process inventory |
| macOS child birth | `CGO_ENABLED=1 GOTOOLCHAIN=local go test -run 'TestOriginal|TestChildWait|TestChildReap|TestChildClosed' ./internal/runner` | Owned-child lifecycle and kernel controls on stdout; no native session |
| Output consumption fixtures | `CGO_ENABLED=1 GOMAXPROCS=2 GOTOOLCHAIN=local GOWORK=off go test -p 1 -race -count=1 -run 'TestConsume|TestProtocolConsume' ./internal/runner ./internal/sessionhost` | Inert child backpressure, absolute offsets, durable consumption, reply-loss and replacement evidence on stdout |
| Notification codec fixtures | `CGO_ENABLED=1 GOMAXPROCS=2 GOTOOLCHAIN=local GOWORK=off go test -p 1 -race -count=1 -run '^TestNotification' ./internal/sessionhost` | Closed wire, bounded framing, correlation and rejection controls on stdout; no native execution |
| Notification stream fixtures | `CGO_ENABLED=1 GOMAXPROCS=2 GOTOOLCHAIN=local GOWORK=off go test -p 1 -race -count=1 -run '^TestNotificationStream' ./internal/sessionhost` | Owned inert Unix socketpairs: serial calls, idle versus call expiry, framing rejection, retained intent and single-attachment controls; no enrollment or native runtime |
| Inert broker docking fixture | `CGO_ENABLED=1 GOMAXPROCS=2 GOTOOLCHAIN=local GOWORK=off go test -p 1 -race -count=1 -run '^TestSourceNotificationDock' ./internal/sessionhost`; [compiled helper interface](docs/notification-docking-fixture.md) | Host-only setup, acceptance/retry, refusal and cleanup checks; external client docking requires its separately supplied fixture |
| Manager/broker fixtures | `GOMAXPROCS=2 GOWORK=off go test -p 1 -race -count=1 -run '^TestManager|^TestPublicManager' ./internal/sessionhost ./manager` | Owned inert Core subprocess and broker fixtures; correlation, refusal, callback ordering and finite cleanup; no live provider/native call |
| Debug-attach host fixtures | `CGO_ENABLED=1 GOMAXPROCS=2 GOTOOLCHAIN=local GOWORK=off go test -p 1 -race -count=1 -run 'Skeleton$|^TestAttach|^TestGrant|^TestJournal|^TestTerminal|^TestClaimVsNotice|^TestRetry|^TestRevoke|^TestNativeAnswer|^TestText|^TestRetirement|^TestExportAndSink|^TestDisabledExecution|^TestDetachLeaves|^TestLeaseYield|^TestOrdinaryStatus|^TestReceiptKey' ./internal/sessionhost`; [readiness note](docs/debug-attach-readiness.md) | Private grants/rights, bounded tail and journal, terminal facts, inert effect receipts, recovery, retirement and real inert-child argv/env/FD controls on stdout; no launcher, native text route or alarm sink |
| Cooperative stop fixtures | `CGO_ENABLED=1 GOMAXPROCS=2 GOTOOLCHAIN=local GOWORK=off go test -p 1 -race -count=1 -run 'TestCooperativeStop|TestOriginalChildSignalGuards|TestForcedStopAndReapedHandle' ./internal/runner` | Inert owned-child TERM, legacy EOF, retry, cutoff and signal-guard evidence on stdout; no native cleanup claim |
| Runner identify qualification | `CGO_ENABLED=1 GOTOOLCHAIN=local go test -p 1 -run 'TestIdentify|TestPeerIdentity' ./internal/runner ./internal/localipc` | Strict wire, owned sockets, lifecycle/non-effect and post-reply ordering fixtures on stdout; external readers remain unqualified |
| macOS ps | `/bin/ps -p PID -o stat=` in `TestOwnedKernelChildLifecycle` | Non-reaping state observation of the explicitly owned child; no process discovery |
| Rust (Edition 2024) / cargo | `rust-test --remote HOST lint\|test\|prop` (see `rust-testing.toml`) | Clippy, nextest, doctest and proptest verdicts as JSON/compact reports; build output in the host's cargo target directory |
| Charon + Aeneas | `scripts/verify-lean.sh` (`charon cargo --preset=aeneas -- --no-default-features`; `aeneas -backend lean`) | `lean/sanctuary_core.llbc` (ignored) and the generated `lean/SanctuaryCore/SanctuaryCore.lean` |
| Lean 4.36.0 / lake | `rust-test --remote HOST proof`; `cd lean && lake build` | Kernel-checked theorems and the `CheckAxioms` gate verdict; build output in `lean/.lake/` (ignored) |
| Git | `git rev-parse HEAD`; `git log --show-signature -1` | Revision and signature evidence on stdout |
| Historical SH1 tools | See [archived extraction tooling](docs/sh1-gate.md) | Historical fixture/gate reports; not a prototype dependency or acceptance proof |

Prototype verification uses module-wide `go vet` and `go test` with no private
source checkout. Historical SH1 extraction results do not establish prototype
acceptance. Outstanding integration and repository-owner actions are in
[UNRESOLVED_QUESTIONS.md](UNRESOLVED_QUESTIONS.md).

## Project tracking (Axiloom)

Specifications (`AXIOM`, `SPEC`), approved tooling (`CAT`, `TECH`, `TOOL`, `SVC`),
and delivery work (`STORY`, `CHG`, `BUG`) are tracked in Axiloom via
[`.axiloom.json`](.axiloom.json) (`session-host`, `proj_pg3qxlk52nvedglyx4mlqix3di`).
Legacy in-repo `.task-board/` state is retired. Run `axiloom guide --with-status`
and `axiloom validate --strict` before landing changes.

[Module CI](.github/workflows/module.yml) runs Go 1.25.5 module vet and race
tests on GitHub-hosted macOS (`macos-latest`) and Linux (`ubuntu-24.04`), using
only this public repository. Each check records load and waits at most 120s to
start below 20; cgo is explicit.
Both checks are attempted even if one fails or cannot start. Historical extraction workflows are retired.
The [check result contract](tools/ci/README.md) distinguishes unavailable checks
from observed product exits; admission exhaustion remains non-green.

## Design history and license

[spec/session-host.md](spec/session-host.md) distinguishes the current prototype
from the superseded extraction design. Existing [diagrams](diagrams/README.md)
and [hosted-launch notes](docs/inputs/hosted-launch-contract-r6.md) remain design
history; they do not establish implemented capabilities.

Apache License 2.0 — see [LICENSE](LICENSE) and [NOTICE](NOTICE).
