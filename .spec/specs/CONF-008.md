<!-- axiloom-spec-sync: key=CONF-008 type=conformance state=accepted rev_no=1 rev_id=rev_7mf4klkpqk4smme6x2nzx6ruuu -->

> **Key:** `CONF-008` · **Type:** `conformance` · **State:** `accepted` · **Support:** `supported` · **Revision:** `r1` (`rev_7mf4klkpqk4smme6x2nzx6ruuu`)
> **Grounded On:** [SPEC-012](./SPEC-012.md)

# CONF-008: Bidirectional OSC 7501 Program Status Protocol Conformance Vector Suite (SPEC-012)

Executable conformance suite verifying `SPEC-012` (`HS-OSC7501-001`..`HS-OSC7501-012`) across pure wire parsing/encoding, streaming chunk splits, inbound native PTY ingestion, WakeHook dispatch, and outbound CLI `attach` emission.

## Vector Inventory
- `OSC-V01` (`crates/sanctuary-wire/src/osc7501.rs`): Positive parse & encode vectors for `idle`, `working` (`progress=0..=100`), `blocked` (`kind=permission|question|auth`), `done`, `error`, `clear`, `app` (`<= 32 B`), `id` (`<= 8` segments, `<= 32 B`/seg, `<= 128 B`), RFC 4648 Base64 `title` (`<= 192 B` decoded) & `msg` (`<= 2048 B` decoded, padded and unpadded), `ST` and `BEL` terminators, unknown-key forward-compat ignore.
- `OSC-V02` (`crates/sanctuary-wire/src/osc7501.rs`): Boundary & DoS cap tests — exact `4096 B` sequence admitted; `4097 B` sequence discarded whole; multi-megabyte unterminated stream stays strictly bounded in `Overflow` state and cleanly parses subsequent valid frames.
- `OSC-V03` (`crates/sanctuary-wire/src/osc7501.rs`): Negative fail-closed rejection vectors — missing/unknown `state`, malformed pairs, `progress=101`/`-1`/`abc`, `app` `> 32 B` or with `:`/`=`/space, `id` `> 128 B` / `> 8` segments / empty segment / bad chars, invalid Base64, invalid UTF-8, `title > 192 B`, `msg > 2048 B`, C0 (`0x00..=0x1F`), DEL (`0x7F`), and C1 (`U+0080..=U+009F`) control bytes in decoded text.
- `OSC-V04` (`crates/sanctuary-wire/src/osc7501.rs`): Streaming chunk-split tests (1-byte splits, split inside `ESC ] 7501 ;` and `ESC \`, interleaved non-7501 OSC `OSC 0 ; ...`, `CAN`/`SUB` aborts, `OSC 7501 ; ?` capability query).
- `OSC-V05` (`crates/sanctuary-wire/src/osc7501.rs`): Round-trip encode/parse parity, `sanitize_id`/`sanitize_text`, and `map_state_to_osc7501` precedence matrix (`security_stopped`/`error` > `blocked`/`goal_stalled` > `done` > `working`+GoalChain `progress` > `idle`).
- `OSC-V06` (`crates/sanctuary-transport/tests/osc7501.rs`): Live native PTY child emitting `OSC 7501` drives `status.program_status`, `input_state` (`Busy`/`Idle`, overriding screen heuristics), `intervention_needed` WakeHook on `blocked` (respecting dedupe), and `clear` reset.
- `OSC-V07` (`crates/sanctuary-transport/tests/osc7501.rs`): Malformed / `> 4096 B` / control-byte child `OSC 7501` frames are silently dropped while normal PTY output passes through intact.
- `OSC-V08` (`crates/sanctuary-transport/tests/osc7501.rs`): Detached native PTY replies to `OSC 7501 ; ?` with canonical `CAPABILITY_REPLY`; attached native PTY suppresses host duplicate reply.
- `OSC-V09` (`crates/sanctuary-cli/tests/cli.rs`): `--osc7501=auto` on piped stdout emits zero OSC 7501 escapes; `--osc7501=off` on PTY suppresses all OSC 7501 escapes; invalid `--osc7501=bogus` fails closed with exit code `2` (`invalid_osc7501_mode`).
- `OSC-V10` (`crates/sanctuary-cli/tests/cli.rs`): Live `attach --osc7501=on` emits deduplicated `OSC 7501` sequences (`app=sanctuary`, `id=<execution>`) reflecting state changes and ALWAYS emits `ESC ] 7501 ; state=clear ESC \` on detach and child exit.
- `OSC-V11` (`rust-test --remote work-mac`): Full workspace `lint` (`clippy -D warnings`, 0 `unsafe`/`unwrap`/`expect`/`panic`), `test`, `security` (`cargo audit`/`deny` 0/0), and `proof` (Lean 4.36.0 10/10 theorems, `0 sorry`).
