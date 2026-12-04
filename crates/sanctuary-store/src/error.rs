/// Stable refusal codes. Underlying I/O details are retained as error sources.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("invalid_state_directory")]
    InvalidStateDirectory,
    #[error("state_directory_not_private")]
    StateDirectoryNotPrivate,
    #[error("state_lock_unavailable")]
    StateLockUnavailable(#[source] std::io::Error),
    #[error("invalid_state_lock")]
    InvalidStateLock,
    #[error("host_already_active")]
    HostAlreadyActive,
    #[error("state_update_unknown")]
    StateUpdateUnknown,
    #[error("state_missing")]
    StateMissing,
    #[error("state_unreadable")]
    StateUnreadable(#[source] std::io::Error),
    #[error("state_not_private")]
    StateNotPrivate,
    #[error("state_corrupt")]
    StateCorrupt,
    #[error("state_capacity_exceeded")]
    StateCapacityExceeded,
    #[error("state_write_failed")]
    StateWriteFailed(#[source] std::io::Error),
    #[error("state_sync_unknown")]
    StateSyncUnknown(#[source] std::io::Error),
    #[error("invalid_model_selection")]
    InvalidModelSelection,
    #[error("invalid_detach_key")]
    InvalidDetachKey,
    #[error("unsupported_access_mode")]
    UnsupportedAccessMode,
    #[error("invalid_feature_value")]
    InvalidFeatureValue,
    #[error("access_exceeds_global_ceiling")]
    AccessExceedsGlobalCeiling,
    #[error("invalid_execution")]
    InvalidExecution,
    #[error("invalid_socket_path")]
    InvalidSocketPath,
}

impl StoreError {
    pub const fn as_code(&self) -> &'static str {
        match self {
            Self::InvalidStateDirectory => "invalid_state_directory",
            Self::StateDirectoryNotPrivate => "state_directory_not_private",
            Self::StateLockUnavailable(_) => "state_lock_unavailable",
            Self::InvalidStateLock => "invalid_state_lock",
            Self::HostAlreadyActive => "host_already_active",
            Self::StateUpdateUnknown => "state_update_unknown",
            Self::StateMissing => "state_missing",
            Self::StateUnreadable(_) => "state_unreadable",
            Self::StateNotPrivate => "state_not_private",
            Self::StateCorrupt => "state_corrupt",
            Self::StateCapacityExceeded => "state_capacity_exceeded",
            Self::StateWriteFailed(_) => "state_write_failed",
            Self::StateSyncUnknown(_) => "state_sync_unknown",
            Self::InvalidModelSelection => "invalid_model_selection",
            Self::InvalidDetachKey => "invalid_detach_key",
            Self::UnsupportedAccessMode => "unsupported_access_mode",
            Self::InvalidFeatureValue => "invalid_feature_value",
            Self::AccessExceedsGlobalCeiling => "access_exceeds_global_ceiling",
            Self::InvalidExecution => "invalid_execution",
            Self::InvalidSocketPath => "invalid_socket_path",
        }
    }
}
