//! Core closed types, hex constants, and refusal codes (`SPEC-010`).

pub const MAX_U64: u64 = 0xFFFF_FFFF_FFFF_FFFF;
/// Saturation ceiling for monotone `u32` counters (`fired_count`).
pub const MAX_U32: u32 = 0xFFFF_FFFF;
pub const DEFAULT_MAX_RECORDS: u32 = 32;
pub const DEFAULT_GRACE_MS: u64 = 500;
pub const DEFAULT_MAX_NUDGES: u32 = 10;
pub const MS_PER_SEC: u64 = 1000;
/// `u64::MAX / 1000` precomputed to prevent overflow without fallible division.
pub const MAX_REMINDER_SECS: u64 = 0x0041_8937_4BC6_A7EF;

pub const WAKE_QUIESCENT: u32 = 0x0001;
pub const WAKE_GOAL_STEP: u32 = 0x0002;
pub const WAKE_GOAL_COMPLETED: u32 = 0x0004;
pub const WAKE_GOAL_STALLED: u32 = 0x0008;
pub const WAKE_UNSTUCK: u32 = 0x0010;
pub const WAKE_INTERVENTION_NEEDED: u32 = 0x0020;
pub const WAKE_ALL_MASK: u32 = 0x003F;
/// `INTERVENTION_NEEDED | GOAL_STALLED | GOAL_COMPLETED` (excludes `QUIESCENT`).
pub const DEFAULT_SUPERVISOR_MASK: u32 = 0x002C;
/// Complement of `WAKE_ALL_MASK`: bits that name no defined wake event.
pub const WAKE_UNDEFINED_BITS: u32 = 0xFFFF_FFC0;

#[cfg_attr(feature = "debug", derive(Debug, PartialEq, Eq))]
#[derive(Clone, Copy)]
pub enum Fence {
    Open,
    Held,
    Unknown,
}

#[cfg_attr(feature = "debug", derive(Debug, PartialEq, Eq))]
#[derive(Clone, Copy)]
pub enum InputState {
    Idle,
    Busy,
    Draft,
    Approval,
    Unknown,
    SecurityStop,
}

#[cfg_attr(feature = "debug", derive(Debug, PartialEq, Eq))]
#[derive(Clone, Copy)]
pub enum RecordState {
    Queued,
    Unknown,
    Applied,
}

#[cfg_attr(feature = "debug", derive(Debug, PartialEq, Eq))]
#[derive(Clone, Copy)]
pub enum AccessMode {
    Locked,
    Local,
    Remote,
}

pub fn access_rank(mode: AccessMode) -> u8 {
    match mode {
        AccessMode::Locked => 1,
        AccessMode::Local => 2,
        AccessMode::Remote => 3,
    }
}

#[cfg_attr(feature = "debug", derive(Debug, PartialEq, Eq))]
#[derive(Clone, Copy)]
pub enum GoalState {
    Inactive,
    Active,
    Satisfied,
    Completed,
    Exhausted,
}

#[cfg_attr(feature = "debug", derive(Debug, PartialEq, Eq))]
#[derive(Clone, Copy)]
pub enum DeliveryOutcome {
    Delivered,
    Failed,
}

#[cfg_attr(feature = "debug", derive(Debug, PartialEq, Eq))]
#[derive(Clone, Copy)]
pub enum GoalAction {
    None,
    AdvanceStep,
    CompleteGoal,
    SendNudge,
    EmitStalled,
}

#[cfg_attr(feature = "debug", derive(Debug, PartialEq, Eq))]
#[derive(Clone, Copy)]
pub enum WakeDecision {
    Skip,
    Fire,
}

#[cfg_attr(feature = "debug", derive(Debug, PartialEq, Eq))]
#[derive(Clone, Copy)]
pub enum ReminderDecision {
    Skip,
    Fire,
}

#[cfg_attr(feature = "debug", derive(Debug, PartialEq, Eq))]
#[derive(Clone, Copy)]
pub enum CoreError {
    SequenceExhausted,
    QueueCapacityExceeded,
    SecurityStopped,
    SessionStopped,
    SessionFrozen,
    ReconciliationRequired,
    FenceHeld,
    InputIneligible,
    LockedAccessImmutable,
    AccessExceedsGlobalCeiling,
    InvalidGoalSpec,
    GoalNotActive,
    GoalPredicateUnmet,
    NotQuiescent,
    AlreadyFrozen,
    NotFrozen,
    InvalidReminderSchedule,
    TimestampOverflow,
    InvalidCompaction,
    RunnerUnhealthy,
}

#[cfg(feature = "debug")]
impl CoreError {
    pub const fn as_code(self) -> &'static str {
        match self {
            CoreError::SequenceExhausted => "sequence_exhausted",
            CoreError::QueueCapacityExceeded => "queue_capacity_exceeded",
            CoreError::SecurityStopped => "security_stopped",
            CoreError::SessionStopped => "session_stopped",
            CoreError::SessionFrozen => "session_frozen",
            CoreError::ReconciliationRequired => "reconciliation_required",
            CoreError::FenceHeld => "fence_held",
            CoreError::InputIneligible => "input_ineligible",
            CoreError::LockedAccessImmutable => "locked_access_immutable",
            CoreError::AccessExceedsGlobalCeiling => "access_exceeds_global_ceiling",
            CoreError::InvalidGoalSpec => "invalid_goal_objective",
            CoreError::GoalNotActive => "goal_not_active",
            CoreError::GoalPredicateUnmet => "goal_predicate_unmet",
            CoreError::NotQuiescent => "not_quiescent",
            CoreError::AlreadyFrozen => "already_frozen",
            CoreError::NotFrozen => "not_frozen",
            CoreError::InvalidReminderSchedule => "invalid_reminder_schedule",
            CoreError::TimestampOverflow => "timestamp_overflow",
            CoreError::InvalidCompaction => "state_corrupt",
            CoreError::RunnerUnhealthy => "runner_unavailable",
        }
    }
}
