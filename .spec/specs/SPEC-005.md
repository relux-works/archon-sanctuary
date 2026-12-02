# SPEC-005: Two-Tier Interactive Notice Delivery (Out-of-Band Wait + Atomic Tmux Paste-Buffer), Urgent Preemption, and Large-Payload Framing

<!-- axiloom-spec-sync: key=SPEC-005 type=spec state=accepted rev_no=2 rev_id=rev_wmy3ao2wbhi47gfpyjm6xo2t7e -->

> **Key:** `SPEC-005` · **Type:** `spec` · **State:** `accepted` · **Support:** `supported` · **Revision:** `r2` (`rev_wmy3ao2wbhi47gfpyjm6xo2t7e`)
> **Grounded On:** [AXIOM-001](./AXIOM-001.md)
> **Supports:** [CONF-001](./CONF-001.md)

1. Abstract, Scope & Non-Goals
This specification defines the Two-Tier Interactive Notice Delivery architecture, Priority/Urgent Preemption (--urgent, --interrupt), Large-Payload Runner Framing (16 KiB-32 KiB), and Quiescence/Repeatable WakeHook invariants for Haligward Sanctuary (swarma-session-host / haligward-sanctuary). Non-goals: replacing runner process isolation (AXIOM-001), expanding localipc.MaxFrame past 64 KiB, or mutating unmanaged sibling sessions without explicit operator targeting.

2. Terminology & Numbered Rule Inventory
- AS-DELIV-001 (state: decided): Tier 1 Out-of-Band Socket Channel. The host MUST expose a blocking Unix-socket control operation ("wait") via `haligward-sanctuary wait --execution <id> [--timeout <dur>] [--format json|text]`. While >=1 live `wait` subscriber is connected to `host.sock`, `FlushInteractiveQueue` MUST deliver queued notices exclusively over `host.sock` and MUST NOT invoke `tmux` (`CapturePane`, `SendKeys`, or `PasteMessage`).
- AS-DELIV-002 (state: decided): Two-Phase Atomic ACK & Unacked Fallback. Upon delivering a batch of `PendingInteractive` items with a unique `delivery_id` to a live `wait` subscriber, the host MUST retain those items in durable state until the subscriber transmits a matching `WaitAck{delivery_id}` on the same connection. Upon receiving a valid ACK, the host MUST atomically remove only the acknowledged item IDs and persist `state.json`; the CLI MUST print the delivered batch to stdout and exit 0. If the subscriber disconnects or times out before ACKing, the host MUST NOT dequeue the items, MUST unregister the dead subscriber, and MUST allow Tier 2 fallback once 0 live subscribers remain.
- AS-DELIV-003 (state: decided): Tier 2 Atomic Paste & Elimination of Char-by-Char Message Typing. When 0 live `wait` subscribers are connected, `OSTmuxDriver` MUST NOT use `tmux send-keys -l` for message payloads. Message payloads MUST be loaded via stdin into a uniquely named tmux buffer (`tmux load-buffer -b sanctuary-<id> -`), pasted atomically with bracketed paste and auto-delete (`tmux paste-buffer -d -p -b sanctuary-<id> -t <session>`), settled, submitted with `Enter`, and verified via `CapturePane` submission probe (re-sending `Enter` up to 2 times if the prompt still holds the tail snippet).
- AS-DELIV-004 (state: decided): Empty-Input Draft Guard. Before any Tier 2 tmux message delivery, the host MUST inspect the bottom prompt region (`>`, `❯`, `›`, stripping right-sidebars) via `CapturePane`. If the agent is generating, a modal dialog is open, or human draft text is present in the prompt box (single-line or multi-line), delivery MUST be deferred with items retained in `PendingInteractive`.
- AS-DELIV-005 (state: decided): Priority & Urgent Preemption (--urgent / --interrupt). `Notice` and `InteractiveQueueItem` MUST support `urgent` priority and `Notice` MUST support `interrupt` preemption (`interrupt: true` implies `urgent: true`). Urgent items MUST be inserted ahead of all queued normal items (FIFO among urgent items) while keeping persisted `Records` sequences strictly monotonic (`1..N`) and immutable for already-issued (`unknown`/`applied`) records. Urgent enqueue MUST wake live `wait` subscribers immediately. Explicit `--interrupt` MUST preempt runaway headless turn descendants (`goal.ListDescendantPIDs(runnerPID)`) via bounded `SIGINT` -> `SIGTERM` -> `SIGKILL` escalation WITHOUT terminating the runner loop PID itself; in interactive bare-TUI mode (0 live `wait` subscribers) `--interrupt` MUST emit `Escape` to cancel active generation before front-of-queue delivery. Both flags MUST enforce `AccessLocked`/`ExternalPrompt` and `Frozen` holds.
- AS-DELIV-006 (state: decided): Large-Payload Framing (16 KiB-32 KiB). `runner.Server.write` MUST admit valid writes up to `runner.MaxWrite = 32768` bytes (matching `host.go` notice limits and fitting base64-encoded inside `localipc.MaxFrame = 65536`). Fixture delivery and `reconcileAppliedFixtureRecords` MUST read runner output across chunk boundaries (`OutputChunk = 4096`) starting from `BaseOffset` until `AtTail` or `Applied`, and `cmd/session-fixture` MUST support lines >=32 KiB so 16 KiB+ notices apply cleanly with `fence: open` (never `fence: unknown`).
- AS-DELIV-007 (state: decided): Quiescence & Repeatable WakeHooks. `goal.AddBackgroundTask` transitioning registered tasks from >0 to 0 on an active goal MUST seed `IdleSince` to start the grace clock. `StepGoal` MUST suppress `WakeEventQuiescent` during `waiting_grace_period` and `nudge_cooldown`, and MUST fire `WakeEventQuiescent` once per `(goal_id, step_index)` upon reaching true quiescence after `GraceMs` elapses. `StepGoal` MUST also fire `WakeEventGoalCompleted` on transition into `StatusSatisfied` or `StatusCompleted`. Repeatable (`Once: false`) WakeHooks MUST fire on every distinct trigger key; one-shot (`Once: true`) hooks MUST auto-remove after firing once.
- AS-DELIV-008 (state: decided): Guide Documentation. `RenderGuide` MUST document `haligward-sanctuary wait` (Tier 1 reactive wake), Tier 2 fallback, and `--urgent`/`--interrupt` preemption.

3. State Machine, Three-Valued Verdict Semantics & Data Model
- Verdicts: Admit (valid PeerUID, non-frozen, open access/feature policy, valid schema -> deliver/enqueue), Refuse (deterministic closed codes: `stale_session`, `host_unavailable`, `access_locked`, `invalid_notice`, `invalid_request`, `write_refused`, `timeout`), Close (corrupt state, dead runner, or lost write receipt -> `fence: unknown`, fail closed).
- Wait FSM: `connecting` -> `waiting` -> (`delivering` -> `acked` [dequeue + exit 0] | `unacked_disconnect` [retain + unregister]) | `timeout` [exit 124] | `closed` [host shutdown].
- Frozen invariant: While `State.Frozen == true`, neither Tier 1 `wait` nor Tier 2 `paste-buffer` nor `--interrupt` signals may fire; urgent items remain ordered at the front of the queue until `Unfreeze`.

4. Wire / CLI / Config / Registry Contract
- Control socket ops on `host.sock` (JSON line frames bounded by `localipc.MaxFrame = 64 KiB`, `DisallowUnknownFields`):
  - `Request`: adds `wait_timeout_ms` (`int64, omitempty`), `Notice.urgent` (`bool, omitempty`), `Notice.interrupt` (`bool, omitempty`).
  - `Response`: adds `wait_delivery` (`*WaitDelivery, omitempty`), `interrupted_pids` (`[]int, omitempty`).
  - `WaitAck`: `{"delivery_id":"<id>"}` sent by `wait` client on the same Unix socket after receiving `WaitDelivery`.
  - Wait connections MUST use an independent subscriber cap so blocking waiters NEVER starve short RPC `slots`.
- CLI:
  - `haligward-sanctuary wait [--execution <id>] [--timeout <dur>] [--format json|text]` (exit 0 on delivery+ACK, exit 124 on timeout, exit 1 on host error, exit 2 on invalid args).
  - `haligward-sanctuary enqueue|send ... [--urgent] [--interrupt]`.

5. Honest Threat Model, Security & Access Control Invariants
- Kernel `PeerUID` equality (`uid == os.Getuid()`) enforced on every `host.sock` `wait` and `enqueue` connection.
- Buffer names sanitized to `[A-Za-z0-9._-]` (`sanctuary-<id>`); payloads piped strictly over stdin to `tmux load-buffer -b <buf> -` (never interpolated into a shell command string -> zero shell injection).
- `--interrupt` MUST NEVER signal PID <= 1, the host daemon PID, or `runnerPID` itself — ONLY verified descendants of `runnerPID`.
- `AccessLocked` and `Features.ExternalPrompt == false` MUST refuse external `--urgent`/`--interrupt` enqueues with `access_locked`.

6. Conformance Matrix, Vector Suites & Mutation/Race Gates
- Linked executable suite `CONF-001` (`internal/sessionhost/delivery_conformance_test.go`, `internal/runner/runner_test.go`, `internal/sessionhost/wakehooks_test.go`):
  - V1: Tier 1 `wait` blocks, wakes immediately on enqueue/WakeHook, prints JSON/text, ACKs, atomically dequeues, 0 tmux calls.
  - V2: Tier 1 `wait` disconnect without ACK retains items and allows Tier 2 fallback.
  - V3: Tier 1 `wait` timeout exits cleanly (`timeout`) without mutating queue; wait does not starve concurrent `status`/`enqueue` RPCs.
  - V4: Tier 2 Empty-Input Draft Guard defers on `>`, `❯`, `›` user drafts, multiline drafts, right-sidebar panes, generating spinners, and modals; flushes atomically via `load-buffer`/`paste-buffer` when empty.
  - V5: `--urgent` preempts normal backlog in both `PendingInteractive` and headless `Records` while maintaining monotonic `Sequence` and runner write sequence invariants.
  - V6: `--interrupt` terminates runaway headless descendant process without killing runner loop, delivers urgent notice immediately, and respects `AccessLocked` & `Frozen`.
  - V7: 16 KiB+ (e.g. 20 KiB) single-line JSON notice writes cleanly through runner and fixture, applies with `fence: open`, and reconciles across >4 KiB chunks.
  - V8: Quiescence grace-period suppression + post-grace `WakeEventQuiescent` firing + repeatable vs one-shot `intervention_needed` WakeHooks.
- Gates: `go vet ./...`, `go test -race -count=1 ./...` on build host, disposable tmux live E2E smoke test, `axiloom validate --strict` (0/0).
