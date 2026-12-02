# Curator Session Host Specification (RFC 2119)

## 1. Abstract & Scope

`curator-session-host` (also invoked via the binary alias `swarma-session-host`) is the session execution, supervision, and lifecycle controller for agent CLI harnesses (`codex`, `claude`, `agy`, `kimi`, and custom adapters). This specification defines the two-process Runner/Host boundary, machine-local registry layout, hot-reloadable Auto-Unstuck rule engine, quiescence-aware GoalChain controller, dual-mode execution (`headless` vs. `interactive` tmux), and 3-mode access control (`locked`, `local`, `remote`).

## 2. Terminology & Normative Invariants

The key words "MUST", "MUST NOT", "REQUIRED", "SHALL", "SHALL NOT", "SHOULD", "SHOULD NOT", "RECOMMENDED", "MAY", and "OPTIONAL" in this document are to be interpreted as described in IETF RFC 2119.

- **NI-1 (Two-Process Boundary)**: The Runner (`internal/runner`) MUST own the child process, its stdio pipes, its bounded unread output ring (`69,633` bytes with backpressure), and Darwin/Linux kernel process identity verification. The Host (`internal/sessionhost`) MUST own epoch arbitration (`Epoch++`), crash-safe intent/receipt journaling (`state.json`), and protocol drivers via the local driver boundary (`internal/sessiondriver`) and the external `runtime-provider/v1` subprocess contract (`internal/sessionhost/runtime_provider.go`).
- **NI-2 (Survivor Continuity)**: Stopping or restarting the Host controller MUST NOT terminate an externally owned Runner or detached `tmux` session.
- **NI-3 (Arbitrary Prompt & Notice Payloads)**: `Notice` and `Host.Enqueue` MUST accept real arbitrary multi-line prompt text (`Prompt` or `Reference` up to `32,768` UTF-8 bytes) alongside structured task references without imposing legacy 128-character scalar restrictions on prompt content.
- **NI-4 (True Quiescence)**: The Goal Controller MUST NOT nudge an agent session unless all three quiescence invariants hold simultaneously after `GraceMs`: (a) `InputState == "idle"`, (b) `ActiveBackgroundWork == 0` (zero non-zombie descendant processes under the Runner PID and zero registered background tasks), and (c) the active step's external completion predicate is not yet satisfied.

## 3. State Machine & Data Layout (`~/.curator/session-host/`)

- The machine-local home directory MUST default to `~/.curator/session-host` and MAY be overridden via `CURATOR_SESSION_HOST_HOME` or `--home`.
- Global configuration MUST reside at `<home>/config.json` (`0600`), defining `default_access`, `max_access` ceiling (`locked` < `local` < `remote`), and default `features`.
- Each named session `<id>` MUST reside at `<home>/sessions/<id>/` (`0700`) containing:
  - `state.json` (`0600`) and transient `state.pending` fsync commit marker
  - `runner.sock` (`0600` local Unix stream socket for Runner IPC)
  - `host.sock` (`0600` local Unix stream socket for Host control IPC)
  - `output.log` (optional session diagnostic log)
- When `--state` or `--socket` flags are omitted on the CLI or `manager.Options`, paths MUST be resolved automatically from `<home>/sessions/<execution>/`.

## 4. Protocol, CLI & Config Contract

### 4.1 Hot-Reloadable Auto-Unstuck Engine (`internal/unstuck`)
- The engine MUST provide built-in rules for `codex-stay-on-model`, `workspace-trust-confirm`, and `transient-stream-drop-retry`.
- Custom rules in `~/.curator/unstuck.toml` or `~/.curator/unstuck.json` (overridable via `CURATOR_UNSTUCK_CONFIG`) MUST be hot-reloaded automatically whenever the file `mtime` or size changes, requiring zero process restart and zero Go recompilation.
- The CLI MUST expose `rules list`, `rules add`, and `rules test`.

### 4.2 Quiescence-Aware GoalChain Controller (`internal/goal`)
- Every goal MUST be modeled as an ordered chain of steps (`Steps []GoalStep`, `CurrentIndex int`, where a single goal is a 1-step chain).
- Only `Steps[CurrentIndex]` SHALL be active at any given time.
- When `Steps[CurrentIndex]` is satisfied (via `--check-cmd` exit code `0`, `--axiloom-story <KEY>` reaching `accepted`/`done`, or explicit `goal advance`) AND True Quiescence holds, the controller MUST advance `CurrentIndex++` and present the next step until the chain reaches terminal `satisfied`/`completed` state without superfluous LLM wakes.

### 4.3 Dual-Mode Execution & Live `SwitchMode` (`headless` <-> `interactive`)
- A session MUST support `Mode: "headless"` (background Runner/wire driver) and `Mode: "interactive"` (managed detached `tmux` session).
- `SwitchMode(ctx, "interactive" | "headless")` (CLI `switch-mode --execution <id> --mode <interactive|headless>`) MUST transition an active session on the fly by stopping the current transport, incrementing `Epoch++`, preserving `NativeSession`, and spawning the target mode resuming that exact `NativeSession` (`--resume <NativeSession>` or `codex resume <NativeSession>`).

## 5. Security & 3-Mode Access Control

Sessions and the supervisor daemon MUST enforce a 2-level feature and access policy (`GlobalConfig` ceiling + per-session overrides) across three access modes:

1. **`locked` Mode**:
   - External callers MAY invoke `start`, `stop`, `status`, `observe`, and `list`.
   - External callers MUST NOT be permitted to `attach`, `switch-mode`, inject external prompts (`enqueue`/`send`), or mutate goals from outside (`ErrAccessLocked`).
   - Once started in `locked` mode, the session's access mode MUST be immutable for the lifetime of that execution (`locked_access_immutable`).
   - The agent running inside the session (authenticated via `CURATOR_SESSION_SELF_TOKEN` injected into the child environment) MAY create, inspect, and advance its own goals (`self_goal = true`) when `features.agent_self_goals` is enabled.
2. **`local` Mode (Default)**:
   - Control operations MUST be restricted to `0600` local Unix domain sockets verified via kernel peer `UID` (`localipc.PeerUID`); zero TCP ports SHALL be opened.
3. **`remote` Mode**:
   - In addition to the local Unix socket, the Host MAY bind a TLS 1.3 TCP listener (`--listen <host:port>`).
   - The TLS 1.3 listener MUST require client certificates (`tls.RequireAnyClientCert`, `MinVersion: tls.VersionTLS13`) and MUST verify in `VerifyPeerCertificate` that the client's Ed25519 public key matches an authorized key pinned in `<home>/authorized_keys` (OpenSSH `ssh-ed25519`, base64, or hex format).

## 6. Verification & Conformance Matrix

| Area | Package / Artifact | Verification Gate |
| --- | --- | --- |
| Runner & Kernel Process Identity | `internal/runner`, `internal/localipc` | `go test -race -count=1 ./internal/runner/...` |
| Auto-Unstuck & Hot Reload | `internal/unstuck` | `go test -race -count=1 ./internal/unstuck/...` |
| Quiescence & GoalChain | `internal/goal` | `go test -race -count=1 ./internal/goal/...` |
| Host, Prompt, Dual-Mode & TLS 1.3 Access | `internal/sessionhost`, `manager` | `go test -race -count=1 ./internal/sessionhost/... ./manager/...` |
| Containerized Daemon Deployment | `Dockerfile`, `docker-compose.yml` | Non-root `haligward` user, port `9443`, `/var/lib/haligward-sanctuary` |
