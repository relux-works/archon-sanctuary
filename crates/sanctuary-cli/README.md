# haligward-sanctuary (Rust CLI)

The binary uses the pinned `sanctuary-transport`, `sanctuary-store`, and
`sanctuary-wire` APIs. Both Go-style `-execution seat` and `--execution=seat`
flags are accepted. Boolean values use Go syntax (`--urgent`,
`--auto-supervisor-hook=false`); durations accept compound Go units.

Commands: `start`, `serve`, `up`, `list`, `doctor`, `guide`, `status`, `inspect`,
`features`, `wait`, `enqueue`/`send`, `observe`, `stop`, `request`, `rules`, `goal`,
`hooks`, `reminders`, `model`, `freeze`, `unfreeze`, `switch-mode`, `attach`, and
internal `__nop-runner`. Run `guide` without an execution for offline usage.

`wait` exits 0 after acknowledged delivery, 124 on timeout, 1 on host failure,
and 2 on invalid arguments. `doctor` exits 0 when its findings satisfy the
selected gate, 1 for errors (also warnings under `--strict`), and 2 for invalid
arguments. Reminder intervals between zero and one second are refused.

Explicit `--home` confines socket resolution to that home. Otherwise the store
owns home/shared-socket discovery. Compatibility environment variables use
`HALIGWARD_*`, then `ARCHON_*`, then `CURATOR_*` precedence.

Native attach uses safe nix termios with RAII restoration, a cancellable input
reader, SIGWINCH updates, incremental scroll/detach filters, and bounded DEC 2026
coalescing (16 ms ordinary frames, 48 ms synchronized hold, 256 KiB sync cap).
The default detach chord is `ctrl-] d`; doubling the prefix sends it literally.

Two Go driver options (`--native-release` and `--codex-policy`) have no fields in
the pinned `HostConfig`. The CLI safely re-execs with a private provider context,
then bridges the provider's `driver --config` / `--permission-policy` argv before
execing the configured provider. Transport still owns provider framing and
response deadlines. Detached-child environment scrubbing also uses safe exec
rather than process-global environment mutation.

Tests use fresh `/tmp` tempdirs and newly allocated PTYs. CLI/format/config
checks run against the current stubs; real host/attach/detach behavior is checked
by the explicitly invoked conformance suite after transport is merged.
