<!-- axiloom-spec-sync: key=SPEC-004 type=spec state=accepted rev_no=2 rev_id=rev_64y2rk2ebg2wb7safinv66jbp4 -->

> **Key:** `SPEC-004` · **Type:** `spec` · **State:** `accepted` · **Support:** `supported` · **Revision:** `r2` (`rev_64y2rk2ebg2wb7safinv66jbp4`)
> **Grounded On:** [AXIOM-001](./AXIOM-001.md)
> **Supports:** [CONF-003](./CONF-003.md), [REG-001](./REG-001.md)

# SPEC-004: Supervisor Escalation Subscriptions (WakeHooks), Modal Dialog Scanning & Refusal Auto-Reframe

## 1. Abstract, Scope & Non-Goals
This specification defines Sanctuary's event-driven supervisor escalation layer (`WakeHooks`), interactive screen readiness & modal dialog scanning (`IsInputReady`, `ExtractActiveStatusWindow`, `ExtractModalTailWindow`), the 8 built-in `Auto-Unstuck` rules (including modal navigation and defensive security-review refusal auto-reframe), and bounded exhaustion escalation.

The key words `MUST`, `MUST NOT`, `REQUIRED`, `SHALL`, `SHOULD`, and `MAY` are to be interpreted as described in RFC 2119 and RFC 8174.

**Non-Goals & Out-of-Scope Boundaries:** Supervisor decision-making, task delegation, and multi-agent routing policies live in external orchestrators/leads (out of scope). Sanctuary guarantees deterministic detection, deduplicated notification delivery, and bounded retry without blocking host shutdown.

## 2. Terminology & Numbered Rule Inventory
- `HS-WAKE-001` (`decided`): **Closed Wake Event Set:** WakeHooks support exactly 6 events: `quiescent`, `goal_step`, `goal_completed`, `goal_stalled`, `unstuck`, and `intervention_needed` (accepted alias: `supervisor_required`). Unknown events MUST be refused with `invalid_wake_hook`.
- `HS-WAKE-002` (`decided`): **Default Repeatable Supervisor Events:** `DefaultSupervisorWakeEvents` MUST equal `["intervention_needed", "goal_stalled", "goal_completed"]`. Standing repeatable hooks (`--repeatable` / `Once: false`) and `auto_supervisor_hook` (`sup-<parent>-<self>`) MUST exclude `quiescent` by default to prevent false wakeups on routine reminders; `quiescent` MUST remain explicitly opt-in (`--on quiescent` or `--once --on quiescent`).
- `HS-WAKE-003` (`decided`): **Deduplication & Repeatable vs One-Shot:** Every WakeHook MUST deduplicate identical events via `LastTriggerKey`. One-shot hooks (`Once: true`) MUST remove themselves atomically upon successful delivery; repeatable hooks (`Once: false`) MUST remain registered across distinct occurrences.
- `HS-WAKE-004` (`decided`): **Cross-UID & Multi-Target Delivery:** WakeHooks MUST support `TargetExecution` (with optional explicit cross-UID `TargetSocket`), `TmuxSession` (preferring host UDS first and respecting frozen markers), and `Command` (`sh -c`, 5s timeout, exporting `HALIGWARD_WAKE_*` and compat `ARCHON_WAKE_*`).
- `HS-WAKE-005` (`decided`): **Empty-Input Draft Guard & Modal Detection (`IsInputReady`):** Inspecting the last 30 screen lines MUST classify: modal overlays (`enter to confirm`, `enter to select`, `↑/↓ to navigate`, `enter continue · esc skip`, `safeguards flagged this session`, `☐ model switch`) -> `modal_menu`; active generation indicators (`esc to cancel`, `esc to interrupt`, `ctrl+c to interrupt`, `running command...`, `● running (`, braille spinners) -> `agent_generating`; prompt markers (`>`/`❯`/`›`) with user draft -> `user_typing` / `user_typing_multiline`; empty prompt -> `input_empty`.
- `HS-WAKE-006` (`decided`): **Dual-Window Unstuck Evaluation:** When `input_empty`, Sanctuary MUST scan `ExtractActiveStatusWindow` (up to 6 non-markdown lines above prompt). When `modal_menu` or `no_prompt_found`, Sanctuary MUST scan `ExtractModalTailWindow` (last 16 non-empty lines) in `onlyModal = true` mode matching strictly rules with `MatchWhenModal`, `ActionKeys`, or `ActionNotifySupervisor`.
- `HS-WAKE-007` (`decided`): **8 Built-In Unstuck Rules:** Implementations MUST ship built-in rules covering model-switch/update modals (`codex-stay-on-model`, `codex-update-skip`), workspace trust & safeguard modals (`claude-workspace-trust-confirm`, `claude-safeguard-flag-stay`, `workspace-trust-confirm`), transient stream drops (`transient-stream-drop-retry`), defensive audit refusal reframe (`security-review-refusal-reframe`, `MaxRetries: 1`, `NotifySupervisor: true`), and generic system dialogs (`harness-system-dialog`).
- `HS-WAKE-008` (`decided`): **Exhaustion Escalation:** When a matched rule reaches `count >= MaxRetries`, Sanctuary MUST emit a one-time `ActionNotifySupervisor` (`Exhausted: true`) firing both `unstuck` and `intervention_needed` so the supervising lead intervenes cleanly.

## 3. State Machine, Verdict Semantics & Data Model
- **Screen Readiness State:** `agent_generating` | `user_typing` | `user_typing_multiline` | `modal_menu` | `no_prompt_found` | `input_empty`.
- **WakeHook Lifecycle:** `Registered -> Fired(dedup by LastTriggerKey) -> [Removed if Once | Active if !Once]`.
- **Verdict Semantics:** `Admit` (valid event + valid target + `wake_hooks` enabled); `Refuse` (`wake_hooks_disabled`, `invalid_wake_hook`, `invalid_wake_hook_target`); `Close` (one-shot hook removed after delivery or explicit `hook.remove`/`hook.clear`).

## 4. Closed Wire / CLI / Config Contract & Deterministic Refusal Codes
- **UDS Ops:** `hook.add`, `hook.list`, `hook.remove`, `hook.clear`.
- **CLI:** `haligward-sanctuary hooks add|subscribe-supervisor|list|remove|clear`, `rules list|add|test`.
- **Refusal Codes:** `wake_hooks_disabled`, `invalid_wake_hook`, `invalid_wake_hook_target`, `invalid_unstuck_rule`, `invalid_unstuck_action`, `invalid_unstuck_regex`, `invalid_unstuck_limits`.

## 5. Honest Threat Model & Security Invariants
- **Draft Preservation:** Sanctuary MUST NEVER inject reminders, nudges, or WakeHook text into an interactive terminal while a human operator is mid-draft (`user_typing*`) or while an agent is actively generating (`agent_generating`).
- **Bounded Command Execution:** Command-target WakeHooks MUST enforce a hard 5-second timeout and MUST NOT block host shutdown or freeze transitions.
- **No Unbounded Reframe Loops:** `security-review-refusal-reframe` is strictly bounded to `MaxRetries = 1`, escalating to `intervention_needed` on repeat refusal rather than looping.

## 6. Conformance Matrix & Verification Gates
| Rule IDs | Verification Target | Conformance Suite |
|---|---|---|
| `HS-WAKE-001..004` | `internal/sessionhost/wakehooks_test.go`, `internal/sanctuarycli/hooks_defaults_test.go` | `CONF-003` |
| `HS-WAKE-005..008` | `internal/unstuck/unstuck_test.go`, `internal/sessionhost/reminders_test.go` | `CONF-003` |
- Gate: `go vet ./... && go test -race -count=1 ./internal/unstuck/... ./internal/sessionhost/... ./internal/sanctuarycli/...`.
