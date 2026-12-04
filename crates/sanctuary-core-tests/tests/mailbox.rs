//! Unit tests for the mailbox sequence / compaction FSM (`HS-VCORE-002`, `HS-VCORE-003`).

use sanctuary_core::*;

fn mb(sequence: u64, record_count: u32, applied_count: u32, notification_active: bool) -> MailboxState {
    MailboxState {
        sequence,
        record_count,
        applied_count,
        max_records: DEFAULT_MAX_RECORDS,
        notification_active,
    }
}

// Claim: below the window bound, enqueue assigns `sequence + 1`, grows the window by one, and
// evicts nothing (the record becomes `Queued`, so `applied_count` is unchanged).
#[test]
fn enqueue_below_bound_assigns_next_sequence() {
    let o = enqueue_record(mb(0, 0, 0, false));
    assert_eq!(
        o,
        Ok(EnqueueOutcome {
            state: mb(1, 1, 0, false),
            assigned_sequence: 1,
            evicted_applied: 0,
        })
    );
}

// Claim: at the bound, enqueue evicts exactly one `Applied` record and keeps the window at
// `max_records`; the sequence keeps growing past the legacy 32 / 128 ceilings.
#[test]
fn enqueue_at_bound_evicts_one_applied() {
    let o = enqueue_record(mb(128, 32, 10, false));
    assert_eq!(
        o,
        Ok(EnqueueOutcome {
            state: mb(129, 32, 9, false),
            assigned_sequence: 129,
            evicted_applied: 1,
        })
    );
}

// Claim: the last representable sequence `u64::MAX - 1 -> u64::MAX` is still admitted
// (boundary positive control for the exhaustion refusal below).
#[test]
fn enqueue_reaches_u64_max() {
    let o = enqueue_record(mb(MAX_U64 - 1, 0, 0, false)).map(|o| o.assigned_sequence);
    assert_eq!(o, Ok(MAX_U64));
}

// Claim: at `u64::MAX` enqueue fails closed with `SequenceExhausted` (never wraps to 0), and the
// refusal wins over capacity and consistency refusals.
#[test]
fn enqueue_at_u64_max_is_exhausted() {
    assert_eq!(enqueue_record(mb(MAX_U64, 0, 0, false)), Err(CoreError::SequenceExhausted));
    assert_eq!(enqueue_record(mb(MAX_U64, 32, 0, true)), Err(CoreError::SequenceExhausted));
    assert_eq!(enqueue_record(mb(MAX_U64, 5, 9, false)), Err(CoreError::SequenceExhausted));
}

// Claim: a full window with no `Applied` record, or with a notification in flight, fails closed
// with `QueueCapacityExceeded` instead of evicting `Queued` / `Unknown` records.
#[test]
fn full_window_without_evictable_record_refuses() {
    assert_eq!(enqueue_record(mb(32, 32, 0, false)), Err(CoreError::QueueCapacityExceeded));
    assert_eq!(enqueue_record(mb(32, 32, 32, true)), Err(CoreError::QueueCapacityExceeded));
    assert_eq!(compact_one_applied(mb(3, 3, 0, false)), Err(CoreError::QueueCapacityExceeded));
    assert_eq!(compact_one_applied(mb(3, 3, 3, true)), Err(CoreError::QueueCapacityExceeded));
}

// Claim: inconsistent windows (`applied > records` or `records > max`) are refused as
// `InvalidCompaction` (`state_corrupt`) and never arithmetically wrapped.
#[test]
fn inconsistent_window_is_state_corrupt() {
    assert_eq!(enqueue_record(mb(1, 2, 3, false)), Err(CoreError::InvalidCompaction));
    assert_eq!(enqueue_record(mb(1, 33, 1, false)), Err(CoreError::InvalidCompaction));
    assert_eq!(compact_one_applied(mb(1, 0, 1, false)), Err(CoreError::InvalidCompaction));
    assert_eq!(mark_applied(mb(1, 0, 1, false)), Err(CoreError::InvalidCompaction));
    assert_eq!(CoreError::InvalidCompaction.as_code(), "state_corrupt");
}

// Claim: compaction removes one applied record and keeps the sequence and non-applied count.
#[test]
fn compaction_keeps_sequence_and_pending_records() {
    assert_eq!(compact_one_applied(mb(77, 5, 2, false)), Ok(mb(77, 4, 1, false)));
}

// Claim: `mark_applied` converts one non-applied record and refuses once every record is applied.
#[test]
fn mark_applied_bounds() {
    assert_eq!(mark_applied(mb(4, 4, 3, false)), Ok(mb(4, 4, 4, false)));
    assert_eq!(mark_applied(mb(4, 4, 4, false)), Err(CoreError::InvalidCompaction));
}

// Claim: a zero-sized window can never admit a record (fail closed, no underflow).
#[test]
fn zero_window_refuses() {
    let s = MailboxState { max_records: 0, ..mb(0, 0, 0, false) };
    assert_eq!(enqueue_record(s), Err(CoreError::QueueCapacityExceeded));
}
