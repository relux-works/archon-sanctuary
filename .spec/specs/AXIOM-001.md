<!-- axiloom-spec-sync: key=AXIOM-001 type=axiom state=accepted rev_no=3 rev_id=rev_vznovwnt3eaiqbqotbc7ymx7ei -->

> **Key:** `AXIOM-001` · **Type:** `axiom` · **State:** `accepted` · **Support:** `supported` · **Revision:** `r3` (`rev_vznovwnt3eaiqbqotbc7ymx7ei`)
> **Supports:** [SPEC-001](./SPEC-001.md), [SPEC-003](./SPEC-003.md), [SPEC-004](./SPEC-004.md), [SPEC-005](./SPEC-005.md), [SPEC-006](./SPEC-006.md), [SPEC-007](./SPEC-007.md), [SPEC-010](./SPEC-010.md), [SPEC-011](./SPEC-011.md), [SPEC-012](./SPEC-012.md)

# AXIOM-001: Independent Session Host and Runner Process Boundary

Haligward Sanctuary (`github.com/relux-works/haligward-sanctuary`) is an independent supervised session host and runner boundary for long-running headless and interactive agent executions.

1. **Process & Custody Separation:** A lightweight runner process holds the live child PTY/stdio handles and a bounded unread output ring (`69,633` B); the session host owns crash-durable state (`state.json` + `state.pending` fsync protocol), queuing, supervision, and control sockets so host restarts never kill running agents.
2. **Fail-Closed Verification:** Every control RPC, peer credential check, state load, fence transition, and debug-attach grant MUST fail closed with deterministic refusal codes and zero silent repair.
3. **Out-of-Scope Sibling Boundaries:** Agent runtime adapters and launch-spec compilers (e.g., an external `RuntimeProvider` such as `haligward-pantheon`), profile curators (e.g., `haligward`), OS seat managers, credential-injecting proxies, and egress firewalls are strictly **out of scope** and interact solely via closed CLI/UDS wire contracts.
