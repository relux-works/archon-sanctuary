//! Persisted Go schemas. Declaration order follows the Go JSON field order.
use crate::{
    codec::{is_zero, zero_time},
    *,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Notice {
    pub id: String,
    pub reference: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prompt: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub urgent: bool,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub interrupt: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub notice: Notice,
    pub digest: String,
    pub sequence: u64,
    pub state: WireRecordState,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub native_accepted: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub native_session: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub native_turn: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub native_receipt: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub outcome: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub version: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub notice_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admission: Option<GoRawJson>,
    pub execution: String,
    pub runner_instance: String,
    pub adapter: String,
    pub selection: Selection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_selection: Option<Selection>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub revert_on_event: String,
    pub epoch: u64,
    pub sequence: u64,
    #[serde(with = "crate::codec::empty_enum")]
    pub fence: Option<WireFence>,
    pub records: GoSlice<Record>,
    pub stop_requested: bool,
    #[serde(with = "crate::codec::empty_enum")]
    pub input_state: Option<WireInputState>,
    pub security_stopped: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<ProtocolState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notification: Option<GoRawJson>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub debug_attach: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debug: Option<GoRawJson>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::codec::empty_enum::deserialize"
    )]
    pub mode: Option<WireMode>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::codec::empty_enum::deserialize"
    )]
    pub access_mode: Option<WireAccessMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub features: Option<Features>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::codec::empty_enum::deserialize"
    )]
    pub interactive_backend: Option<WireInteractiveBackend>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub interactive_scrollback_lines: i64,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::codec::empty_enum::deserialize"
    )]
    pub interactive_scroll_mode: Option<WireScrollMode>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub interactive_detach_key: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tmux_session: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub native_session: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<GoalStatus>,
    #[serde(default, skip_serializing_if = "GoSlice::is_empty")]
    pub unstuck_events: GoSlice<UnstuckEvent>,
    #[serde(default, skip_serializing_if = "GoSlice::is_empty")]
    pub wake_hooks: GoSlice<WakeHook>,
    #[serde(default, skip_serializing_if = "GoSlice::is_empty")]
    pub reminders: GoSlice<Reminder>,
    #[serde(default, skip_serializing_if = "GoSlice::is_empty")]
    pub pending_interactive: GoSlice<InteractiveQueueItem>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub background_work: i64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub runner_pid: i64,
    /// RFC 3339 start instant of `runner_pid`, recorded with the PID so
    /// liveness probes can reject a recycled PID (absent in legacy state).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub runner_started_at: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub frozen: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub frozen_at: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub freeze_reason: String,
    #[serde(default, skip_serializing_if = "GoSlice::is_empty")]
    pub frozen_pids: GoSlice<i64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::codec::empty_enum::deserialize"
    )]
    pub pre_freeze_fence: Option<WireFence>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub wait_subscribers: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program_status: Option<crate::osc7501::ProgramStatus>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProtocolState {
    pub boundary_version: i64,
    pub observed_release: String,
    pub checkpoint: GoRawJson,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub refusal: String,
    pub wire_sequence: u64,
    pub pending: GoSlice<WireAction>,
    pub view: DriverView,
    #[serde(skip_serializing_if = "GoSlice::is_empty")]
    pub attention: GoSlice<DriverAttention>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<DriverUsage>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WireAction {
    pub sequence: u64,
    pub key: String,
    pub input_id: String,
    pub data: GoBytes,
    pub digest: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub receipt: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Features {
    pub auto_unstuck: bool,
    pub auto_supervisor_hook: bool,
    pub goal_chain: bool,
    pub agent_self_goals: bool,
    pub wake_hooks: bool,
    pub reminders: bool,
    pub model_switch: bool,
    pub live_mode_switch: bool,
    pub external_attach: bool,
    pub external_prompt: bool,
    pub external_goals: bool,
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::codec::empty_enum::deserialize"
    )]
    pub interactive_backend: Option<WireInteractiveBackend>,
    #[serde(skip_serializing_if = "is_zero")]
    pub interactive_scrollback_lines: i64,
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::codec::empty_enum::deserialize"
    )]
    pub interactive_scroll_mode: Option<WireScrollMode>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub interactive_detach_key: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GlobalConfig {
    pub default_access: WireAccessMode,
    pub max_access: WireAccessMode,
    pub features: Features,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InteractiveQueueItem {
    pub id: String,
    pub source: String,
    pub prompt: String,
    pub created_at: String,
    #[serde(skip_serializing_if = "is_zero")]
    pub urgent: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Reminder {
    pub id: String,
    pub prompt: String,
    #[serde(skip_serializing_if = "is_zero")]
    pub every_seconds: i64,
    #[serde(skip_serializing_if = "is_zero")]
    pub after_seconds: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub trigger_event: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub next_fire_at: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub last_fired_at: String,
    pub fired_count: i64,
    #[serde(skip_serializing_if = "is_zero")]
    pub once: bool,
    pub enabled: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WakeHook {
    pub id: String,
    #[serde(skip_serializing_if = "GoSlice::is_empty")]
    pub events: GoSlice<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub target_execution: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub target_socket: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub tmux_session: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub command: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub prompt_template: String,
    #[serde(skip_serializing_if = "is_zero")]
    pub once: bool,
    pub fired_count: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub last_fired_at: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub last_trigger_key: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub last_delivery_error: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UnstuckEvent {
    pub rule_id: String,
    pub action: String,
    pub payload: String,
    pub attempt: i64,
    pub timestamp: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StandaloneTmuxFreezeRecord {
    pub session: String,
    pub pane_pid: i64,
    pub pids: GoSlice<i64>,
    pub frozen_at: String,
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FallbackFreezeRecord {
    pub execution: String,
    pub reason: String,
    pub frozen_at: String,
    pub pids: GoSlice<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DoctorFinding {
    pub code: String,
    pub severity: String,
    pub execution: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub subject: String,
    pub detail: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub hint: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DoctorSessionStatus {
    pub execution: String,
    pub host_socket_exists: bool,
    pub host_alive: bool,
    pub runner_alive: bool,
    #[serde(skip_serializing_if = "is_zero")]
    pub runner_pid: i64,
    pub wake_hook_count: i64,
    pub broken_symlinks: i64,
    pub finding_count: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DoctorReport {
    pub home_dir: String,
    pub checked_at: String,
    pub sessions_total: i64,
    pub active_sessions: i64,
    pub healthy: bool,
    pub error_count: i64,
    pub warn_count: i64,
    pub findings: GoSlice<DoctorFinding>,
    pub sessions: GoSlice<DoctorSessionStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clis: Option<GoRawJson>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionSummary {
    pub execution: String,
    pub adapter: String,
    pub mode: WireMode,
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::codec::empty_enum::deserialize"
    )]
    pub interactive_backend: Option<WireInteractiveBackend>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub tmux_session: String,
    #[serde(with = "crate::codec::empty_enum")]
    pub input_state: Option<WireInputState>,
    #[serde(with = "crate::codec::empty_enum")]
    pub fence: Option<WireFence>,
    pub epoch: u64,
    pub bg_children: i64,
    #[serde(with = "crate::codec::empty_enum")]
    pub goal_status: Option<WireGoalState>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub goal_objective: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub native_session: String,
    pub runner_alive: bool,
    pub host_alive: bool,
    #[serde(skip_serializing_if = "is_zero")]
    pub runner_pid: i64,
    pub unstuck_count: i64,
    #[serde(skip_serializing_if = "is_zero")]
    pub frozen: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub freeze_reason: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GoalStep {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub objective: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub check_cmd: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub axiloom_story: String,
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::codec::empty_enum::deserialize"
    )]
    pub state: Option<WireGoalStepState>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GoalSpec {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub objective: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub check_cmd: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub axiloom_story: String,
    #[serde(skip_serializing_if = "GoSlice::is_empty")]
    pub steps: GoSlice<GoalStep>,
    #[serde(skip_serializing_if = "is_zero")]
    pub grace_ms: i64,
    #[serde(skip_serializing_if = "is_zero")]
    pub max_nudges: i64,
    #[serde(skip_serializing_if = "is_zero")]
    pub self_goal: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GoalStatus {
    pub spec: GoalSpec,
    #[serde(skip_serializing_if = "GoSlice::is_empty")]
    pub steps: GoSlice<GoalStep>,
    pub current_index: i64,
    pub state: WireGoalState,
    #[serde(skip_serializing_if = "is_zero")]
    pub completed: bool,
    pub nudges_sent: i64,
    pub active_background_work: i64,
    pub predicate_satisfied: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub last_reason: String,
    #[serde(default = "zero_time", serialize_with = "crate::codec::serialize_time")]
    pub idle_since: String,
    #[serde(default = "zero_time", serialize_with = "crate::codec::serialize_time")]
    pub last_nudge_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LaunchSpec {
    pub version: String,
    pub seat: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub environment: String,
    pub harness: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub model: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub effort: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub permissions: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub cwd: String,
    #[serde(skip_serializing_if = "GoSlice::is_empty")]
    pub workspaces: GoSlice<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub resume: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub supervisor: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub backend: String,
    #[serde(skip_serializing_if = "GoSlice::is_empty")]
    pub tags: GoSlice<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RuntimeSnapshot {
    pub version: String,
    pub seat: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub last_conversation_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub profile_rev: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub started_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_status: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Selection {
    pub vendor: String,
    pub model: String,
    pub reasoning: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DriverView {
    #[serde(rename = "InputID")]
    pub input_id: String,
    #[serde(rename = "Activity", with = "crate::codec::empty_enum")]
    pub activity: Option<WireInputState>,
    #[serde(rename = "NativeSession")]
    pub native_session: String,
    #[serde(rename = "CurrentTurn")]
    pub current_turn: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct DriverAttention {
    pub kind: String,
    pub key: String,
    pub class: String,
    pub owner_only: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct DriverUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub native_session: String,
    pub native_turn: String,
}
