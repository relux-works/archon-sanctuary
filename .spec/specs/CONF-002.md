# CONF-002: SPEC-006 InteractiveBackend, Native PTY Multiplexer, Streaming Attach & Feature Toggle Conformance Suite

<!-- axiloom-spec-sync: key=CONF-002 type=conformance state=accepted rev_no=4 rev_id=rev_57fjs4rxzum574kbjgteekj3sq -->

> **Key:** `CONF-002` · **Type:** `conformance` · **State:** `accepted` · **Support:** `supported` · **Revision:** `r4` (`rev_57fjs4rxzum574kbjgteekj3sq`)
> **Grounded On:** [SPEC-006](./SPEC-006.md)

Executable Conformance Vector Suite for SPEC-006 (InteractiveBackend Abstraction, Native PTY Multiplexer, Streaming Attach/Resize/Detach, and interactive_backend Feature Toggle).

Vector Matrix (internal/sessionhost/interactive_backend_conformance_test.go):
- V1 (AS-IBACK-001 Positive/Negative): Feature toggle `interactive_backend` persistence in config.json, resolution precedence (CLI flag > persisted state > global config > default "tmux"), and fail-closed `unsupported_interactive_backend` on invalid values.
- V2 (AS-IBACK-002/003 Positive): `TmuxBackend` wraps `TmuxDriver` cleanly with zero regression on Tier 2 atomic paste and Empty-Input Draft Guard.
- V3 (AS-IBACK-004 Positive): `NativeBackend` spawns child on real OS PTY master fd (`setsid`, zero tmux), updates bounded raw replay buffer + ANSI/VT virtual screen (`vtScreen`) stripping SGR/CSI/OSC escapes for clean `CaptureScreen()`, survives client disconnect, and stops cleanly.
- V4 (AS-IBACK-006 Positive/Negative): On `native` backend, Tier 1 `haligward-sanctuary wait` takes strict priority (0 PTY master writes while waiter connected); on Tier 2 fallback, Empty-Input Draft Guard defers when prompt holds unsent draft text, and writes atomic bracketed paste (`\x1b[200~...\x1b[201~` + `\r`) when empty.
- V5 (AS-IBACK-005 Positive/Negative): Streaming `attach` over both `host.sock` (PeerUID) and remote TLS 1.3 (Ed25519): bidirectional input/output, `SIGWINCH` `Resize` updating PTY `TIOCGWINSZ`, detach filter (`Ctrl-] d` + doubled prefix literal), re-attach replay restoration without terminal corruption, and `AccessLocked` / `ExternalAttach=false` refusal (`access_locked`).
- V6 (AS-IBACK-005 Positive): `MakeRaw` + `RestoreTerm` termios round-trip restoration verified against a real PTY fd.
