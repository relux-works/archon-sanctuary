# CONF-001: SPEC-005 Two-Tier Delivery, Preemption, Large-Payload Framing & WakeHook Conformance Suite

<!-- axiloom-spec-sync: key=CONF-001 type=conformance state=accepted rev_no=3 rev_id=rev_igayzdm2j25h6nzzfwxz5h5v7m -->

> **Key:** `CONF-001` · **Type:** `conformance` · **State:** `accepted` · **Support:** `supported` · **Revision:** `r3` (`rev_igayzdm2j25h6nzzfwxz5h5v7m`)
> **Grounded On:** [SPEC-005](./SPEC-005.md)

Executable Conformance Vector Suite for SPEC-005 (Two-Tier Interactive Notice Delivery, Urgent Preemption, Large-Payload Framing, and Quiescence/WakeHooks).

Vector Matrix (internal/sessionhost/delivery_conformance_test.go, internal/runner/runner_test.go, internal/sessionhost/wakehooks_test.go):
- V1 (AS-DELIV-001/002 Positive): Live `wait` subscriber receives queued & newly enqueued notices over `host.sock`, ACKs with `delivery_id`, atomically dequeues items, invokes tmux 0 times.
- V2 (AS-DELIV-002 Negative): `wait` subscriber disconnects before sending `WaitAck` -> items remain in `PendingInteractive`, subscriber count drops to 0, Tier 2 fallback flushes cleanly.
- V3 (AS-DELIV-001/002 Boundary): `wait` timeout returns deterministic `timeout` code without mutating queue; >=1 concurrent `wait` connections do not starve `status`/`enqueue` RPCs.
- V4 (AS-DELIV-003/004 Positive/Negative): Tier 2 Empty-Input Draft Guard defers on `>`, `❯`, `›` user text, multiline text, generating spinners, modal dialogs; flushes via `PasteMessage` (`tmux load-buffer -b sanctuary-<id> -` + `tmux paste-buffer -d -p`) when empty, never char-by-char `send-keys -l`.
- V5 (AS-DELIV-005 Positive): `--urgent` places item ahead of queued normal backlog in both `PendingInteractive` and headless `Records` while preserving monotonic `Sequence` (`1..N`) and runner sequential write invariant; wakes live `wait` subscriber immediately.
- V6 (AS-DELIV-005 Positive/Negative): `--interrupt` preempts runaway headless descendant processes via bounded signal escalation without killing runner loop PID, delivers urgent notice cleanly, emits `Escape` on bare interactive TUI, and refuses under `AccessLocked` / defers under `Frozen`.
- V7 (AS-DELIV-006 Positive/Boundary): 16 KiB-24 KiB single-line JSON notice writes cleanly through runner (`MaxWrite = 32768`), applies with `fence: open`, and reconciles across >4 KiB chunks.
- V8 (AS-DELIV-007 Positive/Negative): `StepGoal` suppresses `WakeEventQuiescent` during `waiting_grace_period`, fires once per step after grace elapses (including when background tasks drop to 0), and distinguishes repeatable vs one-shot `intervention_needed` WakeHooks.
