use sanctuary_core::types;
use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("invalid {kind}: {value}")]
pub struct WireEnumError {
    pub kind: &'static str,
    pub value: String,
}

macro_rules! wire_enum {
    ($name:ident, $default:ident, {$($variant:ident => $wire:literal $(| $alias:literal)?),+ $(,)?}) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum $name {
            $(#[serde(rename = $wire $(, alias = $alias)?)] $variant),+
        }
        impl Default for $name {
            fn default() -> Self { Self::$default }
        }
        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $wire),+ }
            }
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
        impl FromStr for $name {
            type Err = WireEnumError;
            fn from_str(value: &str) -> Result<Self, Self::Err> {
                match value {
                    $($wire $(| $alias)? => Ok(Self::$variant)),+,
                    _ => Err(WireEnumError { kind: stringify!($name), value: value.to_owned() }),
                }
            }
        }
    };
}

wire_enum!(WireFence, Unknown, { Open => "open", Held => "held", Unknown => "unknown" });
wire_enum!(WireInputState, Unknown, {
    Idle => "idle", Busy => "busy", Draft => "draft", Approval => "approval",
    Unknown => "unknown", SecurityStop => "security-stop"
});
wire_enum!(WireRecordState, Queued, { Queued => "queued", Unknown => "unknown", Applied => "applied" });
wire_enum!(WireAccessMode, Local, { Locked => "locked", Local => "local", Remote => "remote" });
wire_enum!(WireGoalState, Inactive, {
    Inactive => "inactive", Active => "active", Satisfied => "satisfied",
    Completed => "completed", Exhausted => "exhausted"
});
wire_enum!(WireGoalStepState, Pending, { Pending => "pending", Active => "active", Satisfied => "satisfied" });
wire_enum!(WireMode, Headless, { Headless => "headless", Interactive => "interactive" });
wire_enum!(WireInteractiveBackend, Native, { Native => "native", Tmux => "tmux" });
wire_enum!(WireScrollMode, Native, { Native => "native", Passthrough => "passthrough" });
wire_enum!(WakeEvent, Quiescent, {
    Wildcard => "*", Quiescent => "quiescent", GoalStep => "goal_step", GoalCompleted => "goal_completed",
    GoalStalled => "goal_stalled", Unstuck => "unstuck",
    InterventionNeeded => "intervention_needed" | "supervisor_required"
});
wire_enum!(ControlOp, Status, {
    Status => "status", Observe => "observe", Enqueue => "enqueue", Hold => "hold",
    Release => "release", Stop => "stop", GoalSet => "goal.set", GoalClear => "goal.clear",
    GoalStatus => "goal.status", GoalAdvance => "goal.advance", SwitchMode => "switch_mode",
    Wait => "wait", Attach => "attach", HookAdd => "hook.add", HookList => "hook.list",
    HookRemove => "hook.remove", HookClear => "hook.clear", ReminderAdd => "reminder.add",
    ReminderList => "reminder.list", ReminderRemove => "reminder.remove",
    ReminderClear => "reminder.clear", ModelSet => "model.set", ModelRevert => "model.revert",
    ModelStatus => "model.status", Freeze => "freeze", Unfreeze => "unfreeze"
});

macro_rules! core_conversion {
    ($wire:ident, $core:ident, $($variant:ident),+ $(,)?) => {
        impl From<types::$core> for $wire {
            fn from(value: types::$core) -> Self {
                match value { $(types::$core::$variant => Self::$variant),+ }
            }
        }
        impl From<$wire> for types::$core {
            fn from(value: $wire) -> Self {
                match value { $($wire::$variant => Self::$variant),+ }
            }
        }
    };
}
core_conversion!(WireFence, Fence, Open, Held, Unknown);
core_conversion!(
    WireInputState,
    InputState,
    Idle,
    Busy,
    Draft,
    Approval,
    Unknown,
    SecurityStop
);
core_conversion!(WireRecordState, RecordState, Queued, Unknown, Applied);
core_conversion!(WireAccessMode, AccessMode, Locked, Local, Remote);
core_conversion!(
    WireGoalState,
    GoalState,
    Inactive,
    Active,
    Satisfied,
    Completed,
    Exhausted
);

impl WakeEvent {
    pub fn parse(value: &str) -> Option<Self> {
        value.trim().to_lowercase().parse().ok()
    }
    pub const fn core_mask(self) -> u32 {
        match self {
            Self::Wildcard => types::WAKE_ALL_MASK,
            Self::Quiescent => types::WAKE_QUIESCENT,
            Self::GoalStep => types::WAKE_GOAL_STEP,
            Self::GoalCompleted => types::WAKE_GOAL_COMPLETED,
            Self::GoalStalled => types::WAKE_GOAL_STALLED,
            Self::Unstuck => types::WAKE_UNSTUCK,
            Self::InterventionNeeded => types::WAKE_INTERVENTION_NEEDED,
        }
    }
}

impl TryFrom<u32> for WakeEvent {
    type Error = WireEnumError;
    fn try_from(value: u32) -> Result<Self, Self::Error> {
        Self::ALL
            .iter()
            .copied()
            .find(|event| event.core_mask() == value)
            .ok_or_else(|| WireEnumError {
                kind: "WakeEvent",
                value: value.to_string(),
            })
    }
}

/// A stable refusal code supplied by the verified core, with no parallel map.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, thiserror::Error)]
#[serde(transparent)]
#[error("{0}")]
pub struct RefusalCode(&'static str);

impl RefusalCode {
    pub const fn as_code(self) -> &'static str {
        self.0
    }
}

impl From<types::CoreError> for RefusalCode {
    fn from(error: types::CoreError) -> Self {
        Self(error.as_code())
    }
}
