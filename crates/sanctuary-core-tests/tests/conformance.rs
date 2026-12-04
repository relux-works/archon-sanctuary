//! Executable `CONF-006` runner: every vector in `docs/conformance/CONF-006-core-fsm.json` is
//! executed against `sanctuary-core`, and every `expect` key must match an observed value.

use sanctuary_core::*;
use serde_json::{Map, Value, json};

const CONF_006: &str = include_str!("../../../docs/conformance/CONF-006-core-fsm.json");
const CHECK_AXIOMS: &str = include_str!("../../../lean/SanctuaryCore/CheckAxioms.lean");
const PROOFS: &str = include_str!("../../../lean/SanctuaryCore/Proofs.lean");

fn field<'a>(input: &'a Value, key: &str) -> Result<&'a Value, String> {
    input.get(key).ok_or_else(|| format!("missing input field `{key}`"))
}

fn u64_of(input: &Value, key: &str) -> Result<u64, String> {
    field(input, key)?
        .as_u64()
        .ok_or_else(|| format!("field `{key}` is not a u64"))
}

fn u32_of(input: &Value, key: &str) -> Result<u32, String> {
    u32::try_from(u64_of(input, key)?).map_err(|_| format!("field `{key}` exceeds u32"))
}

fn bool_of(input: &Value, key: &str) -> Result<bool, String> {
    field(input, key)?
        .as_bool()
        .ok_or_else(|| format!("field `{key}` is not a bool"))
}

fn str_of<'a>(input: &'a Value, key: &str) -> Result<&'a str, String> {
    field(input, key)?
        .as_str()
        .ok_or_else(|| format!("field `{key}` is not a string"))
}

fn fence_of(input: &Value, key: &str) -> Result<Fence, String> {
    match str_of(input, key)? {
        "open" => Ok(Fence::Open),
        "held" => Ok(Fence::Held),
        "unknown" => Ok(Fence::Unknown),
        other => Err(format!("unknown fence `{other}`")),
    }
}

fn fence_code(f: Fence) -> &'static str {
    match f {
        Fence::Open => "open",
        Fence::Held => "held",
        Fence::Unknown => "unknown",
    }
}

fn input_state_of(input: &Value, key: &str) -> Result<InputState, String> {
    match str_of(input, key)? {
        "idle" => Ok(InputState::Idle),
        "busy" => Ok(InputState::Busy),
        "draft" => Ok(InputState::Draft),
        "approval" => Ok(InputState::Approval),
        "unknown" => Ok(InputState::Unknown),
        "security-stop" => Ok(InputState::SecurityStop),
        other => Err(format!("unknown input_state `{other}`")),
    }
}

fn input_state_code(s: InputState) -> &'static str {
    match s {
        InputState::Idle => "idle",
        InputState::Busy => "busy",
        InputState::Draft => "draft",
        InputState::Approval => "approval",
        InputState::Unknown => "unknown",
        InputState::SecurityStop => "security-stop",
    }
}

fn access_of(input: &Value, key: &str) -> Result<AccessMode, String> {
    match str_of(input, key)? {
        "locked" => Ok(AccessMode::Locked),
        "local" => Ok(AccessMode::Local),
        "remote" => Ok(AccessMode::Remote),
        other => Err(format!("unknown access mode `{other}`")),
    }
}

fn goal_state_of(input: &Value, key: &str) -> Result<GoalState, String> {
    match str_of(input, key)? {
        "inactive" => Ok(GoalState::Inactive),
        "active" => Ok(GoalState::Active),
        "satisfied" => Ok(GoalState::Satisfied),
        "completed" => Ok(GoalState::Completed),
        "exhausted" => Ok(GoalState::Exhausted),
        other => Err(format!("unknown goal state `{other}`")),
    }
}

fn goal_state_code(s: GoalState) -> &'static str {
    match s {
        GoalState::Inactive => "inactive",
        GoalState::Active => "active",
        GoalState::Satisfied => "satisfied",
        GoalState::Completed => "completed",
        GoalState::Exhausted => "exhausted",
    }
}

fn goal_action_code(a: GoalAction) -> &'static str {
    match a {
        GoalAction::None => "none",
        GoalAction::AdvanceStep => "advance_step",
        GoalAction::CompleteGoal => "complete_goal",
        GoalAction::SendNudge => "send_nudge",
        GoalAction::EmitStalled => "emit_stalled",
    }
}

fn outcome_of(input: &Value, key: &str) -> Result<DeliveryOutcome, String> {
    match str_of(input, key)? {
        "delivered" => Ok(DeliveryOutcome::Delivered),
        "failed" => Ok(DeliveryOutcome::Failed),
        other => Err(format!("unknown delivery outcome `{other}`")),
    }
}

fn refusal(e: CoreError) -> Value {
    json!({ "ok": false, "code": e.as_code() })
}

fn guard_state(input: &Value) -> Result<SessionGuardState, String> {
    let fence = fence_of(input, "fence")?;
    Ok(SessionGuardState {
        fence,
        pre_freeze_fence: fence,
        input_state: input_state_of(input, "input_state")?,
        access_mode: AccessMode::Local,
        frozen: bool_of(input, "frozen")?,
        stop_requested: bool_of(input, "stop_requested")?,
        security_stopped: bool_of(input, "security_stopped")?,
    })
}

fn goal_chain(input: &Value) -> Result<GoalChainState, String> {
    Ok(GoalChainState {
        state: goal_state_of(input, "state")?,
        current_index: u32_of(input, "current_index")?,
        step_count: u32_of(input, "step_count")?,
        nudges_sent: u32_of(input, "nudges_sent")?,
        max_nudges: u32_of(input, "max_nudges")?,
        grace_ms: DEFAULT_GRACE_MS,
    })
}

fn goal_outcome(r: Result<GoalStepOutcome, CoreError>) -> Value {
    match r {
        Ok(o) => json!({
            "ok": true,
            "state": goal_state_code(o.state.state),
            "current_index": o.state.current_index,
            "nudges_sent": o.state.nudges_sent,
            "action": goal_action_code(o.action),
        }),
        Err(e) => refusal(e),
    }
}

/// Executes one vector and returns every observable value it produced.
pub fn observe(op: &str, input: &Value) -> Result<Value, String> {
    match op {
        "mailbox_enqueue" => {
            let s = MailboxState {
                sequence: u64_of(input, "sequence")?,
                record_count: u32_of(input, "record_count")?,
                applied_count: u32_of(input, "applied_count")?,
                max_records: u32_of(input, "max_records")?,
                notification_active: bool_of(input, "notification_active")?,
            };
            Ok(match enqueue_record(s) {
                Ok(o) => json!({
                    "ok": true,
                    "next_sequence": o.assigned_sequence,
                    "record_count": o.state.record_count,
                    "evicted": o.evicted_applied,
                }),
                Err(e) => refusal(e),
            })
        }
        "admit_delivery" => Ok(match admit_delivery(guard_state(input)?) {
            Ok(()) => json!({ "ok": true }),
            Err(e) => refusal(e),
        }),
        "reconcile_input_state" => {
            let s = SessionGuardState {
                fence: Fence::Open,
                pre_freeze_fence: Fence::Open,
                input_state: input_state_of(input, "input_state")?,
                access_mode: AccessMode::Local,
                frozen: false,
                stop_requested: bool_of(input, "stop_requested")?,
                security_stopped: bool_of(input, "security_stopped")?,
            };
            Ok(
                match reconcile_input_state(s, bool_of(input, "runner_healthy")?, 0) {
                    Ok(n) => json!({ "ok": true, "input_state": input_state_code(n.input_state) }),
                    Err(e) => refusal(e),
                },
            )
        }
        "set_access_mode" => {
            let s = SessionGuardState {
                fence: Fence::Open,
                pre_freeze_fence: Fence::Open,
                input_state: InputState::Idle,
                access_mode: access_of(input, "current")?,
                frozen: false,
                stop_requested: false,
                security_stopped: false,
            };
            Ok(
                match set_access_mode(s, access_of(input, "requested")?, access_of(input, "global_max")?) {
                    Ok(_) => json!({ "ok": true }),
                    Err(e) => refusal(e),
                },
            )
        }
        "goal_advance" => Ok(goal_outcome(goal_advance(
            goal_chain(input)?,
            bool_of(input, "predicate_ok")?,
        ))),
        "goal_nudge" => {
            let quiescent = bool_of(input, "quiescent")?;
            let probe = QuiescenceProbe {
                input_state: if quiescent { InputState::Idle } else { InputState::Busy },
                background_work: 0,
                frozen: false,
                elapsed_idle_ms: DEFAULT_GRACE_MS,
            };
            Ok(goal_outcome(goal_nudge(goal_chain(input)?, probe)))
        }
        "quiescence" => {
            let probe = QuiescenceProbe {
                input_state: input_state_of(input, "input_state")?,
                background_work: u32_of(input, "background_work")?,
                frozen: bool_of(input, "frozen")?,
                elapsed_idle_ms: u64_of(input, "elapsed_idle_ms")?,
            };
            Ok(json!({ "quiescent": is_truly_quiescent(probe, u64_of(input, "grace_ms")?) }))
        }
        "wakehook_settle" => {
            let fired_count = u32_of(input, "fired_count")?;
            let hook = WakeHookState {
                event_mask: WAKE_ALL_MASK,
                once: bool_of(input, "once")?,
                fired_count,
                last_trigger_key: u64_of(input, "last_trigger_key")?,
                has_fired: fired_count > 0,
            };
            let o = settle_wake_hook(hook, u64_of(input, "trigger_key")?, outcome_of(input, "outcome")?);
            Ok(json!({ "remove": o.remove, "fired_count": o.state.fired_count }))
        }
        "reminder_settle" => {
            let r = ReminderState {
                enabled: true,
                once: bool_of(input, "once")?,
                every_secs: u64_of(input, "every_secs")?,
                after_secs: 0,
                trigger_event_bit: if bool_of(input, "has_trigger_event")? {
                    WAKE_GOAL_STEP
                } else {
                    0
                },
                next_fire_ms: 0,
                fired_count: u32_of(input, "fired_count")?,
            };
            Ok(
                match settle_reminder(r, u64_of(input, "now_ms")?, outcome_of(input, "outcome")?) {
                    Ok(o) => json!({ "ok": true, "remove": o.remove, "fired_count": o.state.fired_count }),
                    Err(e) => refusal(e),
                },
            )
        }
        "freeze_unfreeze" => {
            let s = SessionGuardState {
                fence: fence_of(input, "fence")?,
                pre_freeze_fence: Fence::Open,
                input_state: InputState::Idle,
                access_mode: AccessMode::Local,
                frozen: bool_of(input, "frozen")?,
                stop_requested: bool_of(input, "stop_requested")?,
                security_stopped: bool_of(input, "security_stopped")?,
            };
            Ok(match freeze_session(s).and_then(unfreeze_session) {
                Ok(n) => json!({
                    "ok": true,
                    "restored_fence": fence_code(n.fence),
                    "frozen_after_unfreeze": n.frozen,
                    "security_stopped": n.security_stopped,
                    "stop_requested": n.stop_requested,
                }),
                Err(e) => refusal(e),
            })
        }
        other => Err(format!("unknown op `{other}`")),
    }
}

/// Runs one vector: every `expect` key must be observed with an equal value.
pub fn run_vector(vector: &Value) -> Result<(), String> {
    let op = str_of(vector, "op")?;
    let input = field(vector, "input")?;
    let expect = field(vector, "expect")?
        .as_object()
        .ok_or_else(|| "`expect` is not an object".to_string())?;
    if expect.is_empty() {
        return Err("`expect` is empty".to_string());
    }
    let observed = observe(op, input)?;
    let observed: &Map<String, Value> = observed
        .as_object()
        .ok_or_else(|| "observation is not an object".to_string())?;
    for (key, want) in expect {
        match observed.get(key) {
            Some(got) if got == want => {}
            Some(got) => return Err(format!("`{key}`: expected {want}, observed {got}")),
            None => return Err(format!("`{key}`: expected {want}, not observed by op `{op}`")),
        }
    }
    Ok(())
}

fn suite() -> Result<Value, String> {
    serde_json::from_str(CONF_006).map_err(|e| format!("CONF-006 does not parse: {e}"))
}

fn vectors(suite: &Value) -> Result<&Vec<Value>, String> {
    suite
        .get("vectors")
        .and_then(Value::as_array)
        .ok_or_else(|| "`vectors` missing".to_string())
}

// Claim: all 18 CONF-006 vectors (CORE-V01..CORE-V18) execute against sanctuary-core and every
// expectation matches; all failures are reported together, not only the first.
#[test]
fn conf_006_all_vectors_pass() -> Result<(), String> {
    let suite = suite()?;
    let mut failures = Vec::new();
    let mut ids = Vec::new();
    for v in vectors(&suite)? {
        let id = str_of(v, "id")?.to_string();
        if let Err(e) = run_vector(v) {
            failures.push(format!("{id}: {e}"));
        }
        ids.push(id);
    }
    let want: Vec<String> = (1..=18).map(|n| format!("CORE-V{n:02}")).collect();
    assert_eq!(ids, want, "CONF-006 must carry exactly CORE-V01..CORE-V18 in order");
    assert!(failures.is_empty(), "failing vectors:\n{}", failures.join("\n"));
    Ok(())
}

// Claim (runner control): a vector whose expectation is wrong is reported as a failure, so a
// passing suite is not vacuous. Each tampered copy flips one expected value of a real vector.
#[test]
fn runner_rejects_tampered_expectations() -> Result<(), String> {
    let suite = suite()?;
    let mut caught = 0;
    for v in vectors(&suite)? {
        let mut tampered = v.clone();
        let expect = tampered
            .get_mut("expect")
            .and_then(Value::as_object_mut)
            .ok_or_else(|| "expect missing".to_string())?;
        let Some((key, val)) = expect.iter().next().map(|(k, v)| (k.clone(), v.clone())) else {
            return Err("empty expect".to_string());
        };
        let flipped = match val {
            Value::Bool(b) => Value::Bool(!b),
            Value::Number(n) => json!(n.as_u64().map_or(1, |x| x.wrapping_add(1))),
            Value::String(s) => Value::String(format!("{s}-tampered")),
            other => other,
        };
        expect.insert(key, flipped);
        if run_vector(&tampered).is_err() {
            caught += 1;
        }
    }
    assert_eq!(caught, 18, "every tampered vector must fail");
    Ok(())
}

// Claim (runner control): an unknown op and an expectation key the op never observes both fail
// instead of being silently skipped; a real vector still passes beside them (positive control).
#[test]
fn runner_rejects_unknown_op_and_unobserved_key() -> Result<(), String> {
    let unknown = json!({ "op": "no_such_op", "input": {}, "expect": { "ok": true } });
    assert!(run_vector(&unknown).is_err());
    let unobserved = json!({
        "op": "admit_delivery",
        "input": { "fence": "open", "frozen": false, "stop_requested": false,
                   "security_stopped": false, "input_state": "idle" },
        "expect": { "ok": true, "phantom": 1 }
    });
    assert!(run_vector(&unobserved).is_err());
    let control = json!({
        "op": "admit_delivery",
        "input": { "fence": "open", "frozen": false, "stop_requested": false,
                   "security_stopped": false, "input_state": "idle" },
        "expect": { "ok": true }
    });
    assert_eq!(run_vector(&control), Ok(()));
    Ok(())
}

// Claim: every Lean theorem required by CONF-006 is defined in `Proofs.lean` and checked by the
// `CheckAxioms.lean` gate (textual cross-check; the kernel check itself runs in `lake build`).
#[test]
fn conf_006_lean_theorems_are_gated() -> Result<(), String> {
    let suite = suite()?;
    let names = suite
        .get("lean_required_theorems")
        .and_then(Value::as_array)
        .ok_or_else(|| "lean_required_theorems missing".to_string())?;
    assert_eq!(names.len(), 10);
    for n in names {
        let full = n.as_str().ok_or_else(|| "theorem name not a string".to_string())?;
        let short = full
            .strip_prefix("SanctuaryCore.Proofs.")
            .ok_or_else(|| format!("{full} is outside SanctuaryCore.Proofs"))?;
        assert!(CHECK_AXIOMS.contains(&format!("``{full}")), "{full} not gated");
        assert!(PROOFS.contains(&format!("theorem {short} ")), "{full} not defined");
    }
    Ok(())
}
