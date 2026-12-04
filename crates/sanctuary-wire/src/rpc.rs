//! Control and runner NDJSON contracts.
use crate::{codec::is_zero, *};
use serde::{Deserialize, Serialize};

// DisallowUnknownFields applies recursively in Go. Persistence DTOs remain
// additive-tolerant; validate only the request's nested objects at this boundary.
mod strict {
    use super::*;
    use serde::{
        Deserializer,
        de::{DeserializeOwned, Error},
    };
    use serde_json::Value;

    fn fields<E: Error>(value: &Value, allowed: &[&str]) -> Result<(), E> {
        if let Value::Object(object) = value {
            for key in object.keys() {
                if !allowed.contains(&key.as_str()) {
                    return Err(E::custom(format!("unknown field `{key}`")));
                }
            }
        }
        Ok(())
    }

    fn decode<'de, D: Deserializer<'de>, T: DeserializeOwned>(
        d: D,
        allowed: &[&str],
    ) -> Result<T, D::Error> {
        let value = Value::deserialize(d)?;
        fields::<D::Error>(&value, allowed)?;
        serde_json::from_value(value).map_err(D::Error::custom)
    }

    pub fn notice<'de, D: Deserializer<'de>>(d: D) -> Result<Notice, D::Error> {
        let value = Value::deserialize(d)?;
        if value.is_null() {
            return Ok(Notice::default());
        }
        fields::<D::Error>(
            &value,
            &["id", "reference", "prompt", "urgent", "interrupt"],
        )?;
        serde_json::from_value(value).map_err(D::Error::custom)
    }
    pub fn goal<'de, D: Deserializer<'de>>(d: D) -> Result<Option<GoalControl>, D::Error> {
        Option::<GoalControl>::deserialize(d)
    }
    pub fn model_ctrl<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Option<ModelSwitchControl>, D::Error> {
        Option::<ModelSwitchControl>::deserialize(d)
    }
    pub fn hook<'de, D: Deserializer<'de>>(d: D) -> Result<Option<WakeHook>, D::Error> {
        decode(
            d,
            &[
                "id",
                "events",
                "target_execution",
                "target_socket",
                "tmux_session",
                "command",
                "prompt_template",
                "once",
                "fired_count",
                "last_fired_at",
                "last_trigger_key",
                "last_delivery_error",
            ],
        )
    }
    pub fn reminder<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Reminder>, D::Error> {
        decode(
            d,
            &[
                "id",
                "prompt",
                "every_seconds",
                "after_seconds",
                "trigger_event",
                "next_fire_at",
                "last_fired_at",
                "fired_count",
                "once",
                "enabled",
            ],
        )
    }
    pub fn steps<'de, D: Deserializer<'de>>(d: D) -> Result<GoSlice<GoalStep>, D::Error> {
        let value = Value::deserialize(d)?;
        if let Value::Array(steps) = &value {
            for step in steps {
                fields::<D::Error>(
                    step,
                    &["id", "objective", "check_cmd", "axiloom_story", "state"],
                )?;
            }
        }
        serde_json::from_value(value).map_err(D::Error::custom)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub op: String,
    #[serde(default)]
    pub execution: String,
    #[serde(default)]
    pub epoch: u64,
    #[serde(default, deserialize_with = "strict::notice")]
    // Go does not omit a zero-valued struct, despite the omitempty tag.
    pub notice: Notice,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub offset: i64,
    #[serde(
        default,
        deserialize_with = "strict::goal",
        skip_serializing_if = "Option::is_none"
    )]
    pub goal: Option<GoalControl>,
    #[serde(
        default,
        deserialize_with = "strict::hook",
        skip_serializing_if = "Option::is_none"
    )]
    pub hook: Option<WakeHook>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub hook_id: String,
    #[serde(
        default,
        deserialize_with = "strict::reminder",
        skip_serializing_if = "Option::is_none"
    )]
    pub reminder: Option<Reminder>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reminder_id: String,
    #[serde(
        default,
        deserialize_with = "strict::model_ctrl",
        skip_serializing_if = "Option::is_none"
    )]
    pub model_ctrl: Option<ModelSwitchControl>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub mode: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub interactive_backend: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub self_token: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub wait_timeout_ms: i64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub attach_rows: u16,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub attach_cols: u16,
}

impl Request {
    pub fn parsed_op(&self) -> Option<ControlOp> {
        self.op.parse().ok()
    }
    pub fn parsed_mode(&self) -> Option<WireMode> {
        self.mode.parse().ok()
    }
    pub fn parsed_interactive_backend(&self) -> Option<WireInteractiveBackend> {
        self.interactive_backend.parse().ok()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Response {
    pub code: String,
    pub state: State,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runner: Option<RunnerResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait_delivery: Option<WaitDelivery>,
    #[serde(skip_serializing_if = "GoSlice::is_empty")]
    pub interrupted_pids: GoSlice<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WaitDelivery {
    pub delivery_id: String,
    pub items: GoSlice<InteractiveQueueItem>,
    pub combined: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WaitAck {
    pub delivery_id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AttachFrame {
    pub kind: String,
    #[serde(skip_serializing_if = "GoBytes::is_empty")]
    pub data: GoBytes,
    #[serde(skip_serializing_if = "is_zero")]
    pub rows: u16,
    #[serde(skip_serializing_if = "is_zero")]
    pub cols: u16,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GoalControl {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub reference: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub objective: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub check_cmd: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub axiloom_story: String,
    #[serde(
        deserialize_with = "strict::steps",
        skip_serializing_if = "GoSlice::is_empty"
    )]
    pub steps: GoSlice<GoalStep>,
    #[serde(skip_serializing_if = "is_zero")]
    pub grace_ms: i64,
    #[serde(skip_serializing_if = "is_zero")]
    pub max_nudges: i64,
    #[serde(skip_serializing_if = "is_zero")]
    pub self_goal: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ModelSwitchControl {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub vendor: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub model: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub reasoning: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub revert_on_event: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RunnerRequest {
    pub op: String,
    pub execution: String,
    pub epoch: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub sequence: u64,
    #[serde(skip_serializing_if = "GoBytes::is_empty")]
    pub data: GoBytes,
    #[serde(skip_serializing_if = "is_zero")]
    pub offset: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub digest: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunnerResponse {
    pub protocol_version: i64,
    pub write_receipt_version: i64,
    pub code: String,
    pub instance: String,
    pub epoch: u64,
    pub pid: i64,
    pub exited: bool,
    pub output_ended: bool,
    pub exit_code: i64,
    #[serde(skip_serializing_if = "GoBytes::is_empty")]
    pub data: GoBytes,
    pub offset: i64,
    pub base_offset: i64,
    pub at_tail: bool,
    pub overflow: bool,
    pub writes: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RunnerPlan {
    pub binary: String,
    pub args: GoSlice<String>,
    pub cwd: String,
    pub env: GoSlice<String>,
}
