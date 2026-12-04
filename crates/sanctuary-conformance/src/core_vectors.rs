use crate::harness::Vector;
use anyhow::{Context, Result, bail, ensure};
use sanctuary_core as c;
use sanctuary_wire::{WireAccessMode, WireFence, WireGoalState, WireInputState};
use serde_json::{Value, json};
fn n(v: &Value, k: &str) -> Result<u64> {
    v[k].as_u64()
        .with_context(|| format!("missing unsigned input {k}"))
}
fn u(v: &Value, k: &str) -> Result<u32> {
    Ok(u32::try_from(n(v, k)?)?)
}
fn b(v: &Value, k: &str) -> Result<bool> {
    v[k].as_bool().with_context(|| format!("missing bool {k}"))
}
fn decode<T: serde::de::DeserializeOwned>(v: &Value, k: &str) -> Result<T> {
    Ok(serde_json::from_value(v[k].clone())?)
}
fn guard(v: &Value) -> Result<c::SessionGuardState> {
    Ok(c::SessionGuardState {
        fence: v
            .get("fence")
            .map(|_| decode::<WireFence>(v, "fence"))
            .transpose()?
            .unwrap_or(WireFence::Open)
            .into(),
        pre_freeze_fence: c::Fence::Open,
        input_state: v
            .get("input_state")
            .map(|_| decode::<WireInputState>(v, "input_state"))
            .transpose()?
            .unwrap_or(WireInputState::Idle)
            .into(),
        access_mode: c::AccessMode::Local,
        frozen: v
            .get("frozen")
            .map(|_| b(v, "frozen"))
            .transpose()?
            .unwrap_or(false),
        stop_requested: b(v, "stop_requested")?,
        security_stopped: b(v, "security_stopped")?,
    })
}
fn verdict<T>(
    result: std::result::Result<T, c::CoreError>,
    success: impl FnOnce(T) -> Value,
) -> Value {
    match result {
        Ok(v) => success(v),
        Err(e) => json!({"ok":false,"code":e.as_code()}),
    }
}
pub fn execute(vector: &Vector) -> Result<Value> {
    let v = &vector.input;
    let out = match vector.op.as_str() {
        "mailbox_enqueue" => verdict(
            c::enqueue_record(c::MailboxState {
                sequence: n(v, "sequence")?,
                record_count: u(v, "record_count")?,
                applied_count: u(v, "applied_count")?,
                max_records: u(v, "max_records")?,
                notification_active: b(v, "notification_active")?,
            }),
            |o| json!({"ok":true,"next_sequence":o.assigned_sequence,"record_count":o.state.record_count,"evicted":o.evicted_applied}),
        ),
        "admit_delivery" => verdict(c::admit_delivery(guard(v)?), |()| json!({"ok":true})),
        "reconcile_input_state" => verdict(
            c::reconcile_input_state(guard(v)?, b(v, "runner_healthy")?, 0),
            |s| json!({"ok":true,"input_state":WireInputState::from(s.input_state)}),
        ),
        "set_access_mode" => {
            let s = c::SessionGuardState {
                fence: c::Fence::Open,
                pre_freeze_fence: c::Fence::Open,
                input_state: c::InputState::Idle,
                access_mode: decode::<WireAccessMode>(v, "current")?.into(),
                frozen: false,
                stop_requested: false,
                security_stopped: false,
            };
            verdict(
                c::set_access_mode(
                    s,
                    decode::<WireAccessMode>(v, "requested")?.into(),
                    decode::<WireAccessMode>(v, "global_max")?.into(),
                ),
                |s| json!({"ok":true,"access_mode":WireAccessMode::from(s.access_mode)}),
            )
        }
        "goal_advance" | "goal_nudge" => {
            let chain = c::GoalChainState {
                state: decode::<WireGoalState>(v, "state")?.into(),
                current_index: u(v, "current_index")?,
                step_count: u(v, "step_count")?,
                nudges_sent: u(v, "nudges_sent")?,
                max_nudges: u(v, "max_nudges")?,
                grace_ms: c::DEFAULT_GRACE_MS,
            };
            let result = if vector.op == "goal_advance" {
                c::goal_advance(chain, b(v, "predicate_ok")?)
            } else {
                c::goal_nudge(
                    chain,
                    c::QuiescenceProbe {
                        input_state: c::InputState::Idle,
                        background_work: 0,
                        frozen: false,
                        elapsed_idle_ms: if b(v, "quiescent")? {
                            c::DEFAULT_GRACE_MS
                        } else {
                            0
                        },
                    },
                )
            };
            verdict(
                result,
                |o| json!({"ok":true,"state":WireGoalState::from(o.state.state),"current_index":o.state.current_index,"nudges_sent":o.state.nudges_sent,"action":match o.action {c::GoalAction::None=>"none",c::GoalAction::AdvanceStep=>"advance_step",c::GoalAction::CompleteGoal=>"complete_goal",c::GoalAction::SendNudge=>"send_nudge",c::GoalAction::EmitStalled=>"emit_stalled"}}),
            )
        }
        "quiescence" => {
            json!({"quiescent":c::is_truly_quiescent(c::QuiescenceProbe {input_state:decode::<WireInputState>(v,"input_state")?.into(),background_work:u(v,"background_work")?,frozen:b(v,"frozen")?,elapsed_idle_ms:n(v,"elapsed_idle_ms")?},n(v,"grace_ms")?)})
        }
        "wakehook_settle" => {
            let fired = u(v, "fired_count")?;
            let o = c::settle_wake_hook(
                c::WakeHookState {
                    event_mask: c::WAKE_ALL_MASK,
                    once: b(v, "once")?,
                    fired_count: fired,
                    last_trigger_key: n(v, "last_trigger_key")?,
                    has_fired: fired > 0,
                },
                n(v, "trigger_key")?,
                outcome(v)?,
            );
            json!({"remove":o.remove,"fired_count":o.state.fired_count})
        }
        "reminder_settle" => verdict(
            c::settle_reminder(
                c::ReminderState {
                    enabled: true,
                    once: b(v, "once")?,
                    every_secs: n(v, "every_secs")?,
                    after_secs: 0,
                    trigger_event_bit: if b(v, "has_trigger_event")? {
                        c::WAKE_GOAL_STEP
                    } else {
                        0
                    },
                    next_fire_ms: 0,
                    fired_count: u(v, "fired_count")?,
                },
                n(v, "now_ms")?,
                outcome(v)?,
            ),
            |o| json!({"ok":true,"remove":o.remove,"fired_count":o.state.fired_count}),
        ),
        "freeze_unfreeze" => verdict(
            c::freeze_session(guard(v)?).and_then(c::unfreeze_session),
            |s| json!({"ok":true,"restored_fence":WireFence::from(s.fence),"frozen_after_unfreeze":s.frozen}),
        ),
        op => bail!("unimplemented core vector op {op}"),
    };
    Ok(out)
}
fn outcome(v: &Value) -> Result<c::DeliveryOutcome> {
    match v["outcome"].as_str() {
        Some("delivered") => Ok(c::DeliveryOutcome::Delivered),
        Some("failed") => Ok(c::DeliveryOutcome::Failed),
        _ => bail!("invalid delivery outcome"),
    }
}
pub fn check(vector: &Vector) -> Result<()> {
    let actual = execute(vector)?;
    let expected = vector
        .expect
        .as_object()
        .context("vector has no expected object")?;
    ensure!(!expected.is_empty(), "empty expected verdict");
    for (key, value) in expected {
        ensure!(
            actual.get(key) == Some(value),
            "{} {key}: expected {value}, actual {actual}",
            vector.id
        );
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_18_vectors_and_wrong_expectation_control() -> Result<()> {
        let dir = crate::harness::resolve_vectors(None)?;
        let suite =
            crate::harness::load_suite(&dir, "CONF-006", "CONF-006-core-fsm.json", 18, "CORE")?;
        for v in &suite.vectors {
            check(v)?;
        }
        let mut wrong = suite.vectors[0].clone();
        wrong.expect["next_sequence"] = json!(999);
        assert!(check(&wrong).is_err());
        Ok(())
    }
}
