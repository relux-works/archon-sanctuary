---
name: haligward-sanctuary
description: Operate and self-manage supervised agent sessions under Haligward Sanctuary using the dynamic context-aware `haligward-sanctuary guide` command.
---

# `haligward-sanctuary` — Supervised Agent Session Host Skill

When running inside a managed session (`HALIGWARD_SESSION_EXECUTION` is set; `ARCHON_SESSION_EXECUTION` and `CURATOR_SESSION_EXECUTION` are compat fallbacks) or operating agent sessions on a machine:

## 1. Always Orient First (`guide`)

Every session dynamically describes its active access policy (`locked`, `local`, `remote`), execution mode (`headless` vs. `interactive`), enabled feature flags, and current `GoalChain` step:

```bash
haligward-sanctuary guide
```

- Always run `haligward-sanctuary guide` at session start and follow its output strictly:
  - If **Agent Self-Goals** are `ENABLED`, use `haligward-sanctuary goal set --step "<step1>" --step "<step2>"` and `haligward-sanctuary goal advance` to drive multi-step work to completion.
  - If **Agent Self-Goals** are `DISABLED`, do not invoke `goal set`; execute the active read-only goal step if one is shown.

## 2. Operator Session Lifecycle & Rules

```bash
haligward-sanctuary list
haligward-sanctuary status --execution <id>
haligward-sanctuary inspect --execution <id>
haligward-sanctuary features list | get <key> | set <key> <value>
haligward-sanctuary wait --execution <id> --timeout 30m --format text
haligward-sanctuary send --execution <id> --prompt "<arbitrary prompt>" [--urgent] [--interrupt]
haligward-sanctuary switch-mode --execution <id> --mode interactive [--interactive-backend native|tmux]
haligward-sanctuary attach --execution <id> [--interactive-backend native|tmux] [--scroll-mode native|passthrough] [--detach-key "ctrl-] d"]
haligward-sanctuary rules list | add | test
```

- **Interactive Backend Toggle & Native UX Config (`tmux` vs `native` PTY Multiplexer)**:
  - Toggle default globally: `haligward-sanctuary features set interactive_backend native` (or `tmux`; default is `tmux`), or override per command with `--interactive-backend native|tmux`.
  - Configurable native UX toggles (`haligward-sanctuary features set <key> <value>` and CLI flags `--scrollback-lines`, `--scroll-mode`, `--detach-key`):
    - `interactive_scrollback_lines`: bounded scrollback line buffer (default `50000`, lazily growing up to 16 MiB ring).
    - `interactive_scroll_mode`: `native` (default — filters alternate-screen & mouse-tracking escapes so trackpad/mouse wheel scrolls output natively while Up/Down arrows stay prompt history) or `passthrough` (raw app mouse/alt-screen sequences).
    - `interactive_detach_key`: configurable detach chord (default `ctrl-] d`, e.g. `ctrl-b d`, `ctrl-p ctrl-q`, or `none`).
  - In `native` mode, Sanctuary owns the PTY directly (zero `tmux` dependency), supports `SIGWINCH` resize and clean detach over both `host.sock` and remote TLS 1.3, and runs Tier 2 atomic bracketed paste (`\x1b[200~...\x1b[201~` + `\r`) when no `wait` subscriber is connected.
- **Tier 1 Reactive Wait (`wait`)**: Interactive sessions can run `haligward-sanctuary wait --execution <id> --timeout 30m --format text` as a background task to receive notices/WakeHooks out-of-band over `host.sock` with atomic ACK and zero TUI input-box intrusion (exits `0` on delivery, `124` on timeout). Tier 1 takes strict priority on BOTH `native` and `tmux` backends; without a live `wait` subscriber, Sanctuary falls back to Tier 2 (Empty-Input Draft Guard + atomic paste).
- **Urgent Preemption (`--urgent` / `--interrupt`)**: `--urgent` prioritizes a notice ahead of normal queued backlog and wakes `wait` subscribers immediately; `--interrupt` additionally preempts runaway headless turn descendants (`URGENT STOP`).

## 3. Two-Tier Fleet Model Hierarchy & Per-Session `ANTIGRAVITY_APP_DATA_DIR` Isolation

- **Tech Leads (`*-lead`) MUST ALWAYS run on Neon (`gemini-4-neon-xhigh`, `effort: xhigh`)**:
  - Every `agy` session under `haligward-sanctuary` MUST use an isolated per-session `ANTIGRAVITY_APP_DATA_DIR="<session_dir>/agy-app-data"` (automatically provisioned and injected by `haligward-sanctuary start`, or exported in `run_lead.sh` with `antigravity-oauth-token`, `builtin`, `bin`, `settings.json`, and `installation_id` linked/copied from the base environment). Never share a single `ANTIGRAVITY_APP_DATA_DIR` across concurrent `agy --continue` sessions.
- **Padawan Workers (`*-worker-*`) for grunt work MUST run ONLY on the latest Claude Code or latest Codex generation models**:
  - **Claude Code (`claude`) latest models only**: `claude-opus-5-5`, `claude-sonnet-5-5`, `claude-fable-5-2` (never legacy 4.x models).
  - **Codex (`codex`) latest models only**: `gpt-6-luna`, `gpt-6.1-terra`, `gpt-6.1-sol`, `gpt-6-astra`.
  - The Neon Tech Lead (`gemini-4-neon-xhigh`) supervises all padawans via `GoalChain` + `WakeHooks` and performs an adversarial line-by-line review of every padawan diff/PR before landing.

## 4. Mandatory Sanctuary Worker Launching & Repeatable Supervisor WakeHooks

- **Sanctuary-First Worker Rule**: Always launch Claude/Codex padawan workers through `haligward-sanctuary start` unless the founder explicitly requests a bare run. Never spawn raw unsupervised `claude -p` or `codex exec` background shell tasks when delegating worker slices.
- **Default-On `auto_supervisor_hook` Feature Toggle**:
  - When a Tech Lead spawns a child worker via `haligward-sanctuary start`, `haligward-sanctuary` automatically inherits the caller's `HALIGWARD_SESSION_EXECUTION` (`--supervisor <lead-id>`, `--auto-supervisor-hook=true`) and registers a **repeatable (`Once: false`)** supervisor `WakeHook` (`sup-<lead>-<worker>`) on `intervention_needed,goal_stalled,goal_completed` (`quiescent` is excluded by default to avoid routine reminder false wakeups).
- **Repeatable (`--repeatable`, default) vs. One-Shot (`--once`) Hooks**:
  - Repeatable hooks (`--repeatable`, `Once: false`, default) fire on **every** distinct occurrence of `intervention_needed` (such as a policy/safety refusal reframe), `goal_stalled`, or `goal_completed`.
  - One-shot hooks (`--once`, `Once: true`) fire once and auto-remove (pass explicit `--on quiescent` or `--once --on quiescent` for quiescence watches).

## 5. Commands

`start | serve | list | guide | status | inspect | features | wait | enqueue | send | observe | stop | request | rules | goal | hooks | reminders | model | freeze | unfreeze | switch-mode | attach`

```bash
haligward-sanctuary start --execution <id> --mode interactive --interactive-backend native --cmd "zsh" --workspace . --detach
haligward-sanctuary goal set|status|advance|complete|clear
haligward-sanctuary hooks add|subscribe-supervisor|list|remove|clear
haligward-sanctuary reminders add --execution <id> --id <id> [--every 4h|--after 15m|--on quiescent] --prompt "<message>"
haligward-sanctuary reminders list|remove|clear --execution <id>
haligward-sanctuary model set|status|revert
haligward-sanctuary freeze|unfreeze --all [--except <id>] | --execution <id>
```

- **Sanctuary Reminders Over Harness-Local Crons:** Always attach recurring or delayed agent/RSI schedules (`--every 4h`, `--after 15m`, `--on quiescent`) directly to the target execution via `haligward-sanctuary reminders add` so they persist across restarts, respect `freeze --all`, and remain harness-neutral — NEVER use harness-local `schedule`/cron tools when Sanctuary is present.

## 6. Native PTY UX

Attach prints `[haligward-sanctuary] Attached to <id> (backend=native, ...)` with the active detach chord, and `[haligward-sanctuary] Detached from <id> (session still running).` on detach. Resize follows `SIGWINCH`; the session keeps running after detach.

## 7. Compatibility With Earlier Names

- `archon-sanctuary`, `curator-session-host` and `swarma-session-host` run the same CLI.
- Environment variables resolve as `HALIGWARD_*`, then `ARCHON_*`, then `CURATOR_*`. Supervised children receive all three `*_SESSION_EXECUTION` and `*_SESSION_SELF_TOKEN` pairs.
- Home directory: `HALIGWARD_SANCTUARY_HOME`, `ARCHON_SANCTUARY_HOME`, `CURATOR_SESSION_HOST_HOME`, then an existing `~/.haligward/sanctuary`, then an existing `~/.archon/sanctuary`, otherwise a new `~/.haligward/sanctuary`.
- Unstuck rules: `HALIGWARD_UNSTUCK_CONFIG`, `ARCHON_UNSTUCK_CONFIG`, `CURATOR_UNSTUCK_CONFIG`, then the first existing file in `~/.haligward/sanctuary`, `~/.archon/sanctuary`, `~/.curator`.
- Wake hook commands receive `HALIGWARD_WAKE_*` and `ARCHON_WAKE_*`; `selection.env` carries `HALIGWARD_*` and `ARCHON_*` selection variables.
