<!-- axiloom-spec-sync: key=SPEC-012 type=spec state=accepted rev_no=1 rev_id=rev_lbqbbgkgzeph4jymz7obt4lwhy -->

> **Key:** `SPEC-012` · **Type:** `spec` · **State:** `accepted` · **Support:** `supported` · **Revision:** `r1` (`rev_lbqbbgkgzeph4jymz7obt4lwhy`)
> **Grounded On:** [AXIOM-001](./AXIOM-001.md)
> **Supports:** [CONF-008](./CONF-008.md)

# SPEC-012: Bidirectional OSC 7501 Program Status Protocol (Parser, Streaming FSM, Inbound PTY Ingestion & Outbound Attach Badges)

## 1. Abstract, Scope & Non-Goals

The key words "MUST", "MUST NOT", "REQUIRED", "SHALL", "SHALL NOT", "SHOULD", "SHOULD NOT", "RECOMMENDED", "NOT RECOMMENDED", "MAY", and "OPTIONAL" in this document are to be interpreted as described in BCP 14 [RFC2119] [RFC8174] when, and only when, they appear in all capitals, as shown here.

This specification defines bidirectional support for the open **OSC 7501 Program Status Protocol** in the Rust Haligward Sanctuary implementation (`sanctuary-wire`, `sanctuary-transport`, `sanctuary-cli`):

1. **Pure Wire Codec & Bounded Streaming Parser (`sanctuary-wire::osc7501`):** Byte-exact parsing, validation, sanitization, and canonical encoding of `OSC 7501` status reports and capability queries (`OSC 7501 ; ?`), enforcing all upstream size and charset limits fail-closed with zero `unsafe` code and zero panics.
2. **Inbound PTY Ingestion (`sanctuary-transport`):** Zero-latency streaming ingestion of `OSC 7501` sequences emitted by interactive child processes inside the native PTY multiplexer (`SPEC-006`) to populate additive `State.program_status`, drive `input_state` (`Busy`/`Idle`) authoritatively without screen-scraping heuristics, trigger `intervention_needed` WakeHooks on `state=blocked` (subject to existing dedupe/freeze rules), and answer detached `OSC 7501 ; ?` capability queries without double-replying when an attach client is connected.
3. **Outbound Attach Emission (`sanctuary-cli`):** Opt-in/auto-detected `--osc7501=auto|on|off` status badge emission from `haligward-sanctuary attach` to the outer terminal, mapping Sanctuary execution state (`input_state`, `GoalChain` progress/satisfaction/stall, `program_status`, `security_stopped`) to canonical `OSC 7501` sequences with deduplication and guaranteed `state=clear` emission on detach, exit, error, or unwind.

### Out-of-Scope Abstract Interfaces
- **Outer Terminal Emulators & Multiplexers** (e.g., Ghostty, Superlogical Rex, Otty, SoloTerm, Contour): modeled strictly as an abstract byte sink on `stdout` (TTY vs non-TTY) consuming 7-bit `OSC 7501` sequences terminated by `ST` (`ESC \`).
- **Supervised Child Workloads / Coding Agents** (e.g., Claude Code, Codex CLI, OpenCode, Antigravity): modeled strictly as an abstract PTY slave byte producer emitting arbitrary terminal output interspersed with optional `OSC 7501` sequences across arbitrary chunk boundaries.
- **Non-Goals:** Replacing `OSC 133` shell integration, mutating persisted `state.json` on every progress tick, scraping tmux pane output for OSC 7501, or relaxing `[workspace.lints.rust] unsafe_code = "forbid"`.

## 2. Terminology & Numbered Rule Inventory

- **`HS-OSC7501-001` (state: decided) — Framing & Hard 4096-Byte Cap:** An `OSC 7501` sequence MUST begin with 7-bit `ESC ] 7501 ;` (`0x1B 0x5D 0x37 0x35 0x30 0x31 0x3B`) and terminate with `ST` (`ESC \` = `0x1B 0x5C`) or `BEL` (`0x07`). The total sequence length from `ESC` through the terminator inclusive MUST NOT exceed `4096` bytes (`MAX_SEQUENCE_BYTES = 4096`). Any sequence exceeding `4096` bytes MUST be discarded whole without allocating beyond `4096` bytes.
- **`HS-OSC7501-002` (state: decided) — Feature Detection Query:** Payload `"?"` (`ESC ] 7501 ; ? (ST|BEL)`) MUST parse as `Osc7501Event::Query`. In detached native PTY sessions (`attach_active == false`), the host SHOULD write canonical capability reply `ESC ] 7501 ; ?:states=idle,working,done,blocked,error:kinds=permission,question,auth ESC \` to the PTY master. When an attach client is connected (`attach_active == true`), the host MUST NOT reply so the outer terminal answers without duplicate replies.
- **`HS-OSC7501-003` (state: decided) — Key-Value Grammar & Required `state`:** Report payloads MUST consist of colon-separated (`:`) `key=value` pairs containing strictly printable ASCII (`0x20..=0x7E`, zero C0/DEL/non-ASCII). Empty pairs, missing `=`, empty keys, or empty values MUST discard the entire sequence. Key `state` is REQUIRED and MUST be one of `idle`, `working`, `blocked`, `done`, `error`, or `clear`; missing or unrecognized `state` MUST discard the entire sequence. Unknown keys with valid ASCII identifier names (`[A-Za-z0-9_-]`, `1..=32` B) and printable ASCII values MUST be ignored for forward compatibility. On duplicate valid keys, the last valid value wins; any invalid value for a known key MUST discard the entire sequence.
- **`HS-OSC7501-004` (state: decided) — Closed Field Limits & Strict Base64/UTF-8 Validation:**
  - `kind`: valid ONLY when `state=blocked`; recognized values `permission`, `question`, `auth` (unknown ASCII identifier kinds ignored -> `None`; when `state != blocked`, `kind` MUST be `None`).
  - `progress`: valid ONLY when `state=working` or `state=blocked`; ASCII unsigned decimal integer `0..=100` (`1..=3` ASCII digits, no sign/whitespace). Values `> 100` or non-digits MUST discard the entire sequence.
  - `app`: `1..=32` bytes (`MAX_APP_BYTES = 32`), printable non-whitespace ASCII (`0x21..=0x7E`) excluding `:` and `=`.
  - `id`: `1..=128` bytes total (`MAX_ID_BYTES = 128`), `1..=8` `/`-separated segments (`MAX_ID_SEGMENTS = 8`), each segment `1..=32` bytes (`MAX_ID_SEGMENT_BYTES = 32`) matching `[A-Za-z0-9_.+-]` (no empty segments, no leading/trailing `/`).
  - `title`: Standard Base64 (RFC 4648, `=` padding optional) decoding to valid UTF-8 of `<= 192` bytes (`MAX_TITLE_BYTES = 192`) with ZERO control characters (no C0 `U+0000..=U+001F`, DEL `U+007F`, or C1 `U+0080..=U+009F`).
  - `msg`: Standard Base64 (RFC 4648, `=` padding optional) decoding to valid UTF-8 of `<= 2048` bytes (`MAX_MSG_BYTES = 2048`) with ZERO control characters (no C0, DEL, or C1).
  - `state=clear`: removes tracked status (`kind`, `progress`, `app`, `title`, `msg` cleared; optional `id` scopes clear).
- **`HS-OSC7501-005` (state: decided) — Bounded Streaming PTY Parser:** `Osc7501StreamParser` MUST handle arbitrary chunk splits (including 1-byte chunks), ignore non-7501 OSC sequences cleanly, abort on `CAN` (`0x18`), `SUB` (`0x1A`), or non-ST `ESC`, discard `> 4096 B` sequences in `Overflow` mode with zero heap growth, and NEVER block or alter normal PTY byte forwarding.
- **`HS-OSC7501-006` (state: decided) — Canonical Encoder & Sanitizers:** `encode(&ProgramStatus)` MUST emit 7-bit `ESC ] 7501 ; ... ESC \` (`ST` terminator), standard Base64 for `title`/`msg`, valid sanitized `app`/`id`, total length `<= 4096 B`, and satisfy exact round-trip parity under `parse_sequence`. `CLEAR_SEQUENCE` MUST be `ESC ] 7501 ; state=clear ESC \`.
- **`HS-OSC7501-007` (state: decided) — Additive `State.program_status` Compatibility:** `State` MUST expose `program_status: Option<ProgramStatus>` with `#[serde(default, skip_serializing_if = "Option::is_none")]`. Runtime status updates MUST live in memory (`Inner`) and project on `Host::snapshot()` so disk `state.json` remains byte-compatible with Go and high-frequency progress updates never trigger fsync storms.
- **`HS-OSC7501-008` (state: decided) — Inbound State & WakeHook Integration:** Inbound reports MUST drive Sanctuary state immediately: `working` -> `InputState::Busy`; `idle`/`done`/`error` -> `InputState::Idle` (unless `security_stopped`); `blocked` -> `InputState::Busy` + `intervention_needed` WakeHook (using deterministic trigger key `osc7501:blocked:<kind>:<app>:<id>:<fp>` subject to core dedupe/freeze rules); `clear` -> clears `program_status` and returns `input_state` detection to screen heuristics. While an authoritative inbound `program_status` is active, periodic `tick()` screen-scraping MUST NOT overwrite `input_state`. On child process exit, transient states (`working`, `blocked`) MUST be cleared while terminal states (`done`, `error`, `idle`) persist.
- **`HS-OSC7501-009` (state: decided) — Outbound CLI Flag `--osc7501=auto|on|off`:** `haligward-sanctuary attach` MUST accept `--osc7501=auto|on|off` (default `auto`). Invalid values MUST fail closed with exit code `2` and code `invalid_osc7501_mode`. `auto` MUST enable emission if and only if `stdout` is a TTY (`IsTerminal`); `off` MUST disable emission completely; `on` MUST enable emission unconditionally. When disabled, ZERO `OSC 7501` bytes MUST be written to `stdout`.
- **`HS-OSC7501-010` (state: decided) — Outbound State Mapping, Deduplication & Guaranteed Clear:** Enabled `attach` MUST map Sanctuary `State` deterministically (`app=sanctuary`, `id=sanitize_id(execution)`): Rank 1 `security_stopped` / child `error` -> `error`; Rank 2 child `blocked` (preserving `kind`, default `question`) / `goal.state == stalled` -> `blocked:kind=question`; Rank 3 child `done` / (`idle` + goal `satisfied`) -> `done`; Rank 4 child `working` / `busy` -> `working` (with child or GoalChain step `progress`); Rank 5 -> `idle`. Consecutive identical encoded sequences MUST be deduplicated. An RAII guard MUST emit `ESC ] 7501 ; state=clear ESC \` on detach, remote exit, signal termination, transport error, or unwind whenever enabled.
- **`HS-OSC7501-011` (state: decided) — Zero Regression on `BUG-003`/`BUG-004`/`BUG-005`:** Outbound `attach` status refresh (when enabled) MUST NOT reintroduce idle CPU spin (`< 1%` idle CPU; 0 background polls when disabled), MUST preserve `pty-process` controlling-TTY resize, and MUST preserve `wait` `Duration::ZERO` I/O timeout separation.
- **`HS-OSC7501-012` (state: decided) — Zero `unsafe` & Zero Panics:** All `osc7501` parser/encoder/runtime code MUST compile under `[workspace.lints.rust] unsafe_code = "forbid"` and `[workspace.lints.clippy] unwrap_used = "deny", expect_used = "deny", panic = "deny"`.

## 3. State Machine, Three-Valued Verdict Semantics & Data Model

### Verdict Semantics
- **Admit:** Sequence `<= 4096 B`, valid framing, valid `state`, all present known fields within length/charset/Base64/UTF-8/non-control invariants -> emit `Osc7501Event::{Query, Report(ProgramStatus)}`.
- **Refuse (Discard Whole):** Sequence `> 4096 B`, malformed framing/pairs, missing/invalid `state`, invalid `progress`/`app`/`id`/`title`/`msg`, or embedded C0/DEL/C1 control characters -> silently discard entire sequence without mutating `program_status` or `input_state` (for CLI `--osc7501=<invalid>`, refuse with `invalid_osc7501_mode`, exit `2`).
- **Close:** PTY EOF / child exit purges transient `working`/`blocked` status; `attach` exit/drop emits `state=clear`.

### Streaming Parser FSM (`Osc7501StreamParser`)
- `Ground` -> (`0x1B`) `Esc`
- `Esc` -> (`']'`) `OscPrefix(0)` | (`0x1B`) `Esc` | (`_`) `Ground`
- `OscPrefix(i)` -> matches `"7501;"[i]` -> `OscPrefix(i+1)` (at `i==4` -> `Payload`, `total_len=7`); on mismatch -> (`0x1B`) `Esc`, (`0x07|0x18|0x1A`) `Ground`, else `IgnoreOsc`
- `IgnoreOsc` -> (`0x07|0x18|0x1A`) `Ground`, (`0x1B`) `IgnoreOscEsc`, else `IgnoreOsc`
- `IgnoreOscEsc` -> (`'\\'`) `Ground`, (`']'`) `OscPrefix(0)`, (`0x1B`) `Esc`, else `Ground`
- `Payload` -> (`0x07`) finalize(`+1`) -> `Ground`; (`0x1B`) `PayloadEsc`; (`0x18|0x1A`) abort -> `Ground`; other byte: if `total_len + 1 >= 4096` -> clear buf + `Overflow`, else push & `total_len += 1`
- `PayloadEsc` -> (`'\\'`) finalize(`+2`) -> `Ground`; (`']'`) clear + `OscPrefix(0)`; (`0x1B`) clear + `Esc`; else clear + `Ground`
- `Overflow` / `OverflowEsc` -> drain with `0 B` stored until `BEL`/`CAN`/`SUB`/`ST` -> `Ground`, or `ESC ]` -> `OscPrefix(0)`.

## 4. Closed Wire / CLI / JSON Contract & Deterministic Refusal Codes

- **Wire format (outbound canonical):**
  `ESC ] 7501 ; state=<state>[:kind=<kind>][:progress=<0..100>][:app=<app>][:id=<id>][:title=<b64>][:msg=<b64>] ESC \`
- **Clear sequence:** `ESC ] 7501 ; state=clear ESC \`
- **Capability reply:** `ESC ] 7501 ; ?:states=idle,working,done,blocked,error:kinds=permission,question,auth ESC \`
- **CLI flag:** `haligward-sanctuary attach ... [--osc7501=auto|on|off]` (default `auto`). Refusal code: `invalid_osc7501_mode` (exit `2`).
- **Status JSON additive field (`State.program_status`, omitted when `None`):**
  `{"state":"working|idle|blocked|done|error|clear","kind":"permission|question|auth","progress":0,"app":"...","id":"...","title":"...","msg":"...","updated_at":"RFC3339"}`

## 5. Honest Threat Model & Security Invariants

1. **Unbounded-Memory DoS via Unterminated OSC:** A malicious or buggy child emitting `ESC ] 7501 ;` followed by 100 MiB without `ST`/`BEL` is bounded at `4096` bytes (`Overflow` state stores `0` bytes).
2. **Terminal Escape / Control Injection via `title`/`msg`/`app`/`id`:** Raw payloads reject all non-printable bytes; decoded UTF-8 `title` and `msg` reject all C0 (`0x00..=0x1F`), DEL (`0x7F`), and C1 (`U+0080..=U+009F`) code points; `app` and `id` enforce strict printable/segment allowlists.
3. **Spoofed WakeHook Flood:** Bounded event queue (drop oldest, cap 32) prevents PTY reader stalls/OOM; `intervention_needed` WakeHooks pass through core `evaluate_wake_hook` dedupe fingerprints, freeze gates, and access policy.
4. **Non-TTY Output Corruption:** `--osc7501=auto` inspects `stdout.is_terminal()`, emitting zero escape bytes into pipes, files, or JSON capture scripts.
5. **Stuck Outer Terminal Tab Badge:** RAII `Osc7501Guard` guarantees `state=clear` emission on every exit path when enabled.

## 6. Conformance Matrix & Executable Verification Gates (`CONF-008`)

| Vector | Invariant | Verification Target |
|---|---|---|
| `OSC-V01` | Valid reports (all 6 states, `kind`, `progress`, `app`, `id`, Base64 `title`/`msg` with & without padding, `ST` & `BEL`, unknown keys ignored) | `sanctuary-wire::osc7501::tests` |
| `OSC-V02` | Hard 4096 B sequence cap (4096 B passes, 4097 B discarded whole, multi-MB unterminated stream bounded) | `sanctuary-wire::osc7501::tests` |
| `OSC-V03` | Rejects missing/invalid `state`, `progress > 100`, `app > 32 B`, `id > 128 B` / `> 8` segments / bad chars, invalid Base64, invalid UTF-8, `title > 192 B`, `msg > 2048 B`, C0/DEL/C1 control chars | `sanctuary-wire::osc7501::tests` |
| `OSC-V04` | Streaming 1-byte and arbitrary chunk splits, interleaved non-7501 OSC, `CAN`/`SUB` aborts, `OSC 7501 ; ?` query parsing | `sanctuary-wire::osc7501::tests` |
| `OSC-V05` | Canonical encoder round-trip parity & `map_state_to_osc7501` precedence (error > blocked > done > working > idle, GoalChain progress, `id` sanitization) | `sanctuary-wire::osc7501::tests` |
| `OSC-V06` | Inbound PTY child emitting `OSC 7501` (`working`, `blocked:kind=permission`, `done`, `clear`) drives `status.program_status`, `input_state`, and `intervention_needed` WakeHook (with dedupe) without screen-scraping clobber | `crates/sanctuary-transport/tests/osc7501.rs` |
| `OSC-V07` | Inbound PTY malformed / `> 4096 B` / control-char frames discarded silently without mutating state or corrupting normal PTY output | `crates/sanctuary-transport/tests/osc7501.rs` |
| `OSC-V08` | Detached PTY replies to `OSC 7501 ; ?`, while attached PTY suppresses duplicate reply | `crates/sanctuary-transport/tests/osc7501.rs` |
| `OSC-V09` | CLI `--osc7501=auto` emits zero escapes on piped stdout, `--osc7501=off` emits zero escapes on TTY, `--osc7501=bogus` fails closed with exit `2` (`invalid_osc7501_mode`) | `crates/sanctuary-cli/tests/cli.rs` |
| `OSC-V10` | CLI `attach --osc7501=on` emits deduplicated `OSC 7501` state transitions and guaranteed `ESC ] 7501 ; state=clear ESC \` on detach and exit | `crates/sanctuary-cli/tests/cli.rs` |
| `OSC-V11` | Zero regression on `BUG-003` (nested resize), `BUG-004` (idle attach CPU near 0%), `BUG-005` (`wait` default `--timeout 0`), `rust-test` (`lint`, `test`, `security`, `proof`) | `rust-test --remote work-mac` |
