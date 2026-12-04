//! Mailbox sequence and applied-record compaction FSM (`HS-VCORE-002`, `HS-VCORE-003`).
//!
//! The mailbox is modelled by counters only: `record_count` records are retained in the
//! active window, `applied_count` of them are `Applied`; the remaining
//! `record_count - applied_count` records are `Queued` or `Unknown` and are never evicted.

use crate::types::{CoreError, MAX_U64};

/// Counter snapshot of one session mailbox.
///
/// Well-formed states satisfy `applied_count <= record_count <= max_records`.
#[cfg_attr(feature = "debug", derive(Debug, PartialEq, Eq))]
#[derive(Clone, Copy)]
pub struct MailboxState {
    /// Last assigned sequence number (`0` = nothing assigned yet).
    pub sequence: u64,
    /// Records currently retained in the active window.
    pub record_count: u32,
    /// Retained records whose state is `RecordState::Applied`.
    pub applied_count: u32,
    /// Active window bound (default `DEFAULT_MAX_RECORDS`).
    pub max_records: u32,
    /// A notification over the window is in flight; compaction is suspended.
    pub notification_active: bool,
}

/// Result of an admitted enqueue.
#[cfg_attr(feature = "debug", derive(Debug, PartialEq, Eq))]
#[derive(Clone, Copy)]
pub struct EnqueueOutcome {
    pub state: MailboxState,
    /// Sequence number assigned to the new record (`== state.sequence`).
    pub assigned_sequence: u64,
    /// Number of `Applied` records evicted to make room (`0` or `1`).
    pub evicted_applied: u32,
}

/// Window after making room for one record.
#[cfg_attr(feature = "debug", derive(Debug, PartialEq, Eq))]
#[derive(Clone, Copy)]
pub struct RoomOutcome {
    pub state: MailboxState,
    pub evicted_applied: u32,
}

/// Refuses with `SequenceExhausted` once the sequence reached `u64::MAX`.
pub fn check_sequence_available(sequence: u64) -> Result<(), CoreError> {
    if sequence == MAX_U64 {
        Err(CoreError::SequenceExhausted)
    } else {
        Ok(())
    }
}

/// Refuses with `InvalidCompaction` unless `applied_count <= record_count <= max_records`.
pub fn check_mailbox_consistent(state: MailboxState) -> Result<(), CoreError> {
    if state.applied_count > state.record_count {
        Err(CoreError::InvalidCompaction)
    } else if state.record_count > state.max_records {
        Err(CoreError::InvalidCompaction)
    } else {
        Ok(())
    }
}

/// Refuses with `QueueCapacityExceeded` unless an `Applied` record may be evicted now.
pub fn check_compactable(state: MailboxState) -> Result<(), CoreError> {
    if state.notification_active {
        Err(CoreError::QueueCapacityExceeded)
    } else if state.applied_count == 0 {
        Err(CoreError::QueueCapacityExceeded)
    } else {
        Ok(())
    }
}

/// Evicts exactly one `Applied` record. `Queued` and `Unknown` records are never evicted,
/// and the sequence is never touched.
///
/// ```
/// use sanctuary_core::{compact_one_applied, MailboxState};
/// let s = MailboxState { sequence: 7, record_count: 3, applied_count: 2, max_records: 32, notification_active: false };
/// let c = compact_one_applied(s).ok().map(|c| (c.record_count, c.applied_count, c.sequence));
/// assert_eq!(c, Some((2, 1, 7)));
/// ```
pub fn compact_one_applied(state: MailboxState) -> Result<MailboxState, CoreError> {
    check_mailbox_consistent(state)?;
    check_compactable(state)?;
    Ok(MailboxState {
        sequence: state.sequence,
        record_count: state.record_count - 1,
        applied_count: state.applied_count - 1,
        max_records: state.max_records,
        notification_active: state.notification_active,
    })
}

/// Makes room for one new record: no-op below the bound, otherwise evicts one `Applied` record.
pub fn make_room(state: MailboxState) -> Result<RoomOutcome, CoreError> {
    if state.record_count < state.max_records {
        Ok(RoomOutcome {
            state,
            evicted_applied: 0,
        })
    } else {
        let compacted = compact_one_applied(state)?;
        Ok(RoomOutcome {
            state: compacted,
            evicted_applied: 1,
        })
    }
}

/// Admits one new `Queued` record and assigns it `sequence + 1`.
///
/// Precedence: `SequenceExhausted` > `InvalidCompaction` > `QueueCapacityExceeded`.
///
/// ```
/// use sanctuary_core::{enqueue_record, MailboxState};
/// let s = MailboxState { sequence: 128, record_count: 32, applied_count: 10, max_records: 32, notification_active: false };
/// let o = enqueue_record(s).ok().map(|o| (o.assigned_sequence, o.state.record_count, o.evicted_applied));
/// assert_eq!(o, Some((129, 32, 1)));
/// ```
pub fn enqueue_record(state: MailboxState) -> Result<EnqueueOutcome, CoreError> {
    check_sequence_available(state.sequence)?;
    check_mailbox_consistent(state)?;
    let room = make_room(state)?;
    let next = room.state.sequence + 1;
    Ok(EnqueueOutcome {
        state: MailboxState {
            sequence: next,
            record_count: room.state.record_count + 1,
            applied_count: room.state.applied_count,
            max_records: room.state.max_records,
            notification_active: room.state.notification_active,
        },
        assigned_sequence: next,
        evicted_applied: room.evicted_applied,
    })
}

/// Marks one non-applied retained record as `Applied`.
///
/// Refuses with `InvalidCompaction` on an inconsistent window or when every retained record
/// is already applied.
pub fn mark_applied(state: MailboxState) -> Result<MailboxState, CoreError> {
    check_mailbox_consistent(state)?;
    if state.applied_count == state.record_count {
        return Err(CoreError::InvalidCompaction);
    }
    Ok(MailboxState {
        sequence: state.sequence,
        record_count: state.record_count,
        applied_count: state.applied_count + 1,
        max_records: state.max_records,
        notification_active: state.notification_active,
    })
}
