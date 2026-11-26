---
name: curator-session-host
description: Operate and self-manage agent sessions under curator-session-host using the dynamic context-aware `curator-session-host guide` command.
---

# `curator-session-host` — Agent & Operator Skill

When running inside a managed session (`CURATOR_SESSION_EXECUTION` is set) or operating agent sessions on a machine:

## 1. Always Orient First (`guide`)

Every session dynamically describes its active access policy (`locked`, `local`, `remote`), execution mode (`headless` vs. `interactive` tmux), enabled feature flags, and current `GoalChain` step:

```bash
curator-session-host guide
```

- Always run `curator-session-host guide` at session start and follow its output strictly:
  - If **Agent Self-Goals** are `ENABLED`, use `curator-session-host goal set --step "<step1>" --step "<step2>"` and `curator-session-host goal advance` (authenticated automatically via `CURATOR_SESSION_SELF_TOKEN`) to drive multi-step work to completion.
  - If **Agent Self-Goals** are `DISABLED`, do not invoke `goal set`; execute the active read-only goal step if one is shown.

## 2. Operator Session Lifecycle & Rules

```bash
curator-session-host list
curator-session-host status --execution <id>
curator-session-host send --execution <id> --prompt "<arbitrary prompt>"
curator-session-host switch-mode --execution <id> --mode interactive
curator-session-host attach --execution <id>
curator-session-host rules list | add | test
```
