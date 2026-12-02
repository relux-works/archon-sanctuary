<!-- axiloom-spec-sync: key=SPEC-003 type=spec state=accepted rev_no=5 rev_id=rev_hpdnxqh66najygrhgr7c7amty4 -->

> **Key:** `SPEC-003` · **Type:** `spec` · **State:** `accepted` · **Support:** `supported` · **Revision:** `r5` (`rev_hpdnxqh66najygrhgr7c7amty4`)
> **Grounded On:** [AXIOM-001](./AXIOM-001.md)
> **Supports:** [CONF-003](./CONF-003.md), [REG-001](./REG-001.md), [SPEC-009](./SPEC-009.md)

# SPEC-003: Quiescence-Aware GoalChains, Hot-Reloadable Auto-Unstuck, Reminders, Dual-Mode Switch, Freeze/Unfreeze & 3-Mode Access Control

## 1. Abstract, Scope & Non-Goals
This specification defines the supervision control plane of Haligward Sanctuary: True Quiescence detection (`NI-4`), ordered multi-step `GoalChain` continuation and self-goal authorization, periodic/one-shot/event-triggered `Reminders` with latest-wins coalescing, hot-reloadable `Auto-Unstuck` rules, `headless` <-> `interactive` dual-mode switching, dynamic model/reasoning self-switch (`model.set`/`model.revert`), fleet `freeze`/`unfreeze`, and the 3-mode access ceiling (`locked` < `local` < `remote`).

The key words `MUST`, `MUST NOT`, `REQUIRED`, `SHALL`, `SHOULD`, and `MAY` are to be interpreted as described in RFC 2119 and RFC 8174.

**Non-Goals & Out-of-Scope Boundaries:** Harness-specific flag translation for `model.set` or `up` belongs to an out-of-scope `RuntimeProvider` (`SPEC-009`). Host VPN/network switching is external; `freeze`/`unfreeze` solely halts Sanctuary-managed activity cleanly during host transitions.

## 2. Terminology & Numbered Rule Inventory
- `HS-SUP-001` (`decided`): **True Quiescence (NI-4):** A session is truly quiescent iff `InputState == idle` AND `(CountDescendantProcesses(RunnerPID) + activeBackgroundTasks == 0)` continuously for `>= GraceMs` (default `500ms`). Goal continuation nudges and step transitions MUST NOT fire while descendant work is active.
- `HS-SUP-002` (`decided`): **Multi-Step `GoalChain`:** A `Goal` carries ordered `Steps[]`, `CurrentIndex`, `GraceMs` (default `500`), and `MaxNudges` (default `10`). Each step MAY attach an external predicate (`CheckCmd` or board story check). Advancing an active step MUST fail closed (`goal_predicate_unmet:<reason>`) if its predicate fails, transition to the next step on quiescence, or mark the chain `satisfied`/`completed` on the final step.
- `HS-SUP-003` (`decided`): **Self-Goal Token Auth:** Injected 128-bit hex `HALIGWARD_SESSION_SELF_TOKEN` (compat: `ARCHON_SESSION_SELF_TOKEN`, `CURATOR_SESSION_SELF_TOKEN`) MUST be compared in constant time (`subtle.ConstantTimeCompare`). When `features.agent_self_goals == true`, self-goal RPCs (`goal.set`, `goal.advance`, `goal.clear`) MUST succeed even in `access_mode = locked`.
- `HS-SUP-004` (`decided`): **Reminders & Latest-Wins Coalescing:** Reminders support periodic (`every_seconds`), one-shot (`after_seconds`, forces `once=true`), or event-triggered (`trigger_event`). Pending interactive reminders (`reminder:<id>`) and headless reminders (`rem-<id>-*`) MUST coalesce latest-wins in place without accumulating duplicate queued items.
- `HS-SUP-005` (`decided`): **Hot-Reloadable Auto-Unstuck:** Rule configs (`HALIGWARD_UNSTUCK_CONFIG` > `ARCHON_UNSTUCK_CONFIG` > `CURATOR_UNSTUCK_CONFIG` > `~/.haligward/sanctuary/unstuck.{json,toml}`) MUST hot-reload via `(mtime, size)` stat checks, enforcing per-rule cooldowns and `MaxRetries` ceilings.
- `HS-SUP-006` (`decided`): **Dual-Mode Switch:** `switch_mode` MUST transition between `headless` and `interactive` (`native` default | `tmux`) while preserving `GoalChain`, `Reminders`, `WakeHooks`, and `Selection`.
- `HS-SUP-007` (`decided`): **Dynamic Model/Reasoning Self-Switch:** `model.set` MUST validate vendor/model/reasoning, save `SavedSelection` when `--revert-on goal_step|quiescent` is armed, and automatically restore `SavedSelection` on the armed event or explicit `model.revert`.
- `HS-SUP-008` (`decided`): **Fleet Freeze & Unfreeze:** `freeze` MUST record `PreFreezeFence`, set `Frozen = true`, halt supervision tickers/GoalChain/Reminders/WakeHooks, suspend tracked process groups, and persist state; `unfreeze` MUST resume processes, restore `PreFreezeFence`, and flush deferred events.
- `HS-SUP-009` (`decided`): **3-Mode Access Control Ceiling:** Access modes form a strict rank `locked (1) < local (2) < remote (3)`. Sessions MUST NOT exceed the global `features.json` ceiling (`access_exceeds_global_ceiling`). A session started in `locked` mode MUST remain immutably locked (`locked_access_immutable`). `remote` mode MUST require mutual TLS 1.3 with Ed25519 `authorized_keys`.
- `HS-SUP-010` (`decided`): **Feature Flag Governance:** Global feature toggles (`auto_unstuck`, `wake_hooks`, `reminders`, `model_switch`, `agent_self_goals`, `external_prompt`, `auto_supervisor_hook`, `interactive_backend`, `interactive_scrollback_lines`, `interactive_scroll_mode`, `interactive_detach_key`) MUST fail closed on unknown keys (`unsupported_feature_key`) or out-of-range values (`invalid_feature_value`).

## 3. State Machine, Verdict Semantics & Data Model
- **`Goal.State`:** `inactive -> active -> satisfied|completed|exhausted` (`exhausted` when `nudges_sent >= MaxNudges`).
- **`GoalStep.State`:** `pending -> active -> satisfied`.
- **`AccessMode`:** `locked` (external prompts refused `access_locked`; self-goal allowed if enabled) | `local` (Unix IPC + peercred) | `remote` (TLS 1.3 + Ed25519 client cert).
- **`Frozen`:** `false -> true (Freeze)` -> `false (Unfreeze)`.

## 4. Closed Wire / CLI / Config Contract & Deterministic Refusal Codes
- **Refusal Codes:** `access_locked`, `locked_access_immutable`, `unsupported_access_mode`, `access_exceeds_global_ceiling`, `unsupported_feature_key`, `invalid_feature_value`, `invalid_goal_objective`, `goal_not_active`, `goal_predicate_unmet:<reason>`, `invalid_reminder`, `invalid_reminder_id`, `invalid_reminder_schedule`, `invalid_unstuck_rule`, `invalid_unstuck_action`, `invalid_unstuck_regex`, `invalid_unstuck_limits`, `invalid_model_selection`, `invalid_revert_event`, `unsupported_execution_mode`, `remote_access_not_enabled`, `unauthorized_ed25519_key`.

## 5. Honest Threat Model & Security Invariants
- **Privilege Escalation Prevention:** An agent inside a `locked` session MUST NOT lift its own access mode or bypass `external_prompt=false`. Self-goal tokens grant ONLY `goal.*` operations on the agent's own session.
- **Unbounded Nudge Loops:** `MaxNudges` caps automated continuation; hitting `MaxNudges` transitions `Goal.State = exhausted` and fires `goal_stalled` to the supervisor instead of burning tokens infinitely.
- **Remote Exposure:** `remote` mode refuses startup if `authorized_keys` is missing/empty (`no_authorized_keys`) or non-Ed25519 (`client_key_not_ed25519`).

## 6. Conformance Matrix & Verification Gates
| Rule IDs | Verification Target | Conformance Suite |
|---|---|---|
| `HS-SUP-001..003` | `internal/goal/goal_test.go`, `internal/sessionhost/story003_test.go` | `CONF-003` |
| `HS-SUP-004..008` | `internal/unstuck/unstuck_test.go`, `internal/sessionhost/{reminders,freeze,model_switch}_test.go` | `CONF-003` |
| `HS-SUP-009..010` | `internal/sessionhost/{server,haligward_compat}_test.go` | `CONF-003` |
- Gate: `go vet ./... && go test -race -count=1 ./internal/goal/... ./internal/unstuck/... ./internal/sessionhost/...`.
