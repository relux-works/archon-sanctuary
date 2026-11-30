---
name: session-host
description: Operate and self-manage supervised agent sessions under Haligward Sanctuary; `curator-session-host` is a backwards-compatible alias of `haligward-sanctuary`.
---

# `curator-session-host` — compatibility alias

The canonical command and skill are [`haligward-sanctuary`](../haligward-sanctuary/SKILL.md). `curator-session-host` still runs the same CLI, and `ARCHON_*` / `CURATOR_*` environment variables remain accepted after `HALIGWARD_*`.

At session start, orient with:

```bash
haligward-sanctuary guide
```

Follow its output strictly, including whether agent self-goals are enabled.
