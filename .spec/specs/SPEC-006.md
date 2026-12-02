# SPEC-006: Interactive Terminal Backend Abstraction (Native PTY Multiplexer vs Tmux), Streaming Attach/Resize/Detach, and Feature Toggle

<!-- axiloom-spec-sync: key=SPEC-006 type=spec state=accepted rev_no=3 rev_id=rev_bqolyaw3epjsrpubzyghsaqb5q -->

> **Key:** `SPEC-006` · **Type:** `spec` · **State:** `accepted` · **Support:** `supported` · **Revision:** `r3` (`rev_bqolyaw3epjsrpubzyghsaqb5q`)
> **Grounded On:** [AXIOM-001](./AXIOM-001.md)
> **Supports:** [CONF-002](./CONF-002.md)

1. Abstract, Scope & Non-Goals
This specification defines the vendor-neutral `InteractiveBackend` abstraction, two swappable backend implementations (`tmux` and Sanctuary-owned `native` PTY multiplexer), bidirectional streaming `attach` (with raw-mode termios restoration, `SIGWINCH` resize, and clean detach over `host.sock` and TLS 1.3), and the declarative `interactive_backend` feature toggle (`tmux` | `native`, default `tmux`) for Haligward Sanctuary. Non-goals: removing `tmux` support before owner verification, adding third-party CGO dependencies, or weakening Tier 1 `haligward-sanctuary wait` priority or `AccessLocked` invariants.

2. Terminology & Numbered Rule Inventory
- AS-IBACK-001 (state: decided): Declarative Feature Toggle & Precedence. `Features.InteractiveBackend` MUST accept only `"tmux"` or `"native"` (empty resolves to `"tmux"`); any other value MUST fail closed with `unsupported_interactive_backend`. Resolution precedence MUST be: (1) explicit CLI flag `--interactive-backend`, (2) persisted session `State.InteractiveBackend`, (3) global config `~/.haligward/sanctuary/config.json` `features.interactive_backend` (set via `haligward-sanctuary features set interactive_backend native|tmux`), (4) default `"tmux"`.
- AS-IBACK-002 (state: decided): Vendor-Neutral `InteractiveBackend` Seam. `internal/sessionhost` MUST define `InteractiveBackend` covering lifecycle (`Start`, `Stop`, `IsAlive`, `ProcessPID`), screen observation (`CaptureScreen`), Tier 2 delivery (`PasteMessage`, `SendKeys`), and resizing (`Resize`), plus optional `StreamAttachableBackend` (`AttachStream`). `dualmode.go`, `reminders.go`, `wakehooks.go`, `host.go`, and `server.go` MUST operate through `InteractiveBackend` rather than hard-wiring `tmux`. Active `interactive_backend` MUST be exposed in `status`, `inspect`, `list`, `guide`, and `SKILL.md`.
- AS-IBACK-003 (state: decided): `tmux` Backend Compatibility. `TmuxBackend` MUST wrap `TmuxDriver` (`OSTmuxDriver`) behind `InteractiveBackend`, preserving 100% of `SPEC-005` Tier 2 atomic `load-buffer`/`paste-buffer -d -p`, Empty-Input Draft Guard, and existing `TmuxDriver` test seams with zero regression.
- AS-IBACK-004 (state: decided): `native` PTY Multiplexer & Virtual Screen Tracker. `NativeBackend` MUST spawn and own interactive sessions directly on a real OS PTY master fd (`setsid` + controlling tty) with zero `tmux` dependency, surviving client disconnects cleanly. It MUST maintain a bounded raw replay buffer and an ANSI/VT virtual screen grid (`vtScreen`) so `CaptureScreen` returns clean plain text (stripping escape sequences) that accurately powers `IsInputReady` / Empty-Input Draft Guard and Auto-Unstuck supervision, and re-attach restores visible state and triggers `SIGWINCH`.
- AS-IBACK-005 (state: decided): Bidirectional Streaming Attach, Resize, Detach & Access Control. `host.sock` (kernel `PeerUID`) and TLS 1.3 (`ServeTLS`, Ed25519 `authorized_keys`) MUST support `ControlOperation("attach")` without starving short RPC `slots`. `attach` MUST enforce `AccessLocked` and `Features.ExternalAttach == false` (refusing with `access_locked`). The CLI `haligward-sanctuary attach` MUST enter raw mode on TTY stdin, stream bidirectional PTY bytes and `SIGWINCH` window-size updates, support clean detach (`Ctrl-] d` by default, configurable via `--detach-key`, plus doubled prefix for literal byte), support safe concurrent/re-attach without terminal corruption, and strictly restore original `termios` on detach, remote EOF, child exit, or signal.
- AS-IBACK-006 (state: decided): Tier 1 Priority & Tier 2 Native Bracketed Paste. Tier 1 `haligward-sanctuary wait` MUST remain the strict primary delivery path on BOTH `native` and `tmux` backends: while >=1 live `wait` subscriber is connected, `FlushInteractiveQueue` MUST perform ZERO `CaptureScreen`, `PasteMessage`, `SendKeys`, or PTY master writes. On Tier 2 fallback (0 live `wait` subscribers) under `native`, `PasteMessage` MUST check Empty-Input Draft Guard via `CaptureScreen` and write atomic bracketed paste (`\x1b[200~...\x1b[201~`) + settle + `\r` directly to the PTY master fd with submission probe verification (zero `tmux` subprocesses).

3. State Machine, Three-Valued Verdict Semantics & Data Model
- Verdicts: Admit (valid backend name, PeerUID/Ed25519 authorized, `ExternalAttach == true` -> attach/start/deliver), Refuse (closed deterministic codes: `unsupported_interactive_backend`, `access_locked`, `stale_session`, `invalid_request`, `native_session_not_found`, `attach_unsupported`, `host_unavailable`), Close (PTY child exit or host close -> send `AttachFrame{kind:"exit"}`, restore termios, close stream cleanly).
- Attach Stream FSM: `handshake` -> `streaming` (replay snapshot -> live output + input + resize) -> `detached` (client sends `detach`, PTY stays alive) | `exited` (PTY child exited, server sends `exit`) | `disconnected` (EOF/error, PTY stays alive, client unregisters).

4. Wire / CLI / Config / Registry Contract
- `Request` adds `attach_rows`, `attach_cols` (`uint16, omitempty`) and `interactive_backend` (`string, omitempty`).
- `State` and `SessionSummary` add `interactive_backend` (`string, omitempty`).
- `Features` adds `interactive_backend` (`string, omitempty`).
- `AttachFrame` (JSON line over `host.sock` or TLS 1.3, bounded by `localipc.MaxFrame = 64 KiB`, `DisallowUnknownFields`): `{kind: "output"|"input"|"resize"|"detach"|"exit", data?: []byte, rows?: uint16, cols?: uint16}`.
- CLI:
  - `haligward-sanctuary features list|get|set [--home <dir>] [key [value]]`
  - `haligward-sanctuary inspect [--execution <id>] [--socket <path>] [--remote <addr> --identity <key>]`
  - `haligward-sanctuary start|serve ... [--interactive-backend native|tmux] [--cmd "<command>"]`
  - `haligward-sanctuary switch-mode ... [--interactive-backend native|tmux]`
  - `haligward-sanctuary attach [--execution <id>] [--interactive-backend native|tmux] [--detach-key ctrl-]] [--remote <addr> --identity <key>]`

5. Honest Threat Model, Security & Access Control Invariants
- Every `host.sock` `attach` verifies kernel `PeerUID == os.Getuid()`; every TLS 1.3 `attach` verifies mutual Ed25519 key in `authorized_keys`.
- `AccessLocked` and `Features.ExternalAttach == false` MUST refuse `attach` with `access_locked` before opening any PTY stream.
- PTY master fd MUST be opened with `O_CLOEXEC` so child processes never inherit the master fd; slave fd MUST be closed in parent immediately after spawn.
- Raw mode restoration MUST run via `defer` and signal handling so local terminals are never stranded in raw mode.
- Zero external CGO or unvetted dependencies: pure Go stdlib + OS `syscall` PTY/termios ioctls.

6. Conformance Matrix, Vector Suites & Mutation/Race Gates
- Linked executable suite `CONF-002` (`internal/sessionhost/interactive_backend_conformance_test.go`):
  - V1: Feature toggle persistence (`LoadGlobalConfig`/`SaveGlobalConfig`), precedence (CLI flag > session state > global config > `"tmux"`), and fail-closed refusal on invalid backend names.
  - V2: `TmuxBackend` parity (lifecycle, `CaptureScreen`, Tier 2 atomic `PasteMessage`, Empty-Input Draft Guard).
  - V3: `NativeBackend` PTY lifecycle (`Start` with `setsid`, `IsAlive`, `ProcessPID`, `CaptureScreen` via `vtScreen` ANSI stripping, `Stop`) with ZERO `tmux` usage.
  - V4: `NativeBackend` Tier 1 `wait` strict priority (0 PTY master writes while waiter connected) + Tier 2 Empty-Input Draft Guard deferral on draft text + atomic bracketed paste (`\x1b[200~...\x1b[201~` + `\r`) when empty.
  - V5: Streaming `attach` over `host.sock` AND remote TLS 1.3: bidirectional I/O, `SIGWINCH` `Resize` (`TIOCSWINSZ`/`TIOCGWINSZ`), clean detach (`Ctrl-] d`, doubled prefix literal), re-attach replay restoration, and `AccessLocked`/`ExternalAttach=false` refusal (`access_locked`).
  - V6: `MakeRaw` + `RestoreTerm` termios round-trip restoration against a real PTY fd.
- Gates: `go vet ./...`, `go test -race -count=1 ./...` on `work-mac`, live disposable `native` E2E smoke test without `tmux`, `axiloom validate --strict` (0/0).
