# Session Host Portability

This document states how the Sanctuary session host runs as a standalone,
orchestrator-neutral `providers.session_host` executable. It covers what the
code couples to, how every brand-specific default is overridden, and how to run
the host next to any orchestrator (for example `herdr-core`) with no
`haligward` binary or configuration installed.

Every claim below was checked against the canonical Rust CLI/crates (`crates/*`).
Go compatibility packages (`internal/sessionhost`, `internal/unstuck`) preserve
wire parity (`runner_started_at`), `~/.curator/session-host` home resolution,
and PID-wraparound identity checks. Where a behaviour is a known limitation, it
is listed under [Known limitations](#known-limitations) rather than hidden.

## 1. Zero-Coupling Audit Summary

### 1.1 Cargo dependency graph

Workspace members: `sanctuary-core`, `sanctuary-core-tests`, `sanctuary-wire`,
`sanctuary-store`, `sanctuary-transport`, `sanctuary-cli`,
`sanctuary-conformance`.

- No crate depends on any `haligward*` crate. Every path dependency is another
  `sanctuary-*` workspace member; all other dependencies are third-party
  crates (`tokio`, `serde`, `nix`, `rustix`, `rustls`, ...).
- The only `haligward` string in any `Cargo.toml` is the **name of the CLI
  binary**: `crates/sanctuary-cli/Cargo.toml` declares
  `[[bin]] name = "haligward-sanctuary"`. It is a file name, not a dependency.
  See [Known limitations](#known-limitations) for how to expose a neutral name.
- The workspace forbids `unsafe` (`unsafe_code = "forbid"`) and denies
  `unwrap`, `expect` and `panic` through clippy lints.

### 1.2 Runtime dependency on `haligward` or `haligward-pantheon`

The following lifecycle commands never execute or require `haligward`,
`haligward-pantheon`, or any `haligward` configuration file:

`start`, `serve`, `status`, `list`, `doctor` (without `--check-clis`), `stop`,
`wait`, `attach`, `enqueue`, `send`, `observe`, `hold`, `release`, `goal`,
`hooks`, `reminders`, `model`, `freeze`, `unfreeze`, `switch-mode`.

The runtime provider (`runtime-provider/v1`) is an optional seam. It is touched
only by:

| Trigger | What happens | Without a provider installed |
|---|---|---|
| `up` | Plans and starts declarative seats from `sessions/*/launch.json`, launching each native seat with `<provider> up <seat> --once` (`sanctuary-transport/src/ops.rs`). | Fails with `runtime_provider_unavailable` / child exit when invoked. `up` is the only lifecycle command that needs a provider. |
| `doctor --check-clis` | Looks up the resolved provider binary on `PATH` and reports `found: true/false`. | Reports `found: false`; does not fail by itself. |
| `start`/`serve` with `--native-release` or `--codex-policy` | Installs a private provider bridge (`bootstrap.rs`: `0600` `context.json` + symlink) reading `providers.runtime_provider` from JSON config so adapters can call `driver`. | Fails with `runtime_provider_unavailable` only when one of those two flags is given. |

A plain `start --execution X --mode headless|interactive` never resolves a
provider.

### 1.3 Brand-default seams and their overrides

Every remaining brand-specific value is a default behind an override. Env keys
are listed highest precedence first, as implemented.

| Seam | Default | Override |
|---|---|---|
| Session home (`store::default_home_dir`) | `~/.haligward/sanctuary` (when nothing exists) | `--home`, then env, then directory probing; see section 2. |
| Runtime provider executable (`DEFAULT_RUNTIME_PROVIDER` in `sanctuary-transport/src/ops.rs`) | `haligward-pantheon` | `--runtime-provider <path>` > `HALIGWARD_RUNTIME_PROVIDER` > `ARCHON_RUNTIME_PROVIDER` > `CURATOR_RUNTIME_PROVIDER` (`up` and `doctor --check-clis`). The `--native-release`/`--codex-policy` driver bridge in `bootstrap.rs` additionally reads `providers.runtime_provider.executable` from JSON config. |
| Provider config file (`bootstrap.rs`, driver bridge only) | first existing of `~/.haligward/config.json`, `~/.archon/config.json`, `~/.curator/config.json` | env `HALIGWARD_CONFIG` / `ARCHON_CONFIG` / `CURATOR_CONFIG` (file), or `HALIGWARD_HOME` / `ARCHON_HOME` / `CURATOR_HOME` (directory holding `config.json`). A missing file selects the default executable name; `"enabled": false` disables the provider. |
| Shared run directory (`DEFAULT_SHARED_RUN_DIR`) | `/opt/haligward/run` | Read-only fallback when resolving an existing `host.sock` absent from the local home. Passing `--socket` or `--home` bypasses it for CLI client RPCs. Note: execution-only WakeHooks (`--notify-execution` without `--notify-socket`) and `doctor` WakeHook checks also probe `/opt/haligward/run` as read-only fallback; isolated neutral deployments should pass explicit `--notify-socket`. The host never creates `/opt/haligward/run`. |
| Self-token and execution env (`EXECUTION_ENV`, `SELF_TOKEN_ENV`) | `HALIGWARD_SESSION_*` | `ARCHON_SESSION_*` and `CURATOR_SESSION_*` are accepted; first non-blank wins in that order. `--execution` always beats the environment. |
| Detach marker | `HALIGWARD_SANCTUARY_DETACHED` | `ARCHON_` and `CURATOR_` spellings are scrubbed from the daemon environment alongside it. |
| Unstuck config | `~/.haligward/sanctuary/unstuck.toml` | `--unstuck-config`; env `HALIGWARD_UNSTUCK_CONFIG` / `ARCHON_UNSTUCK_CONFIG` / `CURATOR_UNSTUCK_CONFIG`; otherwise the first existing `unstuck.json` or `unstuck.toml` under `~/.haligward/sanctuary`, `~/.archon/sanctuary`, `~/.curator/session-host`, `~/.haligward`, `~/.archon`, or `~/.curator`. |
| Host re-exec binary for `up` | the current executable | env `HALIGWARD_SANCTUARY_BIN` (optional). |

Outbound environment given to native interactive children injects all three
`HALIGWARD_SESSION_EXECUTION`, `ARCHON_SESSION_EXECUTION`, and
`CURATOR_SESSION_EXECUTION` variables (and scrubs all three `*_DETACHED`
markers). Wake hook commands and `selection.env` emit `HALIGWARD_` and `ARCHON_`
prefixes. This is additive and requires nothing external to be installed.

### 1.4 Runtime OS dependencies

- **Linux:** Process identity verification (`doctor`, `list`, `runner_started_at`)
  reads `/proc/<pid>/stat`, `/proc/<pid>/status`, `/proc/stat`, and
  `/proc/sys/kernel/random/boot_id` directly with zero `ps` dependency and
  clock-step immunity (`linux:<boot_id>:<start_ticks>`). Descendant scans
  (headless descendant gate, `stop` session-member sweep) still invoke `/bin/ps`
  or `ps` (`procps` recommended in slim container images).
- **macOS:** Process identity verification and descendant scans invoke `/bin/ps`
  with a scrubbed environment (`LC_ALL=C`, `TZ=UTC0`), a 2 s deadline, and a
  1 MiB stdout cap. If identity verification cannot run on a live dead-host PID,
  `doctor` fails closed with `runner_identity_unverifiable` (`error`, `healthy: false`).

## 2. Neutral Home and Environment Contract

### 2.1 Session home precedence

Highest precedence first:

| # | Source | Kind |
|---|---|---|
| 1 | `--home <dir>` | flag (every command that takes `--home`) |
| 2 | `HALIGWARD_SANCTUARY_HOME` | env |
| 3 | `ARCHON_SANCTUARY_HOME` | env |
| 4 | `CURATOR_SESSION_HOST_HOME` | env |
| 5 | `~/.haligward/sanctuary` | directory, used if it exists |
| 6 | `~/.archon/sanctuary` | directory, used if it exists |
| 7 | `~/.curator/session-host` | directory, used if it exists |
| 8 | `~/.haligward/sanctuary` | historical default when none of 5-7 exists |

Blank or whitespace-only env values are ignored. When `HOME` is unset or empty
the home falls back to `<tmp>/haligward-sanctuary`.

Notes:

- Rows 5-7 are a first-existing-directory probe, so an existing legacy
  installation keeps its location. Row 7 makes an existing
  `~/.curator/session-host` work with zero environment variables; it yields to
  both legacy directories when they exist.
- On a neutral host that has never had a legacy install, the probe ends at
  row 8 and would create `~/.haligward/sanctuary`. To avoid any legacy-named
  directory, pre-create `~/.curator/session-host` (mode `0700`), set
  `CURATOR_SESSION_HOST_HOME`, or pass `--home` explicitly.
- Per-session layout under the home: `sessions/<execution>/` containing
  `state.json`, `host.lock`, `host.sock`, `runner.sock`, `output.log`. The
  `<execution>` component must be a scalar without `/`, and not `.` or `..`;
  an empty execution maps to `default`. Socket paths must be absolute and at
  most 100 bytes, which is a reason to keep a custom `--home` short.

### 2.2 Other environment prefixes

| Purpose | Keys (first non-blank wins) |
|---|---|
| Current execution | `HALIGWARD_SESSION_EXECUTION`, `ARCHON_SESSION_EXECUTION`, `CURATOR_SESSION_EXECUTION` |
| Self token (never written to disk or logs) | `HALIGWARD_SESSION_SELF_TOKEN`, `ARCHON_SESSION_SELF_TOKEN`, `CURATOR_SESSION_SELF_TOKEN` |
| Runtime provider | `HALIGWARD_RUNTIME_PROVIDER`, `ARCHON_RUNTIME_PROVIDER`, `CURATOR_RUNTIME_PROVIDER` |

### 2.3 Permission invariants

- State and session directories must be mode `0700`; the host refuses with
  `state_directory_not_private` otherwise.
- `state.json`, `host.lock` and other durable files are created `0600`; a file
  with different permissions, a symlink, or a non-regular file is refused.
- `host.sock` defaults to `0600` (same UID). `--socket-mode` and
  `--socket-group` opt into a group ACL; peers are checked with kernel peer
  credentials.

## 3. Standalone `providers.session_host` CLI and Wire Contract

An orchestrator binds `providers.session_host` to an executable and invokes
`up`, `status`, `doctor`, `list`, `start`, `stop` on it. The host owns session
state; the orchestrator owns nothing inside the home directory.

### 3.1 CLI surface

| Command | Purpose | Exit codes |
|---|---|---|
| `start` / `serve` | Start a host (`--detach` for a daemon). | `0` ok; `1` runtime failure; `2` bad arguments |
| `up` | Start declarative seats from `sessions/*/launch.json` (needs a runtime provider). | `0` all ok; `1` any seat failed; `2` bad arguments |
| `status`, `observe` | Read session state. | `0`/`1`/`2` |
| `list [--active] [--timeout]` | List sessions in a home. | `0`/`1`/`2` |
| `doctor [--strict] [--check-clis] [--json]` | Diagnose a home. | `0` clean; `1` errors (or warnings with `--strict`); `2` bad arguments |
| `stop` | Stop a session. | `0`/`1`/`2` |
| `wait [--format json\|text]` | Block for a queued prompt (Tier 1). | `0` delivered; `124` timeout; `1` runtime failure; `2` bad arguments |
| `enqueue`/`send`, `hold`, `release`, `goal`, `hooks`, `reminders`, `model`, `freeze`, `unfreeze`, `switch-mode`, `attach` | Session control. | `0`/`1`/`2` |

Argument validation has no side effects; unknown flags exit `2`.

### 3.2 Closed 26-op UDS contract (`SPEC-009` / `SPEC-011`)

`host.sock` speaks single-line NDJSON. The request `op` is one of exactly 26
values:

`status`, `observe`, `enqueue`, `hold`, `release`, `stop`, `goal.set`,
`goal.clear`, `goal.status`, `goal.advance`, `switch_mode`, `wait`, `attach`,
`hook.add`, `hook.list`, `hook.remove`, `hook.clear`, `reminder.add`,
`reminder.list`, `reminder.remove`, `reminder.clear`, `model.set`,
`model.revert`, `model.status`, `freeze`, `unfreeze`.

- Frame limit: 65 536 bytes per frame including the trailing newline
  (`MAX_FRAME_BYTES`). Notice payloads are capped at 32 768 bytes.
- Inbound (server-side) decoding rejects unknown fields
  (`deny_unknown_fields`). Clients decode responses tolerantly, so the server
  may add response fields without breaking old clients. Unknown ops are
  refused, not ignored.
- Concurrency: 32 non-streaming RPC slots, released immediately for streaming
  `wait`/`attach`; 16 `wait` subscribers.

### 3.3 Durability

- `host.lock` is held with an exclusive `flock` for the host's lifetime and is
  never unlinked, so a second host cannot lock a different inode.
- `state.json` is written by temp file plus atomic rename, with an epoch and
  monotonic sequence. A pending-write marker makes an interrupted write
  fail closed instead of silently reverting.
- Stale `host.sock`/`runner.sock` are reclaimed only after the lock is held.

### 3.4 Delivery tiers

- **Tier 1 (`wait`)**: out-of-band, two-phase. The host sends a delivery with a
  `delivery_id`; the waiter replies with an ack; only then is the record marked
  `applied`. No ack means the item stays queued.
- **Tier 2**: for interactive sessions without a waiting client, the prompt is
  pasted into the session's terminal. Delivery is best effort and gated on the
  observed input state.

### 3.5 `OSC 7501` Program Status Protocol (`SPEC-012`)

`haligward-sanctuary` implements bidirectional `OSC 7501` support:

- **Inbound (native PTY child -> host):** Child `OSC 7501` reports are parsed by
  a bounded streaming parser (hard `4096`-byte sequence cap; DCS/APC/PM/SOS
  isolated; oversized, malformed, or control/bidi-injected frames discarded
  fail-closed). Parsed status is exposed on `status` JSON as additive
  `program_status` (omitted from `state.json` on disk), drives `input_state`
  authoritatively with a 300 s expiry, and fires edge-triggered rate-limited
  `intervention_needed` WakeHooks on `state=blocked`. The host answers child
  capability queries (`ESC ] 7501 ; ? (ST|BEL)`) directly as sole responder.
- **Outbound (`attach` -> outer terminal):** `attach --osc7501=auto|on|off`
  (default `auto` = enabled iff stdout is a TTY) strips all child `OSC 7501`
  frames across all modes, emits deduplicated `app=sanctuary:id=<execution>`
  status badges at safe terminal Ground boundaries, and always emits
  `ESC ] 7501 ; state=clear ESC \` on detach, exit, signal, or error. Field
  limits include `app` 32, `id` 128, `title` 192, and `msg` 2048 bytes.

## 4. Running Alongside `herdr-core` (or Any Neutral Orchestrator)

Nothing is shared with the orchestrator except the socket path and exit codes.
Give the host its own home; do not point it at the orchestrator's data.

```sh
# Neutral home, no legacy directories or environment needed.
export CURATOR_SESSION_HOST_HOME="$HOME/.curator/session-host"
mkdir -p -m 0700 "$CURATOR_SESSION_HOST_HOME"

# Start a headless json-fixture session as a daemon (with an explicit runner plan).
haligward-sanctuary start --detach \
  --home "$CURATOR_SESSION_HOST_HOME" \
  --execution worker-1 \
  --mode headless \
  --adapter json-fixture \
  --plan /path/to/runner-plan.json

# Start an interactive (native PTY) session on an explicit short socket path.
haligward-sanctuary start --detach \
  --home "$CURATOR_SESSION_HOST_HOME" \
  --execution worker-2 \
  --socket /tmp/ss-worker-2.sock \
  --mode interactive \
  --interactive-backend native \
  --cmd "/bin/sh -c 'exec my-agent'"

# Observe and control.
haligward-sanctuary list   --home "$CURATOR_SESSION_HOST_HOME" --active
haligward-sanctuary status --home "$CURATOR_SESSION_HOST_HOME" --execution worker-1
haligward-sanctuary doctor --home "$CURATOR_SESSION_HOST_HOME" --strict
haligward-sanctuary stop   --home "$CURATOR_SESSION_HOST_HOME" --execution worker-1
```

Orchestrator binding (illustrative; use the orchestrator's own syntax):

```json
{ "providers": { "session_host": { "executable": "/usr/local/bin/session-host" } } }
```

Here `/usr/local/bin/session-host` is a symlink to the built binary (see below).
Pass `--home` (or export `CURATOR_SESSION_HOST_HOME`) in the orchestrator's
environment so every invocation resolves the same home.

`up` is only needed when seats are declared in `sessions/*/launch.json`. For it,
set a provider explicitly, for example
`up --runtime-provider /path/to/provider --all`; omit `up` entirely for plain
`start`/`stop` management.

Isolation checklist for a neutral deployment:

1. Build: `cargo build --release -p sanctuary-cli`. The binary is
   `target/release/haligward-sanctuary`.
2. Expose a neutral name with a symlink or copy; the binary does not depend on
   its own file name except for the internal provider bridge, which it creates
   itself.
3. No `haligward`, `haligward-pantheon`, or `~/.haligward` is required.
4. Run `doctor` against the home to confirm permissions and absence of stale
   sockets.

## Known limitations

1. **Binary name.** The built executable is named `haligward-sanctuary`
   (`[[bin]]` in `sanctuary-cli`). A neutral alias is a symlink; renaming the
   target needs a `Cargo.toml` change and is out of scope here. Help text and
   attach banners also print this name.
2. **Mixed prefixes in test fixtures and TLS certificates.** The generated
   self-signed certificate common name is `haligward-sanctuary-ed25519`. This
   is a label only and has no runtime effect.
3. **JSON provider config scope.** `providers.runtime_provider.executable` in
   `config.json` is consulted by the `--native-release`/`--codex-policy` driver
   bridge (`bootstrap.rs`), not by `up` or `doctor --check-clis` (which use
   `--runtime-provider` or `*_RUNTIME_PROVIDER` env).
4. **Tier-2 delivery** is best effort by design; use Tier 1 `wait` when
   acknowledged delivery matters.
