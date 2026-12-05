# Haligward Sanctuary — Specification Snapshot (`.spec/`)

> Generated directly from published Axiloom `knowledge` nodes (`accepted`, `superseded`, `deprecated`, `retired`). Do not hand-edit; refresh via `axiloom spec sync --commit`.

- **Project:** `Haligward Sanctuary` (`proj_pg3qxlk52nvedglyx4mlqix3di`)
- **Board Sequence (`board_seq`):** `534`
- **Published Nodes:** `21` (`27` epistemic edges)
- **Artifacts:** [SPEC-COMPILED.md](./SPEC-COMPILED.md) · [spec-graph.json](./spec-graph.json) · `./specs/<KEY>.md`

## Table of Contents & Status

| Key | Type | State | Support | Rev | Title |
|---|---|---|---|---|---|
| [AXIOM-001](./specs/AXIOM-001.md) | `axiom` | `accepted` | `supported` | r3 (`rev_vznovwnt3eaiqbqotbc7ymx7ei`) | AXIOM-001: Independent Session Host and Runner Process Boundary |
| [SPEC-001](./specs/SPEC-001.md) | `spec` | `accepted` | `supported` | r3 (`rev_5hkfbx2m3jwgrq7dfhwoivdzhy`) | SPEC-001: Independent Host-Runner Core, Crash-Durable State Journal & Debug-Attach Contract |
| [SPEC-003](./specs/SPEC-003.md) | `spec` | `accepted` | `supported` | r5 (`rev_hpdnxqh66najygrhgr7c7amty4`) | SPEC-003: Quiescence-Aware GoalChains, Hot-Reloadable Auto-Unstuck, Reminders, Dual-Mode Switch, Freeze/Unfreeze & 3-Mode Access Control |
| [SPEC-004](./specs/SPEC-004.md) | `spec` | `accepted` | `supported` | r2 (`rev_64y2rk2ebg2wb7safinv66jbp4`) | SPEC-004: Supervisor Escalation Subscriptions (WakeHooks), Modal Dialog Scanning & Refusal Auto-Reframe |
| [SPEC-005](./specs/SPEC-005.md) | `spec` | `accepted` | `supported` | r2 (`rev_wmy3ao2wbhi47gfpyjm6xo2t7e`) | SPEC-005: Two-Tier Interactive Notice Delivery (Out-of-Band Wait + Atomic Tmux Paste-Buffer), Urgent Preemption, and Large-Payload Framing |
| [SPEC-006](./specs/SPEC-006.md) | `spec` | `accepted` | `supported` | r3 (`rev_bqolyaw3epjsrpubzyghsaqb5q`) | SPEC-006: Interactive Terminal Backend Abstraction (Native PTY Multiplexer vs Tmux), Streaming Attach/Resize/Detach, and Feature Toggle |
| [SPEC-007](./specs/SPEC-007.md) | `spec` | `accepted` | `supported` | r2 (`rev_4aqw3fdh4kuglpz4cwnwi2mgmm`) | SPEC-007: Post-Reboot WakeHook Resilience (Bounded Backoff Retry) and Sanctuary Doctor (HS-RES-001..005) |
| [SPEC-008](./specs/SPEC-008.md) | `spec` | `accepted` | `supported` | r1 (`rev_re7dvnd7t7n2o3fqjt5cdlymcu`) | SPEC-008: Cross-UID 0660 Group Socket ACL, Kernel LOCAL_PEERCRED Verification & MaxRecords Applied-Record Compaction |
| [SPEC-009](./specs/SPEC-009.md) | `spec` | `accepted` | `supported` | r1 (`rev_4am4odoozwkr4wdtvrncxlvnze`) | SPEC-009: SessionHost CLI & UDS Wire Contract and Abstract RuntimeProvider Consumer Boundary |
| [SPEC-010](./specs/SPEC-010.md) | `spec` | `accepted` | `supported` | r1 (`rev_wiql2tq2cotqyqfeebehaj56sq`) | SPEC-010: Verified Sanctuary Protocol Core (Rust Edition 2024 #![no_std] + Lean 4.36.0 Formal Proofs) |
| [SPEC-011](./specs/SPEC-011.md) | `spec` | `accepted` | `supported` | r1 (`rev_x5772yytupegg46oieec4va66m`) | SPEC-011: Thin Rust Shell (sanctuary-{wire,store,transport,cli,conformance}), Wire Parity, Zero FD-Leak --detach & Bidirectional Go<->Rust Interop |
| [SPEC-012](./specs/SPEC-012.md) | `spec` | `accepted` | `supported` | r1 (`rev_lbqbbgkgzeph4jymz7obt4lwhy`) | SPEC-012: Bidirectional OSC 7501 Program Status Protocol (Parser, Streaming FSM, Inbound PTY Ingestion & Outbound Attach Badges) |
| [REG-001](./specs/REG-001.md) | `registry` | `accepted` | `supported` | r1 (`rev_pe3it4k5ptqvpge5w4era4r7cq`) | REG-001: Haligward Sanctuary Closed FSM, UDS Operation & Refusal Code Registry |
| [CONF-001](./specs/CONF-001.md) | `conformance` | `accepted` | `supported` | r3 (`rev_igayzdm2j25h6nzzfwxz5h5v7m`) | CONF-001: SPEC-005 Two-Tier Delivery, Preemption, Large-Payload Framing & WakeHook Conformance Suite |
| [CONF-002](./specs/CONF-002.md) | `conformance` | `accepted` | `supported` | r4 (`rev_57fjs4rxzum574kbjgteekj3sq`) | CONF-002: SPEC-006 InteractiveBackend, Native PTY Multiplexer, Streaming Attach & Feature Toggle Conformance Suite |
| [CONF-003](./specs/CONF-003.md) | `conformance` | `accepted` | `supported` | r2 (`rev_hohosraeexjlmgzq4hk62flna4`) | CONF-003: Host-Runner Core, Debug-Attach, Supervision, Unstuck & WakeHook Conformance Suite (SPEC-001, SPEC-003, SPEC-004) |
| [CONF-004](./specs/CONF-004.md) | `conformance` | `accepted` | `supported` | r2 (`rev_umdhbqwjn6uwrbh65s2pugp3xa`) | CONF-004: Cross-UID 0660 Socket ACL, LOCAL_PEERCRED & MaxRecords Compaction Conformance Suite (SPEC-008) |
| [CONF-005](./specs/CONF-005.md) | `conformance` | `accepted` | `supported` | r1 (`rev_coqj3f42gcema25zddnuuiijau`) | CONF-005: SessionHost CLI/UDS Wire Contract & Abstract RuntimeProvider Replaceability Suite (SPEC-009) |
| [CONF-006](./specs/CONF-006.md) | `conformance` | `accepted` | `supported` | r1 (`rev_tuqywzxyah2mxks3viygpestzq`) | CONF-006: Verified Sanctuary Core FSM & Lean 4.36.0 Kernel Axiom Conformance Suite (SPEC-010) |
| [CONF-007](./specs/CONF-007.md) | `conformance` | `accepted` | `supported` | r1 (`rev_3zmkp4p3qvopau5coebflw2oqm`) | CONF-007: Thin Rust Shell, Wire Parity, Zero FD-Leak --detach & Bidirectional Go<->Rust Interop Suite (SPEC-011) |
| [CONF-008](./specs/CONF-008.md) | `conformance` | `accepted` | `supported` | r1 (`rev_7mf4klkpqk4smme6x2nzx6ruuu`) | CONF-008: Bidirectional OSC 7501 Program Status Protocol Conformance Vector Suite (SPEC-012) |
