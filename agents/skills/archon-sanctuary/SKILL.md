---
name: archon-sanctuary
description: Operate and self-manage supervised agent sessions under archon-sanctuary using the dynamic context-aware `archon-sanctuary guide` command.
---

# `archon-sanctuary` — Supervised Agent Session Host Skill

When running inside a managed session (`ARCHON_SESSION_EXECUTION` or `CURATOR_SESSION_EXECUTION` is set) or operating agent sessions on a machine:

## 1. Always Orient First (`guide`)

Every session dynamically describes its active access policy (`locked`, `local`, `remote`), execution mode (`headless` vs. `interactive` tmux), enabled feature flags, and current `GoalChain` step:

```bash
archon-sanctuary guide
```

- Always run `archon-sanctuary guide` at session start and follow its output strictly:
  - If **Agent Self-Goals** are `ENABLED`, use `archon-sanctuary goal set --step "<step1>" --step "<step2>"` and `archon-sanctuary goal advance` to drive multi-step work to completion.
  - If **Agent Self-Goals** are `DISABLED`, do not invoke `goal set`; execute the active read-only goal step if one is shown.

## 2. Operator Session Lifecycle & Rules

```bash
archon-sanctuary list
archon-sanctuary status --execution <id>
archon-sanctuary send --execution <id> --prompt "<arbitrary prompt>"
archon-sanctuary switch-mode --execution <id> --mode interactive
archon-sanctuary attach --execution <id>
archon-sanctuary rules list | add | test
```
