import SanctuaryCore.SanctuaryCore

open Aeneas Aeneas.Std Result sanctuary_core

namespace SanctuaryCore.Proofs

/-! ## Core combinator lemmas for Aeneas `Result` and Rust `?` -/

private theorem result_bind_eq_ok {α β : Type} {r : Result α} {k : α → Result β} {y : β}
    (h : (do let x ← r; k x) = ok y) : ∃ x, r = ok x ∧ k x = ok y := by
  cases r with
  | ret x => exact ⟨x, rfl, by simpa using h⟩
  | vis e cont => simp at h
  | div => simp at h

private theorem try_branch_ok {α β : Type} (a : α) :
    core.result.Result.Insts.CoreOpsTry.branch (E := β) (core.result.Result.Ok a) =
      ok (core.ops.control_flow.ControlFlow.Continue a) := by
  rfl

private theorem try_branch_err {α β : Type} (e : β) :
    core.result.Result.Insts.CoreOpsTry.branch (T := α) (core.result.Result.Err e) =
      ok (core.ops.control_flow.ControlFlow.Break (core.result.Result.Err e)) := by
  rfl

private theorem from_residual_err {α β : Type} (e : β) :
    core.result.Result.Insts.CoreOpsTry_traitFromResidualResult.from_residual
      α (core.convert.FromSame β) (core.result.Result.Err e) =
      ok (core.result.Result.Err e) := by
  simp [core.result.Result.Insts.CoreOpsTry_traitFromResidualResult.from_residual]

/-! ## Scalar arithmetic lemmas (U32 / U64) -/

private theorem max_u64_val : types.MAX_U64.val = 18446744073709551615 := by
  unfold types.MAX_U64; decide

private theorem max_u32_val : types.MAX_U32.val = 4294967295 := by
  unfold types.MAX_U32; decide

private theorem max_reminder_secs_val : types.MAX_REMINDER_SECS.val = 18446744073709551 := by
  unfold types.MAX_REMINDER_SECS; decide

private theorem ms_per_sec_val : types.MS_PER_SEC.val = 1000 := by
  unfold types.MS_PER_SEC; decide

private theorem u32_one_val : (1#u32 : Std.U32).val = 1 := by decide

private theorem u64_one_val : (1#u64 : Std.U64).val = 1 := by decide

private theorem u32_zero_val : (0#u32 : Std.U32).val = 0 := by decide

private theorem uadd_ok_val {ty} {x y z : UScalar ty} (h : x + y = ok z) :
    z.val = x.val + y.val := by
  have he := UScalar.add_equiv x y
  rw [h, Result.match.ok] at he
  exact he.2.1

private theorem usub_ok_val {ty} {x y z : UScalar ty} (h : x - y = ok z) :
    z.val = x.val - y.val ∧ y.val ≤ x.val := by
  have he := UScalar.sub_equiv x y
  rw [h, Result.match.ok] at he
  refine ⟨?_, he.1⟩
  omega

private theorem umul_ok_val {ty} {x y z : UScalar ty} (h : x * y = ok z) :
    z.val = x.val * y.val := by
  have he := UScalar.mul_equiv x y
  have hm : UScalar.mul x y = ok z := h
  rw [hm, Result.match.ok] at he
  exact he.2.1

private theorem uadd_exists {ty} (x y : UScalar ty) (hb : x.val + y.val < 2 ^ ty.numBits) :
    ∃ z, x + y = ok z ∧ z.val = x.val + y.val := by
  have he := UScalar.add_equiv x y
  split at he
  · rename_i z hz
    exact ⟨z, Result.match.isOk.mp hz, he.2.1⟩
  · simp [UScalar.inBounds] at he
    omega
  · exact he.elim

private theorem usub_exists {ty} (x y : UScalar ty) (hb : y.val ≤ x.val) :
    ∃ z, x - y = ok z ∧ z.val = x.val - y.val := by
  have he := UScalar.sub_equiv x y
  split at he
  · rename_i z hz
    exact ⟨z, Result.match.isOk.mp hz, by omega⟩
  · omega
  · exact he.elim

private theorem umul_exists {ty} (x y : UScalar ty) (hb : x.val * y.val ≤ UScalar.max ty) :
    ∃ z, x * y = ok z ∧ z.val = x.val * y.val := by
  have he := UScalar.mul_equiv x y
  split at he
  · rename_i z hz
    exact ⟨z, Result.match.isOk.mp hz, he.2.1⟩
  · omega
  · exact he.elim

private theorem sat_inc_spec (x : Std.U32) :
    ∃ z, hooks.saturating_increment x = ok z ∧
      (x = types.MAX_U32 → z = types.MAX_U32) ∧
      (x ≠ types.MAX_U32 → z.val = x.val + 1) := by
  unfold hooks.saturating_increment
  by_cases hx : x = types.MAX_U32
  · exact ⟨types.MAX_U32, by simp [hx], fun _ => rfl, fun h => absurd hx h⟩
  · have hne : x.val ≠ 4294967295 := by
      intro hv
      apply hx
      apply UScalar.eq_of_val_eq
      rw [max_u32_val]
      exact hv
    have hlt := x.hBounds
    have hb : x.val + (1#u32).val < 2 ^ UScalarTy.U32.numBits := by
      simp [UScalarTy.numBits] at hlt ⊢
      omega
    obtain ⟨z, hz, hzv⟩ := uadd_exists x 1#u32 hb
    refine ⟨z, by simp [hx, hz], fun h => absurd h hx, fun _ => ?_⟩
    rw [hzv]
    rfl

/-! ## Mailbox helper specifications -/

private theorem check_seq_ok {seq : Std.U64}
    (h : mailbox.check_sequence_available seq = ok (core.result.Result.Ok ())) :
    seq.val < types.MAX_U64.val := by
  unfold mailbox.check_sequence_available at h
  by_cases hs : seq = types.MAX_U64
  · simp [hs] at h
  · have hb := seq.hBounds
    have hne : seq.val ≠ types.MAX_U64.val := fun hv => hs (UScalar.eq_of_val_eq hv)
    rw [max_u64_val] at hne ⊢
    simp [UScalarTy.numBits] at hb
    omega

private theorem check_consistent_ok {st : mailbox.MailboxState}
    (h : mailbox.check_mailbox_consistent st = ok (core.result.Result.Ok ())) :
    st.applied_count.val ≤ st.record_count.val ∧ st.record_count.val ≤ st.max_records.val := by
  unfold mailbox.check_mailbox_consistent at h
  by_cases h1 : st.applied_count > st.record_count
  · simp [h1] at h
  · by_cases h2 : st.record_count > st.max_records
    · simp [h1, h2] at h
    · simp only [gt_iff_lt, UScalar.lt_equiv, not_lt] at h1 h2
      exact ⟨h1, h2⟩

private theorem check_compactable_ok {st : mailbox.MailboxState}
    (h : mailbox.check_compactable st = ok (core.result.Result.Ok ())) :
    st.notification_active = false ∧ 0 < st.applied_count.val := by
  unfold mailbox.check_compactable at h
  cases hn : st.notification_active
  · by_cases h0 : st.applied_count = 0#u32
    · simp [hn, h0] at h
    · refine ⟨rfl, ?_⟩
      have : st.applied_count.val ≠ 0 := fun hv => h0 (UScalar.eq_of_val_eq (by simpa using hv))
      omega
  · simp [hn] at h

private theorem compact_spec {st c : mailbox.MailboxState}
    (h : mailbox.compact_one_applied st = ok (core.result.Result.Ok c)) :
    st.applied_count.val ≤ st.record_count.val ∧ st.record_count.val ≤ st.max_records.val ∧
    st.notification_active = false ∧ 0 < st.applied_count.val ∧
    c.record_count.val + 1 = st.record_count.val ∧
    c.applied_count.val + 1 = st.applied_count.val ∧
    c.sequence = st.sequence ∧ c.max_records = st.max_records ∧
    c.notification_active = st.notification_active := by
  unfold mailbox.compact_one_applied at h
  obtain ⟨r0, hr0, h⟩ := result_bind_eq_ok h
  cases r0 with
  | Err e => simp [try_branch_err, from_residual_err] at h
  | Ok u =>
    cases u
    have hc := check_consistent_ok hr0
    simp only [try_branch_ok, bind_ok] at h
    obtain ⟨r1, hr1, h⟩ := result_bind_eq_ok h
    cases r1 with
    | Err e => simp [try_branch_err, from_residual_err] at h
    | Ok u1 =>
      cases u1
      have hk := check_compactable_ok hr1
      simp only [try_branch_ok, bind_ok] at h
      obtain ⟨i, hi, h⟩ := result_bind_eq_ok h
      obtain ⟨i1, hi1, h⟩ := result_bind_eq_ok h
      simp only [Result.ok.injEq, core.result.Result.Ok.injEq] at h
      subst h
      have hiv := usub_ok_val hi
      have hi1v := usub_ok_val hi1
      rw [u32_one_val] at hiv hi1v
      refine ⟨hc.1, hc.2, hk.1, hk.2, ?_, ?_, rfl, rfl, rfl⟩ <;> simp only <;> omega

private theorem make_room_spec {st : mailbox.MailboxState} {r : mailbox.RoomOutcome}
    (h : mailbox.make_room st = ok (core.result.Result.Ok r)) :
    r.state.sequence = st.sequence ∧ r.state.max_records = st.max_records ∧
    r.state.record_count.val < st.max_records.val ∧
    r.evicted_applied.val ≤ 1 ∧
    r.state.record_count.val + r.evicted_applied.val = st.record_count.val ∧
    r.state.applied_count.val + r.evicted_applied.val = st.applied_count.val := by
  unfold mailbox.make_room at h
  by_cases hlt : st.record_count < st.max_records
  · simp only [hlt, ↓reduceIte, Result.ok.injEq, core.result.Result.Ok.injEq] at h
    subst h
    simp only [UScalar.lt_equiv] at hlt
    refine ⟨rfl, rfl, hlt, ?_, ?_, ?_⟩ <;> simp
  · simp only [hlt, ↓reduceIte] at h
    obtain ⟨r0, hr0, h⟩ := result_bind_eq_ok h
    cases r0 with
    | Err e => simp [try_branch_err, from_residual_err] at h
    | Ok c =>
      simp only [try_branch_ok, bind_ok, Result.ok.injEq, core.result.Result.Ok.injEq] at h
      subst h
      have hc := compact_spec hr0
      simp only [UScalar.lt_equiv, not_lt] at hlt
      refine ⟨hc.2.2.2.2.2.2.1, hc.2.2.2.2.2.2.2.1, ?_, ?_, ?_, ?_⟩ <;> simp <;> omega

private theorem enqueue_spec {st : mailbox.MailboxState} {o : mailbox.EnqueueOutcome}
    (h : mailbox.enqueue_record st = ok (core.result.Result.Ok o)) :
    st.sequence.val < types.MAX_U64.val ∧
    st.applied_count.val ≤ st.record_count.val ∧ st.record_count.val ≤ st.max_records.val ∧
    o.assigned_sequence.val = st.sequence.val + 1 ∧
    o.state.sequence = o.assigned_sequence ∧
    o.state.max_records = st.max_records ∧
    o.state.record_count.val ≤ st.max_records.val ∧
    o.evicted_applied.val ≤ 1 ∧
    o.state.record_count.val + o.evicted_applied.val = st.record_count.val + 1 ∧
    o.state.applied_count.val + o.evicted_applied.val = st.applied_count.val := by
  unfold mailbox.enqueue_record at h
  obtain ⟨r0, hr0, h⟩ := result_bind_eq_ok h
  cases r0 with
  | Err e => simp [try_branch_err, from_residual_err] at h
  | Ok u =>
    cases u
    have hseq := check_seq_ok hr0
    simp only [try_branch_ok, bind_ok] at h
    obtain ⟨r1, hr1, h⟩ := result_bind_eq_ok h
    cases r1 with
    | Err e => simp [try_branch_err, from_residual_err] at h
    | Ok u1 =>
      cases u1
      have hc := check_consistent_ok hr1
      simp only [try_branch_ok, bind_ok] at h
      obtain ⟨r2, hr2, h⟩ := result_bind_eq_ok h
      cases r2 with
      | Err e => simp [try_branch_err, from_residual_err] at h
      | Ok room =>
        have hm := make_room_spec hr2
        simp only [try_branch_ok, bind_ok] at h
        obtain ⟨nx, hnx, h⟩ := result_bind_eq_ok h
        obtain ⟨rc, hrc, h⟩ := result_bind_eq_ok h
        simp only [Result.ok.injEq, core.result.Result.Ok.injEq] at h
        subst h
        have hnxv := uadd_ok_val hnx
        have hrcv := uadd_ok_val hrc
        rw [u64_one_val] at hnxv
        rw [u32_one_val] at hrcv
        rw [hm.1] at hnxv
        refine ⟨hseq, hc.1, hc.2, hnxv, rfl, hm.2.1, ?_, hm.2.2.2.1, ?_, hm.2.2.2.2.2⟩ <;>
          simp only <;> omega

/-! ## 1. `mailbox_seq_strictly_monotonic` (`HS-THM-001`) -/

/-- Every admitted enqueue assigns exactly `sequence + 1` (strictly increasing, never wrapping),
    `u64::MAX` fails closed with `SequenceExhausted`, and compaction never touches the sequence. -/
theorem mailbox_seq_strictly_monotonic (s c : mailbox.MailboxState) (o : mailbox.EnqueueOutcome) :
    (s.sequence = types.MAX_U64 →
      mailbox.enqueue_record s =
        ok (core.result.Result.Err types.CoreError.SequenceExhausted)) ∧
    (mailbox.enqueue_record s = ok (core.result.Result.Ok o) →
      s.sequence.val < types.MAX_U64.val ∧
      o.assigned_sequence.val = s.sequence.val + 1 ∧
      o.state.sequence = o.assigned_sequence ∧
      s.sequence.val < o.state.sequence.val) ∧
    (mailbox.compact_one_applied s = ok (core.result.Result.Ok c) → c.sequence = s.sequence) := by
  refine ⟨?_, ?_, ?_⟩
  · intro hs
    simp [mailbox.enqueue_record, mailbox.check_sequence_available, hs, try_branch_err,
      from_residual_err]
  · intro h
    have he := enqueue_spec h
    refine ⟨he.1, he.2.2.2.1, he.2.2.2.2.1, ?_⟩
    rw [he.2.2.2.2.1, he.2.2.2.1]
    omega
  · intro h
    exact (compact_spec h).2.2.2.2.2.2.1

/-! ## 2. `mailbox_compaction_zero_loss` (`HS-THM-002`) -/

/-- Compaction evicts exactly one `Applied` record and only when no notification is active;
    the number of non-applied (`Queued` / `Unknown`) records is preserved by compaction and grows by
    exactly one on every admitted enqueue; the window never exceeds `max_records`; a full window with
    no evictable `Applied` record fails closed with `QueueCapacityExceeded`. -/
theorem mailbox_compaction_zero_loss (s c : mailbox.MailboxState) (o : mailbox.EnqueueOutcome) :
    (mailbox.compact_one_applied s = ok (core.result.Result.Ok c) →
      s.notification_active = false ∧ 0 < s.applied_count.val ∧
      c.record_count.val + 1 = s.record_count.val ∧
      c.applied_count.val + 1 = s.applied_count.val ∧
      c.record_count.val - c.applied_count.val = s.record_count.val - s.applied_count.val) ∧
    (mailbox.enqueue_record s = ok (core.result.Result.Ok o) →
      o.state.record_count.val ≤ s.max_records.val ∧
      o.evicted_applied.val ≤ 1 ∧
      o.state.applied_count.val ≤ s.applied_count.val ∧
      o.state.record_count.val - o.state.applied_count.val =
        s.record_count.val - s.applied_count.val + 1) ∧
    (s.sequence ≠ types.MAX_U64 →
      s.applied_count.val ≤ s.record_count.val →
      s.record_count = s.max_records →
      (s.applied_count.val = 0 ∨ s.notification_active = true) →
      mailbox.enqueue_record s =
        ok (core.result.Result.Err types.CoreError.QueueCapacityExceeded)) := by
  refine ⟨?_, ?_, ?_⟩
  · intro h
    have hc := compact_spec h
    refine ⟨hc.2.2.1, hc.2.2.2.1, hc.2.2.2.2.1, hc.2.2.2.2.2.1, ?_⟩
    omega
  · intro h
    have he := enqueue_spec h
    refine ⟨he.2.2.2.2.2.2.1, he.2.2.2.2.2.2.2.1, ?_, ?_⟩ <;> omega
  · intro hseq hac hfull hno
    have hnlt1 : ¬ (s.applied_count > s.record_count) := by
      simp only [gt_iff_lt, UScalar.lt_equiv, not_lt]; exact hac
    have hnlt2 : ¬ (s.record_count > s.max_records) := by
      rw [hfull]; simp
    have hnlt3 : ¬ (s.record_count < s.max_records) := by
      rw [hfull]; simp
    have hcons : mailbox.check_mailbox_consistent s = ok (core.result.Result.Ok ()) := by
      simp [mailbox.check_mailbox_consistent, hnlt1, hnlt2]
    have hcomp : mailbox.check_compactable s =
        ok (core.result.Result.Err types.CoreError.QueueCapacityExceeded) := by
      unfold mailbox.check_compactable
      rcases hno with h0 | hn
      · have hz : s.applied_count = 0#u32 := UScalar.eq_of_val_eq (by simpa using h0)
        cases hna : s.notification_active <;> simp [hz]
      · simp [hn]
    simp [mailbox.enqueue_record, mailbox.check_sequence_available, hseq, hcons, mailbox.make_room,
      hnlt3, mailbox.compact_one_applied, hcomp, try_branch_ok, try_branch_err, from_residual_err]

/-! ## 10. `freeze_unfreeze_fence_roundtrip` (`HS-THM-010`) -/

/-- `freeze` refuses an already-frozen session and `unfreeze` a non-frozen one; an admitted
    freeze saves the fence and preserves both stop latches, and its unfreeze restores the fence;
    the round trip is not vacuous: from every unfrozen state both steps succeed and return the
    original fence with the latches, input state and access mode intact. -/
theorem freeze_unfreeze_fence_roundtrip (s s1 : fence.SessionGuardState) :
    (s.frozen = true →
      fence.freeze_session s = ok (core.result.Result.Err types.CoreError.AlreadyFrozen)) ∧
    (s.frozen = false →
      fence.unfreeze_session s = ok (core.result.Result.Err types.CoreError.NotFrozen)) ∧
    (fence.freeze_session s = ok (core.result.Result.Ok s1) →
      s.frozen = false ∧ s1.frozen = true ∧ s1.pre_freeze_fence = s.fence ∧
      s1.security_stopped = s.security_stopped ∧ s1.stop_requested = s.stop_requested ∧
      ∃ s2, fence.unfreeze_session s1 = ok (core.result.Result.Ok s2) ∧
        s2.fence = s.fence ∧ s2.frozen = false ∧
        s2.security_stopped = s.security_stopped ∧ s2.stop_requested = s.stop_requested ∧
        s2.input_state = s.input_state ∧ s2.access_mode = s.access_mode) ∧
    (s.frozen = false →
      ∃ s1 s2, fence.freeze_session s = ok (core.result.Result.Ok s1) ∧
        fence.unfreeze_session s1 = ok (core.result.Result.Ok s2) ∧
        s1.frozen = true ∧ s1.pre_freeze_fence = s.fence ∧
        s2.fence = s.fence ∧ s2.frozen = false ∧
        s2.security_stopped = s.security_stopped ∧ s2.stop_requested = s.stop_requested ∧
        s2.input_state = s.input_state ∧ s2.access_mode = s.access_mode) := by
  refine ⟨?_, ?_, ?_, ?_⟩
  · intro hf
    simp [fence.freeze_session, hf]
  · intro hf
    simp [fence.unfreeze_session, hf]
  · intro h
    unfold fence.freeze_session at h
    cases hf : s.frozen with
    | true => simp [hf] at h
    | false =>
      simp only [hf] at h
      simp at h
      subst h
      exact ⟨rfl, rfl, rfl, rfl, rfl, _, rfl, rfl, rfl, rfl, rfl, rfl, rfl⟩
  · intro hf
    rcases s with ⟨f, pf, i, a, fr, st, se⟩
    simp only at hf
    subst hf
    refine ⟨⟨f, f, i, a, true, st, se⟩, ⟨f, f, i, a, false, st, se⟩, ?_, ?_, rfl, rfl, rfl, rfl,
      rfl, rfl, rfl, rfl⟩
    · simp [fence.freeze_session]
    · simp [fence.unfreeze_session]

/-! ## 3. `fence_delivery_safety` (`HS-THM-003`) -/

/-- Delivery is admitted iff the fence is open, the session is neither frozen, stopped nor
    security-stopped, and the input is idle; every refusal carries the exact code in the precedence
    `security_stopped > session_stopped > session_frozen > reconciliation_required > fence_held >
    input_ineligible`. -/
theorem fence_delivery_safety (s : fence.SessionGuardState) :
    (fence.admit_delivery s = ok (core.result.Result.Ok ()) ↔
      s.fence = types.Fence.Open ∧ s.frozen = false ∧ s.stop_requested = false ∧
      s.security_stopped = false ∧ s.input_state = types.InputState.Idle) ∧
    (s.security_stopped = true ∨ s.input_state = types.InputState.SecurityStop →
      fence.admit_delivery s = ok (core.result.Result.Err types.CoreError.SecurityStopped)) ∧
    (s.security_stopped = false → s.input_state ≠ types.InputState.SecurityStop →
      s.stop_requested = true →
      fence.admit_delivery s = ok (core.result.Result.Err types.CoreError.SessionStopped)) ∧
    (s.security_stopped = false → s.input_state ≠ types.InputState.SecurityStop →
      s.stop_requested = false → s.frozen = true →
      fence.admit_delivery s = ok (core.result.Result.Err types.CoreError.SessionFrozen)) ∧
    (s.security_stopped = false → s.input_state ≠ types.InputState.SecurityStop →
      s.stop_requested = false → s.frozen = false → s.fence = types.Fence.Unknown →
      fence.admit_delivery s =
        ok (core.result.Result.Err types.CoreError.ReconciliationRequired)) ∧
    (s.security_stopped = false → s.input_state ≠ types.InputState.SecurityStop →
      s.stop_requested = false → s.frozen = false → s.fence = types.Fence.Held →
      fence.admit_delivery s = ok (core.result.Result.Err types.CoreError.FenceHeld)) ∧
    (s.security_stopped = false → s.input_state ≠ types.InputState.SecurityStop →
      s.stop_requested = false → s.frozen = false →
      s.fence = types.Fence.Open → s.input_state ≠ types.InputState.Idle →
      fence.admit_delivery s = ok (core.result.Result.Err types.CoreError.InputIneligible)) := by
  rcases s with ⟨f, pf, i, a, fr, st, se⟩
  cases f <;> cases i <;> cases fr <;> cases st <;> cases se <;>
    simp [fence.admit_delivery, fence.check_not_security_stopped, fence.is_security_latched,
      fence.check_not_stop_requested, fence.check_not_frozen, fence.check_fence_open,
      fence.check_input_idle, try_branch_ok, try_branch_err, from_residual_err]

/-! ## 4. `security_stop_and_locked_irreversible` (`HS-THM-004`) -/

/-- Frame lemma: every admitted guard command either keeps the security latch fields and the
    access mode or (for the latching / access commands) moves them only in the allowed direction. -/
private theorem guard_latches_preserved (s s' : fence.SessionGuardState) (cmd : fence.GuardCommand)
    (h : fence.apply_guard_command s cmd = ok (core.result.Result.Ok s')) :
    (s.security_stopped = true → s'.security_stopped = true) ∧
    (s.input_state = types.InputState.SecurityStop →
      s'.input_state = types.InputState.SecurityStop) ∧
    (s.access_mode = types.AccessMode.Locked → s'.access_mode = types.AccessMode.Locked) := by
  rcases s with ⟨f, pf, i, a, fr, st, se⟩
  cases cmd with
  | HoldFence =>
    cases fr <;> cases f <;> cases pf <;>
      simp [fence.apply_guard_command, fence.hold_fence, fence.check_fence_known,
        fence.check_saved_fence_known, fence.with_fence, try_branch_ok, try_branch_err,
        from_residual_err] at h <;> subst h <;> simp
  | MarkFenceUnknown =>
    cases fr <;> simp [fence.apply_guard_command, fence.mark_fence_unknown,
      fence.with_fence] at h <;> subst h <;> simp
  | TriggerSecurityStop =>
    simp [fence.apply_guard_command, fence.trigger_security_stop] at h; subst h; simp
  | RequestStop =>
    simp [fence.apply_guard_command, fence.request_stop] at h; subst h; simp
  | ReleaseFence =>
    cases se <;> cases i <;> cases fr <;> cases f <;>
      simp [fence.apply_guard_command, fence.release_fence, fence.check_not_security_stopped,
        fence.is_security_latched, fence.check_not_frozen, fence.with_fence, try_branch_ok,
        try_branch_err, from_residual_err] at h <;> subst h <;> simp
  | SetInputState nx =>
    cases se <;> cases i <;> cases nx <;>
      simp [fence.apply_guard_command, fence.set_input_state, fence.check_not_security_stopped,
        fence.is_security_latched, fence.check_not_unknown_to_idle, fence.with_input_state,
        fence.trigger_security_stop, try_branch_ok, try_branch_err, from_residual_err] at h <;>
      subst h <;> simp
  | ReconcileInputState hl n =>
    by_cases hn : n = 0#u32
    · subst hn
      cases se <;> cases i <;> cases st <;> cases hl <;>
        simp [fence.apply_guard_command, fence.reconcile_input_state,
          fence.check_reconcile_allowed, fence.check_not_security_stopped,
          fence.is_security_latched, fence.check_not_stop_requested, fence.check_runner_healthy,
          try_branch_ok, try_branch_err, from_residual_err] at h <;> subst h <;> simp
    · cases se <;> cases i <;> cases st <;> cases hl <;>
        simp [fence.apply_guard_command, fence.reconcile_input_state,
          fence.check_reconcile_allowed, fence.check_not_security_stopped,
          fence.is_security_latched, fence.check_not_stop_requested, fence.check_runner_healthy,
          hn, try_branch_ok, try_branch_err, from_residual_err] at h
  | ReconcileFence hl n =>
    by_cases hn : n = 0#u32
    · subst hn
      cases se <;> cases i <;> cases st <;> cases hl <;> cases fr <;> cases f <;>
        simp [fence.apply_guard_command, fence.reconcile_fence,
          fence.check_reconcile_allowed, fence.check_not_security_stopped,
          fence.is_security_latched, fence.check_not_stop_requested, fence.check_runner_healthy,
          fence.check_not_frozen, fence.with_fence, try_branch_ok, try_branch_err,
          from_residual_err] at h <;> subst h <;> simp
    · cases se <;> cases i <;> cases st <;> cases hl <;>
        simp [fence.apply_guard_command, fence.reconcile_fence,
          fence.check_reconcile_allowed, fence.check_not_security_stopped,
          fence.is_security_latched, fence.check_not_stop_requested, fence.check_runner_healthy,
          hn, try_branch_ok, try_branch_err, from_residual_err] at h
  | SetAccessMode rq gm =>
    cases a <;> cases rq <;> cases gm <;>
      simp [fence.apply_guard_command, fence.set_access_mode, fence.check_locked_immutable,
        fence.check_access_ceiling, types.access_rank, try_branch_ok, try_branch_err,
        from_residual_err] at h <;> subst h <;> simp
  | Freeze =>
    cases fr <;> simp [fence.apply_guard_command, fence.freeze_session] at h; subst h; simp
  | Unfreeze =>
    cases fr <;> simp [fence.apply_guard_command, fence.unfreeze_session] at h; subst h; simp

/-- `security_stopped`, `input_state = SecurityStop` and `access_mode = Locked` are irreversible
    across arbitrary traces of guard commands; `trigger_security_stop` latches both security
    fields; a `Locked` session refuses every attempt to leave `Locked`, and no access mode may
    exceed the global ceiling. -/
theorem security_stop_and_locked_irreversible (s s' t : fence.SessionGuardState)
    (cmd : fence.GuardCommand) (rq gm : types.AccessMode) :
    (fence.apply_guard_command s cmd = ok (core.result.Result.Ok s') →
      (s.security_stopped = true → s'.security_stopped = true) ∧
      (s.input_state = types.InputState.SecurityStop →
        s'.input_state = types.InputState.SecurityStop) ∧
      (s.access_mode = types.AccessMode.Locked → s'.access_mode = types.AccessMode.Locked)) ∧
    (fence.trigger_security_stop s = ok t →
      t.security_stopped = true ∧ t.input_state = types.InputState.SecurityStop) ∧
    (s.access_mode = types.AccessMode.Locked → rq ≠ types.AccessMode.Locked →
      fence.set_access_mode s rq gm =
        ok (core.result.Result.Err types.CoreError.LockedAccessImmutable)) ∧
    (fence.set_access_mode s rq gm = ok (core.result.Result.Ok s') →
      ∃ r g, types.access_rank rq = ok r ∧ types.access_rank gm = ok g ∧ r.val ≤ g.val) := by
  refine ⟨guard_latches_preserved s s' cmd, ?_, ?_, ?_⟩
  · intro h
    simp [fence.trigger_security_stop] at h
    subst h
    simp
  · intro hl hrq
    rcases s with ⟨f, pf, i, a, fr, st, se⟩
    simp only at hl
    subst hl
    cases rq <;> simp_all [fence.set_access_mode, fence.check_locked_immutable, try_branch_err,
      from_residual_err]
  · intro h
    rcases s with ⟨f, pf, i, a, fr, st, se⟩
    cases a <;> cases rq <;> cases gm <;>
      simp [fence.set_access_mode, fence.check_locked_immutable, fence.check_access_ceiling,
        types.access_rank, try_branch_ok, try_branch_err, from_residual_err] at h ⊢

/-! ## 5. `input_state_reconcile_soundness` (`HS-THM-005`) -/

/-- Under the reachable frozen-fence invariant (`frozen -> fence = pre_freeze_fence`), an admitted
    guard command moves an `Unknown` fence out of `Unknown` only as
    `ReconcileFence true 0` (healthy runner, zero unknown in-flight records): in particular the
    `Unknown -> Held -> Open` route through `hold_fence` / `release_fence` is closed. -/
private theorem unknown_fence_exit_only_via_reconcile (s s' : fence.SessionGuardState)
    (cmd : fence.GuardCommand) (hinv : s.frozen = true → s.fence = s.pre_freeze_fence)
    (hu : s.fence = types.Fence.Unknown)
    (h : fence.apply_guard_command s cmd = ok (core.result.Result.Ok s'))
    (hne : s'.fence ≠ types.Fence.Unknown) :
    cmd = fence.GuardCommand.ReconcileFence true 0#u32 := by
  rcases s with ⟨f, pf, i, a, fr, st, se⟩
  simp only at hinv hu
  subst hu
  cases cmd with
  | HoldFence =>
    simp [fence.apply_guard_command, fence.hold_fence, fence.check_fence_known, try_branch_err,
      from_residual_err] at h
  | MarkFenceUnknown =>
    cases fr <;> simp [fence.apply_guard_command, fence.mark_fence_unknown,
      fence.with_fence] at h <;> subst h <;> simp at hne
  | TriggerSecurityStop =>
    simp [fence.apply_guard_command, fence.trigger_security_stop] at h; subst h; simp at hne
  | RequestStop =>
    simp [fence.apply_guard_command, fence.request_stop] at h; subst h; simp at hne
  | ReleaseFence =>
    cases se <;> cases i <;> cases fr <;>
      simp [fence.apply_guard_command, fence.release_fence, fence.check_not_security_stopped,
        fence.is_security_latched, fence.check_not_frozen, try_branch_ok, try_branch_err,
        from_residual_err] at h
  | SetInputState nx =>
    cases se <;> cases i <;> cases nx <;>
      simp [fence.apply_guard_command, fence.set_input_state, fence.check_not_security_stopped,
        fence.is_security_latched, fence.check_not_unknown_to_idle, fence.with_input_state,
        fence.trigger_security_stop, try_branch_ok, try_branch_err, from_residual_err] at h <;>
      subst h <;> simp at hne
  | ReconcileInputState hl n =>
    by_cases hn : n = 0#u32
    · subst hn
      cases se <;> cases i <;> cases st <;> cases hl <;>
        simp [fence.apply_guard_command, fence.reconcile_input_state,
          fence.check_reconcile_allowed, fence.check_not_security_stopped,
          fence.is_security_latched, fence.check_not_stop_requested, fence.check_runner_healthy,
          try_branch_ok, try_branch_err, from_residual_err] at h <;> subst h <;> simp at hne
    · cases se <;> cases i <;> cases st <;> cases hl <;>
        simp [fence.apply_guard_command, fence.reconcile_input_state,
          fence.check_reconcile_allowed, fence.check_not_security_stopped,
          fence.is_security_latched, fence.check_not_stop_requested, fence.check_runner_healthy,
          hn, try_branch_ok, try_branch_err, from_residual_err] at h
  | ReconcileFence hl n =>
    cases hl
    · cases se <;> cases i <;> cases st <;>
        simp [fence.apply_guard_command, fence.reconcile_fence,
          fence.check_reconcile_allowed, fence.check_not_security_stopped,
          fence.is_security_latched, fence.check_not_stop_requested, fence.check_runner_healthy,
          try_branch_ok, try_branch_err, from_residual_err] at h
    · by_cases hn : n = 0#u32
      · subst hn
        rfl
      · cases se <;> cases i <;> cases st <;>
          simp [fence.apply_guard_command, fence.reconcile_fence,
            fence.check_reconcile_allowed, fence.check_not_security_stopped,
            fence.is_security_latched, fence.check_not_stop_requested,
            fence.check_runner_healthy, hn, try_branch_ok, try_branch_err,
            from_residual_err] at h
  | SetAccessMode rq gm =>
    cases a <;> cases rq <;> cases gm <;>
      simp [fence.apply_guard_command, fence.set_access_mode, fence.check_locked_immutable,
        fence.check_access_ceiling, types.access_rank, try_branch_ok, try_branch_err,
        from_residual_err] at h <;> subst h <;> simp at hne
  | Freeze =>
    cases fr <;> simp [fence.apply_guard_command, fence.freeze_session] at h
    subst h
    simp at hne
  | Unfreeze =>
    cases fr
    · simp [fence.apply_guard_command, fence.unfreeze_session] at h
    · have hp := hinv rfl
      subst hp
      simp [fence.apply_guard_command, fence.unfreeze_session] at h
      subst h
      simp at hne

/-- `Unknown -> Idle` (input) and `Unknown -> Open` (fence) recovery happens only under a
    verified healthy-runner signal with zero unknown in-flight records, never while stopped or
    security-stopped; a security stop fails reconciliation closed; under a healthy signal an
    `Unknown` input does recover (no stall trap); `set_input_state` can never perform
    `Unknown -> Idle`; `hold_fence` refuses an `Unknown` fence (also a saved one while frozen)
    with `ReconciliationRequired`, and under the reachable frozen-fence invariant no admitted
    guard command other than `ReconcileFence true 0` moves the fence out of `Unknown`. -/
theorem input_state_reconcile_soundness (s s' : fence.SessionGuardState) (hl : Bool)
    (n : Std.U32) :
    (fence.reconcile_input_state s hl n = ok (core.result.Result.Ok s') →
      s.security_stopped = false ∧ s.stop_requested = false ∧ hl = true ∧ n.val = 0 ∧
      s'.security_stopped = s.security_stopped ∧ s'.fence = s.fence ∧
      (s.input_state = types.InputState.Unknown → s'.input_state = types.InputState.Idle)) ∧
    (fence.reconcile_fence s hl n = ok (core.result.Result.Ok s') →
      s.security_stopped = false ∧ s.stop_requested = false ∧ hl = true ∧ n.val = 0 ∧
      s.frozen = false ∧ s'.security_stopped = s.security_stopped ∧
      s'.input_state = s.input_state ∧
      (s.fence = types.Fence.Unknown → s'.fence = types.Fence.Open)) ∧
    (s.security_stopped = true →
      fence.reconcile_input_state s hl n =
        ok (core.result.Result.Err types.CoreError.SecurityStopped) ∧
      fence.reconcile_fence s hl n =
        ok (core.result.Result.Err types.CoreError.SecurityStopped)) ∧
    (s.input_state = types.InputState.Unknown → s.security_stopped = false →
      s.stop_requested = false →
      fence.reconcile_input_state s true 0#u32 =
        ok (core.result.Result.Ok { s with input_state := types.InputState.Idle })) ∧
    (s.input_state = types.InputState.Unknown →
      ∀ t, fence.set_input_state s types.InputState.Idle ≠ ok (core.result.Result.Ok t)) ∧
    (s.fence = types.Fence.Unknown →
      fence.hold_fence s = ok (core.result.Result.Err types.CoreError.ReconciliationRequired)) ∧
    (s.frozen = true → s.pre_freeze_fence = types.Fence.Unknown →
      fence.hold_fence s = ok (core.result.Result.Err types.CoreError.ReconciliationRequired)) ∧
    (∀ cmd t, (s.frozen = true → s.fence = s.pre_freeze_fence) → s.fence = types.Fence.Unknown →
      fence.apply_guard_command s cmd = ok (core.result.Result.Ok t) →
      t.fence ≠ types.Fence.Unknown → cmd = fence.GuardCommand.ReconcileFence true 0#u32) := by
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_, fun cmd t hinv hu h hne =>
    unknown_fence_exit_only_via_reconcile s t cmd hinv hu h hne⟩ <;>
  rcases s with ⟨f, pf, i, a, fr, st, se⟩
  · intro h
    by_cases hn : n = 0#u32
    · subst hn
      cases se <;> cases i <;> cases st <;> cases hl <;>
        simp [fence.reconcile_input_state, fence.check_reconcile_allowed,
          fence.check_not_security_stopped, fence.is_security_latched,
          fence.check_not_stop_requested, fence.check_runner_healthy, try_branch_ok,
          try_branch_err, from_residual_err] at h ⊢ <;> subst h <;> simp
    · cases se <;> cases i <;> cases st <;> cases hl <;>
        simp [fence.reconcile_input_state, fence.check_reconcile_allowed,
          fence.check_not_security_stopped, fence.is_security_latched,
          fence.check_not_stop_requested, fence.check_runner_healthy, hn, try_branch_ok,
          try_branch_err, from_residual_err] at h
  · intro h
    by_cases hn : n = 0#u32
    · subst hn
      cases se <;> cases i <;> cases st <;> cases hl <;> cases fr <;> cases f <;>
        simp [fence.reconcile_fence, fence.check_reconcile_allowed,
          fence.check_not_security_stopped, fence.is_security_latched,
          fence.check_not_stop_requested, fence.check_runner_healthy, fence.check_not_frozen,
          fence.with_fence, try_branch_ok, try_branch_err, from_residual_err] at h ⊢ <;>
        subst h <;> simp
    · cases se <;> cases i <;> cases st <;> cases hl <;> cases fr <;>
        simp [fence.reconcile_fence, fence.check_reconcile_allowed,
          fence.check_not_security_stopped, fence.is_security_latched,
          fence.check_not_stop_requested, fence.check_runner_healthy, fence.check_not_frozen,
          hn, try_branch_ok, try_branch_err, from_residual_err] at h
  · intro hse
    simp only at hse
    subst hse
    simp [fence.reconcile_input_state, fence.reconcile_fence, fence.check_reconcile_allowed,
      fence.check_not_security_stopped, fence.is_security_latched, try_branch_err,
      from_residual_err]
  · intro hi hse hst
    simp only at hi hse hst
    subst hi hse hst
    simp [fence.reconcile_input_state, fence.check_reconcile_allowed,
      fence.check_not_security_stopped, fence.is_security_latched,
      fence.check_not_stop_requested, fence.check_runner_healthy, try_branch_ok]
  · intro hi t
    simp only at hi
    subst hi
    cases se <;>
      simp [fence.set_input_state, fence.check_not_security_stopped, fence.is_security_latched,
        fence.check_not_unknown_to_idle, try_branch_ok, try_branch_err, from_residual_err]
  · intro hu
    simp only at hu
    subst hu
    simp [fence.hold_fence, fence.check_fence_known, try_branch_err, from_residual_err]
  · intro hfr hp
    simp only at hfr hp
    subst hfr hp
    cases f <;>
      simp [fence.hold_fence, fence.check_fence_known, fence.check_saved_fence_known,
        try_branch_ok, try_branch_err, from_residual_err]

/-! ## 6. `goal_chain_progress_and_termination` (`HS-THM-006`) -/

private theorem check_active_ok {gs : types.GoalState}
    (h : goal.check_goal_active gs = ok (core.result.Result.Ok ())) :
    gs = types.GoalState.Active := by
  cases gs <;> simp [goal.check_goal_active] at h ⊢

private theorem check_predicate_ok {b : Bool}
    (h : goal.check_predicate b = ok (core.result.Result.Ok ())) : b = true := by
  cases b <;> simp [goal.check_predicate] at h ⊢

private theorem check_index_ok {g : goal.GoalChainState}
    (h : goal.check_index_in_range g = ok (core.result.Result.Ok ())) :
    g.current_index.val < g.step_count.val := by
  unfold goal.check_index_in_range at h
  by_cases hl : g.current_index < g.step_count
  · simpa using hl
  · simp [hl] at h

private theorem check_nudges_ok {g : goal.GoalChainState}
    (h : goal.check_nudges_in_range g = ok (core.result.Result.Ok ())) :
    g.nudges_sent.val < g.max_nudges.val := by
  unfold goal.check_nudges_in_range at h
  by_cases hl : g.nudges_sent < g.max_nudges
  · simpa using hl
  · simp [hl] at h

private theorem check_quiescent_ok {p : goal.QuiescenceProbe} {gr : Std.U64}
    (h : goal.check_quiescent p gr = ok (core.result.Result.Ok ())) :
    goal.is_truly_quiescent p gr = ok true := by
  unfold goal.check_quiescent at h
  obtain ⟨b, hb, h⟩ := result_bind_eq_ok h
  cases b
  · simp at h
  · exact hb

private theorem check_positive_u32_ok {x : Std.U32}
    (h : goal.check_positive_u32 x = ok (core.result.Result.Ok ())) : 1 ≤ x.val := by
  unfold goal.check_positive_u32 at h
  by_cases hx : x = 0#u32
  · simp [hx] at h
  · have : x.val ≠ 0 := fun hv => hx (UScalar.eq_of_val_eq (by simpa using hv))
    omega

private theorem check_positive_grace_ok {x : Std.U64}
    (h : goal.check_positive_grace x = ok (core.result.Result.Ok ())) : 1 ≤ x.val := by
  unfold goal.check_positive_grace at h
  by_cases hx : x = 0#u64
  · simp [hx] at h
  · have : x.val ≠ 0 := fun hv => hx (UScalar.eq_of_val_eq (by simpa using hv))
    omega

/-- Postcondition of an admitted `goal_advance`. -/
private theorem goal_advance_ok_spec (g : goal.GoalChainState) (o : goal.GoalStepOutcome) (b : Bool)
    (h : goal.goal_advance g b = ok (core.result.Result.Ok o)) :
      g.state = types.GoalState.Active ∧ b = true ∧
      g.current_index.val < g.step_count.val ∧
      o.state.step_count = g.step_count ∧ o.state.nudges_sent.val = 0 ∧
      ((g.current_index.val + 1 < g.step_count.val ∧ o.state.state = types.GoalState.Active ∧
          o.state.current_index.val = g.current_index.val + 1 ∧
          o.action = types.GoalAction.AdvanceStep) ∨
        (g.current_index.val + 1 = g.step_count.val ∧
          o.state.state = types.GoalState.Satisfied ∧
          o.action = types.GoalAction.CompleteGoal)) := by
  unfold goal.goal_advance at h
  obtain ⟨r0, hr0, h⟩ := result_bind_eq_ok h
  cases r0 with
  | Err e => simp [try_branch_err, from_residual_err] at h
  | Ok u =>
    cases u
    simp only [try_branch_ok, bind_ok] at h
    obtain ⟨r1, hr1, h⟩ := result_bind_eq_ok h
    cases r1 with
    | Err e => simp [try_branch_err, from_residual_err] at h
    | Ok u1 =>
      cases u1
      simp only [try_branch_ok, bind_ok] at h
      obtain ⟨r2, hr2, h⟩ := result_bind_eq_ok h
      cases r2 with
      | Err e => simp [try_branch_err, from_residual_err] at h
      | Ok u2 =>
        cases u2
        simp only [try_branch_ok, bind_ok] at h
        have hact := check_active_ok hr0
        have hpred := check_predicate_ok hr1
        have hidx := check_index_ok hr2
        obtain ⟨nx, hnx, h⟩ := result_bind_eq_ok h
        have hnxv := uadd_ok_val hnx
        rw [u32_one_val] at hnxv
        by_cases hlt : nx < g.step_count
        · simp only [hlt, ↓reduceIte, Result.ok.injEq, core.result.Result.Ok.injEq] at h
          subst h
          simp only [UScalar.lt_equiv] at hlt
          refine ⟨hact, hpred, hidx, rfl, by simp, Or.inl ⟨by omega, rfl, hnxv, rfl⟩⟩
        · simp only [hlt, ↓reduceIte, Result.ok.injEq, core.result.Result.Ok.injEq] at h
          subst h
          simp only [UScalar.lt_equiv, not_lt] at hlt
          refine ⟨hact, hpred, hidx, rfl, by simp, Or.inr ⟨by omega, rfl, rfl⟩⟩

/-- Postcondition of an admitted `goal_nudge`. -/
private theorem goal_nudge_ok_spec (g : goal.GoalChainState) (o : goal.GoalStepOutcome)
    (p : goal.QuiescenceProbe) (h : goal.goal_nudge g p = ok (core.result.Result.Ok o)) :
      g.state = types.GoalState.Active ∧ goal.is_truly_quiescent p g.grace_ms = ok true ∧
      o.state.max_nudges = g.max_nudges ∧ o.state.current_index = g.current_index ∧
      o.state.nudges_sent.val = g.nudges_sent.val + 1 ∧
      o.state.nudges_sent.val ≤ o.state.max_nudges.val ∧
      ((o.state.nudges_sent.val < g.max_nudges.val ∧ o.state.state = types.GoalState.Active ∧
          o.action = types.GoalAction.SendNudge) ∨
        (o.state.nudges_sent.val = g.max_nudges.val ∧
          o.state.state = types.GoalState.Exhausted ∧
          o.action = types.GoalAction.EmitStalled)) := by
  unfold goal.goal_nudge at h
  obtain ⟨r0, hr0, h⟩ := result_bind_eq_ok h
  cases r0 with
  | Err e => simp [try_branch_err, from_residual_err] at h
  | Ok u =>
    cases u
    simp only [try_branch_ok, bind_ok] at h
    obtain ⟨r1, hr1, h⟩ := result_bind_eq_ok h
    cases r1 with
    | Err e => simp [try_branch_err, from_residual_err] at h
    | Ok u1 =>
      cases u1
      simp only [try_branch_ok, bind_ok] at h
      obtain ⟨r2, hr2, h⟩ := result_bind_eq_ok h
      cases r2 with
      | Err e => simp [try_branch_err, from_residual_err] at h
      | Ok u2 =>
        cases u2
        simp only [try_branch_ok, bind_ok] at h
        have hact := check_active_ok hr0
        have hq := check_quiescent_ok hr1
        have hns := check_nudges_ok hr2
        obtain ⟨nx, hnx, h⟩ := result_bind_eq_ok h
        have hnxv := uadd_ok_val hnx
        rw [u32_one_val] at hnxv
        by_cases hlt : nx < g.max_nudges
        · simp only [hlt, ↓reduceIte, Result.ok.injEq, core.result.Result.Ok.injEq] at h
          subst h
          simp only [UScalar.lt_equiv] at hlt
          refine ⟨hact, hq, rfl, rfl, hnxv, ?_, Or.inl ⟨hlt, rfl, rfl⟩⟩
          simp only
          omega
        · simp only [hlt, ↓reduceIte, Result.ok.injEq, core.result.Result.Ok.injEq] at h
          subst h
          simp only [UScalar.lt_equiv, not_lt] at hlt
          refine ⟨hact, hq, rfl, rfl, hnxv, ?_, Or.inr ⟨by simp only; omega, rfl, rfl⟩⟩
          simp only
          omega

/-- Progress: an `Active` chain with an in-range index and a satisfied predicate always advances
    (no stuck state). -/
private theorem goal_advance_exists (g : goal.GoalChainState)
    (ha : g.state = types.GoalState.Active) (hi : g.current_index.val < g.step_count.val) :
    ∃ o, goal.goal_advance g true = ok (core.result.Result.Ok o) := by
  rcases g with ⟨gs, ci, sc, ns, mn, gm⟩
  simp only at ha hi
  subst ha
  have hb : ci.val + (1#u32).val < 2 ^ UScalarTy.U32.numBits := by
    have hs := sc.hBounds
    simp [UScalarTy.numBits] at hs ⊢
    omega
  obtain ⟨nx, hnx, _⟩ := uadd_exists ci 1#u32 hb
  have hlt : ci < sc := by simpa using hi
  unfold goal.goal_advance
  simp only [goal.check_goal_active, goal.check_predicate, goal.check_index_in_range, hlt,
    ↓reduceIte, try_branch_ok, bind_ok, hnx]
  by_cases hc : nx < sc <;> simp only [hc, ↓reduceIte] <;> exact ⟨_, rfl⟩

/-- Progress: an `Active`, truly quiescent chain below its nudge budget always nudges. -/
private theorem goal_nudge_exists (g : goal.GoalChainState) (p : goal.QuiescenceProbe)
    (ha : g.state = types.GoalState.Active) (hq : goal.is_truly_quiescent p g.grace_ms = ok true)
    (hn : g.nudges_sent.val < g.max_nudges.val) :
    ∃ o, goal.goal_nudge g p = ok (core.result.Result.Ok o) := by
  rcases g with ⟨gs, ci, sc, ns, mn, gm⟩
  simp only at ha hq hn
  subst ha
  have hb : ns.val + (1#u32).val < 2 ^ UScalarTy.U32.numBits := by
    have hm := mn.hBounds
    simp [UScalarTy.numBits] at hm ⊢
    omega
  obtain ⟨nx, hnx, _⟩ := uadd_exists ns 1#u32 hb
  have hlt : ns < mn := by simpa using hn
  unfold goal.goal_nudge
  simp only [goal.check_goal_active, goal.check_quiescent, hq, bind_ok, ↓reduceIte,
    goal.check_nudges_in_range, hlt, try_branch_ok, hnx]
  by_cases hc : nx < mn <;> simp only [hc, ↓reduceIte] <;> exact ⟨_, rfl⟩

/-- `goal_set` validates `step_count`, `max_nudges`, `grace_ms >= 1`; `goal_advance` requires an
    `Active` chain and a satisfied predicate, then moves to the next step (resetting nudges) or
    completes the chain as `Satisfied` on the final step; `goal_nudge` requires an `Active` chain
    and True Quiescence, increments `nudges_sent` by exactly one, never exceeds `max_nudges`, and
    the `max_nudges`-th nudge exhausts the chain with `EmitStalled` (bounded termination).
    Progress is unconditional, not only a property of admitted steps: an `Active` chain with an
    in-range index and a satisfied predicate always advances (strictly increasing
    `current_index` or completing as `Satisfied`), and an `Active`, truly quiescent chain below
    `max_nudges` always nudges (`nudges_sent` grows by exactly one or the chain terminates as
    `Exhausted`), so every chain reaches `Satisfied` or `Exhausted` after at most
    `step_count` advances or `max_nudges` nudges per step. -/
theorem goal_chain_progress_and_termination (g g0 : goal.GoalChainState)
    (o : goal.GoalStepOutcome) (p : goal.QuiescenceProbe) (b : Bool) (n m : Std.U32)
    (gr : Std.U64) :
    (goal.goal_set n m gr = ok (core.result.Result.Ok g0) →
      1 ≤ n.val ∧ 1 ≤ m.val ∧ 1 ≤ gr.val ∧ g0.state = types.GoalState.Active ∧
      g0.current_index.val = 0 ∧ g0.nudges_sent.val = 0 ∧ g0.step_count = n ∧
      g0.max_nudges = m ∧ g0.grace_ms = gr) ∧
    (g.state ≠ types.GoalState.Active →
      goal.goal_advance g b = ok (core.result.Result.Err types.CoreError.GoalNotActive) ∧
      goal.goal_nudge g p = ok (core.result.Result.Err types.CoreError.GoalNotActive)) ∧
    (g.state = types.GoalState.Active →
      goal.goal_advance g false =
        ok (core.result.Result.Err types.CoreError.GoalPredicateUnmet)) ∧
    (goal.goal_advance g b = ok (core.result.Result.Ok o) →
      g.state = types.GoalState.Active ∧ b = true ∧
      g.current_index.val < g.step_count.val ∧
      o.state.step_count = g.step_count ∧ o.state.nudges_sent.val = 0 ∧
      ((g.current_index.val + 1 < g.step_count.val ∧ o.state.state = types.GoalState.Active ∧
          o.state.current_index.val = g.current_index.val + 1 ∧
          o.action = types.GoalAction.AdvanceStep) ∨
        (g.current_index.val + 1 = g.step_count.val ∧
          o.state.state = types.GoalState.Satisfied ∧
          o.action = types.GoalAction.CompleteGoal))) ∧
    (goal.goal_nudge g p = ok (core.result.Result.Ok o) →
      g.state = types.GoalState.Active ∧ goal.is_truly_quiescent p g.grace_ms = ok true ∧
      o.state.max_nudges = g.max_nudges ∧ o.state.current_index = g.current_index ∧
      o.state.nudges_sent.val = g.nudges_sent.val + 1 ∧
      o.state.nudges_sent.val ≤ o.state.max_nudges.val ∧
      ((o.state.nudges_sent.val < g.max_nudges.val ∧ o.state.state = types.GoalState.Active ∧
          o.action = types.GoalAction.SendNudge) ∨
        (o.state.nudges_sent.val = g.max_nudges.val ∧
          o.state.state = types.GoalState.Exhausted ∧
          o.action = types.GoalAction.EmitStalled))) ∧
    (g.state = types.GoalState.Active → g.current_index.val < g.step_count.val →
      ∃ o, goal.goal_advance g true = ok (core.result.Result.Ok o) ∧
        o.state.step_count = g.step_count ∧ o.state.nudges_sent.val = 0 ∧
        ((g.current_index.val + 1 < g.step_count.val ∧ o.state.state = types.GoalState.Active ∧
            o.state.current_index.val = g.current_index.val + 1 ∧
            o.action = types.GoalAction.AdvanceStep) ∨
          (g.current_index.val + 1 = g.step_count.val ∧
            o.state.state = types.GoalState.Satisfied ∧
            o.action = types.GoalAction.CompleteGoal))) ∧
    (g.state = types.GoalState.Active → goal.is_truly_quiescent p g.grace_ms = ok true →
      g.nudges_sent.val < g.max_nudges.val →
      ∃ o, goal.goal_nudge g p = ok (core.result.Result.Ok o) ∧
        o.state.current_index = g.current_index ∧
        o.state.nudges_sent.val = g.nudges_sent.val + 1 ∧
        o.state.nudges_sent.val ≤ o.state.max_nudges.val ∧
        ((o.state.nudges_sent.val < g.max_nudges.val ∧ o.state.state = types.GoalState.Active ∧
            o.action = types.GoalAction.SendNudge) ∨
          (o.state.nudges_sent.val = g.max_nudges.val ∧
            o.state.state = types.GoalState.Exhausted ∧
            o.action = types.GoalAction.EmitStalled))) := by
  refine ⟨?_, ?_, ?_, goal_advance_ok_spec g o b, goal_nudge_ok_spec g o p, ?_, ?_⟩
  · intro h
    unfold goal.goal_set at h
    obtain ⟨r0, hr0, h⟩ := result_bind_eq_ok h
    cases r0 with
    | Err e => simp [try_branch_err, from_residual_err] at h
    | Ok u =>
      cases u
      simp only [try_branch_ok, bind_ok] at h
      obtain ⟨r1, hr1, h⟩ := result_bind_eq_ok h
      cases r1 with
      | Err e => simp [try_branch_err, from_residual_err] at h
      | Ok u1 =>
        cases u1
        simp only [try_branch_ok, bind_ok] at h
        obtain ⟨r2, hr2, h⟩ := result_bind_eq_ok h
        cases r2 with
        | Err e => simp [try_branch_err, from_residual_err] at h
        | Ok u2 =>
          cases u2
          simp only [try_branch_ok, bind_ok, Result.ok.injEq, core.result.Result.Ok.injEq] at h
          subst h
          exact ⟨check_positive_u32_ok hr0, check_positive_u32_ok hr1,
            check_positive_grace_ok hr2, rfl, by simp, by simp, rfl, rfl, rfl⟩
  · intro hna
    rcases g with ⟨gs, ci, sc, ns, mn, gm⟩
    simp only at hna
    cases gs <;> simp_all [goal.goal_advance, goal.goal_nudge, goal.check_goal_active,
      try_branch_err, from_residual_err]
  · intro ha
    rcases g with ⟨gs, ci, sc, ns, mn, gm⟩
    simp only at ha
    subst ha
    simp [goal.goal_advance, goal.check_goal_active, goal.check_predicate, try_branch_ok,
      try_branch_err, from_residual_err]
  · intro ha hi
    obtain ⟨o', ho⟩ := goal_advance_exists g ha hi
    obtain ⟨_, _, _, h1, h2, h3⟩ := goal_advance_ok_spec g o' true ho
    exact ⟨o', ho, h1, h2, h3⟩
  · intro ha hq hn
    obtain ⟨o', ho⟩ := goal_nudge_exists g p ha hq hn
    obtain ⟨_, _, _, h1, h2, h3, h4⟩ := goal_nudge_ok_spec g o' p ho
    exact ⟨o', ho, h1, h2, h3, h4⟩

/-! ## 7. `quiescence_guard_soundness` (`HS-THM-007`) -/

/-- `is_truly_quiescent` holds iff the input is `Idle`, no background work runs, the session is
    not frozen, and the idle duration reached `grace_ms`; an `Active` goal refuses to nudge a
    non-quiescent session with `NotQuiescent`. -/
theorem quiescence_guard_soundness (p : goal.QuiescenceProbe) (gr : Std.U64)
    (g : goal.GoalChainState) :
    (goal.is_truly_quiescent p gr = ok true ↔
      p.input_state = types.InputState.Idle ∧ p.background_work.val = 0 ∧ p.frozen = false ∧
      gr.val ≤ p.elapsed_idle_ms.val) ∧
    (goal.is_truly_quiescent p gr = ok false ∨ goal.is_truly_quiescent p gr = ok true) ∧
    (g.state = types.GoalState.Active → goal.is_truly_quiescent p g.grace_ms = ok false →
      goal.goal_nudge g p = ok (core.result.Result.Err types.CoreError.NotQuiescent)) := by
  refine ⟨?_, ?_, ?_⟩
  · rcases p with ⟨i, bw, fr, el⟩
    by_cases hb : bw = 0#u32
    · subst hb
      cases i <;> cases fr <;> simp [goal.is_truly_quiescent]
    · have hbv : bw.val ≠ 0 := fun hv => hb (UScalar.eq_of_val_eq (by simpa using hv))
      cases i <;> cases fr <;> simp [goal.is_truly_quiescent, hb, hbv]
  · rcases p with ⟨i, bw, fr, el⟩
    by_cases hb : bw = 0#u32 <;> cases i <;> cases fr <;>
      simp [goal.is_truly_quiescent, hb]
    omega
  · intro ha hq
    rcases g with ⟨gs, ci, sc, ns, mn, gm⟩
    simp only at ha hq
    subst ha
    simp [goal.goal_nudge, goal.check_goal_active, goal.check_quiescent, hq, try_branch_ok,
      try_branch_err, from_residual_err]

/-! ## 8. `wakehook_dedup_and_once_safety` (`HS-THM-008`) -/

/-- A wake hook never fires while frozen, while wake hooks are disabled, on a non-matching event,
    or on an already delivered trigger key, and fires otherwise; `Failed` settlement leaves the
    hook untouched and never retires it; `Delivered` settlement records the trigger key (so the
    same key is deduplicated afterwards), increments `fired_count`, and retires exactly the
    `once` hooks; repeatable hooks are never retired. -/
theorem wakehook_dedup_and_once_safety (hk : hooks.WakeHookState) (bit : Std.U32)
    (key : Std.U64) (fr en : Bool) (oc : types.DeliveryOutcome) :
    (fr = true → hooks.evaluate_wake_hook hk bit key fr en = ok types.WakeDecision.Skip) ∧
    (en = false → hooks.evaluate_wake_hook hk bit key fr en = ok types.WakeDecision.Skip) ∧
    (hk.has_fired = true → hk.last_trigger_key = key →
      hooks.evaluate_wake_hook hk bit key fr en = ok types.WakeDecision.Skip) ∧
    (hooks.evaluate_wake_hook hk bit key fr en = ok types.WakeDecision.Fire ↔
      fr = false ∧ en = true ∧ (hk.event_mask &&& bit) ≠ 0#u32 ∧
      ¬ (hk.has_fired = true ∧ hk.last_trigger_key = key)) ∧
    hooks.settle_wake_hook hk key types.DeliveryOutcome.Failed =
      ok { state := hk, remove := false } ∧
    (∃ o, hooks.settle_wake_hook hk key types.DeliveryOutcome.Delivered = ok o ∧
      o.remove = hk.once ∧ o.state.has_fired = true ∧ o.state.last_trigger_key = key ∧
      o.state.once = hk.once ∧ o.state.event_mask = hk.event_mask ∧
      (hk.fired_count ≠ types.MAX_U32 → o.state.fired_count.val = hk.fired_count.val + 1) ∧
      hooks.evaluate_wake_hook o.state bit key fr en = ok types.WakeDecision.Skip) ∧
    (hk.once = false → ∀ o, hooks.settle_wake_hook hk key oc = ok o → o.remove = false) := by
  have hdup : ∀ h' : hooks.WakeHookState, h'.has_fired = true → h'.last_trigger_key = key →
      hooks.evaluate_wake_hook h' bit key fr en = ok types.WakeDecision.Skip := by
    intro h' hf hkey
    unfold hooks.evaluate_wake_hook
    cases fr <;> cases en <;> simp [hooks.is_duplicate_trigger, hf, hkey, lift]
  refine ⟨?_, ?_, hdup hk, ?_, ?_, ?_, ?_⟩
  · intro hfr
    simp [hooks.evaluate_wake_hook, hfr]
  · intro hen
    cases fr <;> simp [hooks.evaluate_wake_hook, hen]
  · unfold hooks.evaluate_wake_hook
    by_cases hm : (hk.event_mask &&& bit) = 0#u32
    · cases fr <;> cases en <;> simp [hm, lift]
    · cases hf : hk.has_fired <;> cases fr <;> cases en <;>
        simp [hm, hf, lift, hooks.is_duplicate_trigger]
  · simp [hooks.settle_wake_hook]
  · obtain ⟨z, hz, hzmax, hzinc⟩ := sat_inc_spec hk.fired_count
    refine ⟨_, by simp [hooks.settle_wake_hook, hz]; rfl, rfl, rfl, rfl, rfl, rfl, hzinc, ?_⟩
    exact hdup _ rfl rfl
  · intro honce o h
    obtain ⟨z, hz, _, _⟩ := sat_inc_spec hk.fired_count
    cases oc <;> simp [hooks.settle_wake_hook, hz, honce] at h <;> subst h <;> simp

/-! ## 9. `reminder_due_and_retention_soundness` (`HS-THM-009`) -/

private theorem compute_next_fire_spec {now secs v : Std.U64}
    (h : reminders.compute_next_fire_ms now secs = ok (core.result.Result.Ok v)) :
    v.val = now.val + secs.val * 1000 := by
  unfold reminders.compute_next_fire_ms at h
  obtain ⟨r0, _, h⟩ := result_bind_eq_ok h
  cases r0 with
  | Err e => simp [try_branch_err, from_residual_err] at h
  | Ok u =>
    simp only [try_branch_ok, bind_ok] at h
    obtain ⟨d, hd, h⟩ := result_bind_eq_ok h
    obtain ⟨r1, _, h⟩ := result_bind_eq_ok h
    cases r1 with
    | Err e => simp [try_branch_err, from_residual_err] at h
    | Ok u1 =>
      simp only [try_branch_ok, bind_ok] at h
      obtain ⟨w, hw, h⟩ := result_bind_eq_ok h
      simp only [Result.ok.injEq, core.result.Result.Ok.injEq] at h
      subst h
      have hdv := umul_ok_val hd
      have hwv := uadd_ok_val hw
      rw [ms_per_sec_val] at hdv
      rw [hwv, hdv]

private theorem compute_next_fire_overflow {now secs : Std.U64}
    (hov : types.MAX_U64.val < now.val + secs.val * 1000) :
    reminders.compute_next_fire_ms now secs =
      ok (core.result.Result.Err types.CoreError.TimestampOverflow) := by
  unfold reminders.compute_next_fire_ms
  rw [max_u64_val] at hov
  by_cases hs : secs > types.MAX_REMINDER_SECS
  · simp [reminders.check_secs_convertible, hs, try_branch_err, from_residual_err]
  · have hsv : secs.val ≤ 18446744073709551 := by
      simp only [gt_iff_lt, UScalar.lt_equiv, not_lt] at hs
      rw [max_reminder_secs_val] at hs
      exact hs
    have hmb : secs.val * types.MS_PER_SEC.val ≤ UScalar.max UScalarTy.U64 := by
      rw [ms_per_sec_val, UScalar.max]
      simp [UScalarTy.numBits]
      omega
    obtain ⟨d, hd, hdv⟩ := umul_exists secs types.MS_PER_SEC hmb
    rw [ms_per_sec_val] at hdv
    have hsb : d.val ≤ types.MAX_U64.val := by
      rw [max_u64_val, hdv]; omega
    obtain ⟨i, hi, hiv⟩ := usub_exists types.MAX_U64 d hsb
    rw [max_u64_val] at hiv
    have hgt : i.val < now.val := by
      rw [hiv, hdv]
      omega
    simp [reminders.check_secs_convertible, hs, hd, reminders.check_add_room, hi, hgt,
      try_branch_ok, try_branch_err, from_residual_err]

/-- Reminders never fire while disabled, frozen, or with reminders disabled; timed reminders fire
    iff they are due (`next_fire_ms <= now_ms`); event reminders fire iff the event matches;
    `Failed` settlement always retains the reminder unchanged; `Delivered` retires `once`
    reminders, re-arms periodic reminders at exactly `now_ms + every_secs * 1000` (failing closed
    with `TimestampOverflow` instead of wrapping), and retains repeatable event reminders. -/
theorem reminder_due_and_retention_soundness (r : reminders.ReminderState) (now : Std.U64)
    (bit : Std.U32) (fr en : Bool) (o : reminders.ReminderSettleOutcome) :
    ((r.enabled = false ∨ fr = true ∨ en = false) →
      reminders.evaluate_reminder_time r now fr en = ok types.ReminderDecision.Skip ∧
      reminders.evaluate_reminder_event r bit fr en = ok types.ReminderDecision.Skip) ∧
    (reminders.evaluate_reminder_time r now fr en = ok types.ReminderDecision.Fire ↔
      r.enabled = true ∧ fr = false ∧ en = true ∧
      (0 < r.every_secs.val ∨ 0 < r.after_secs.val) ∧ r.next_fire_ms.val ≤ now.val) ∧
    (reminders.evaluate_reminder_event r bit fr en = ok types.ReminderDecision.Fire ↔
      r.enabled = true ∧ fr = false ∧ en = true ∧ (r.trigger_event_bit &&& bit) ≠ 0#u32) ∧
    reminders.settle_reminder r now types.DeliveryOutcome.Failed =
      ok (core.result.Result.Ok { state := r, remove := false }) ∧
    (reminders.settle_reminder r now types.DeliveryOutcome.Delivered =
        ok (core.result.Result.Ok o) → r.once = true → o.remove = true) ∧
    (reminders.settle_reminder r now types.DeliveryOutcome.Delivered =
        ok (core.result.Result.Ok o) → r.once = false → 0 < r.every_secs.val →
      o.remove = false ∧ o.state.next_fire_ms.val = now.val + r.every_secs.val * 1000) ∧
    (r.once = false → 0 < r.every_secs.val →
      types.MAX_U64.val < now.val + r.every_secs.val * 1000 →
      reminders.settle_reminder r now types.DeliveryOutcome.Delivered =
        ok (core.result.Result.Err types.CoreError.TimestampOverflow)) ∧
    (r.once = false → r.every_secs.val = 0 → r.trigger_event_bit ≠ 0#u32 →
      ∃ o', reminders.settle_reminder r now types.DeliveryOutcome.Delivered =
          ok (core.result.Result.Ok o') ∧
        o'.remove = false ∧ o'.state.enabled = r.enabled ∧ o'.state.once = r.once ∧
        o'.state.trigger_event_bit = r.trigger_event_bit ∧
        o'.state.every_secs = r.every_secs) := by
  have hev0 : ∀ x : Std.U64, (x > 0#u64) ↔ 0 < x.val := by
    intro x; simp
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
  · intro hg
    rcases hg with he | hf | hen
    · simp [reminders.evaluate_reminder_time, reminders.evaluate_reminder_event,
        reminders.reminder_gates_open, he]
    · cases hre : r.enabled <;>
        simp [reminders.evaluate_reminder_time, reminders.evaluate_reminder_event,
          reminders.reminder_gates_open, hre, hf]
    · cases hre : r.enabled <;> cases fr <;>
        simp [reminders.evaluate_reminder_time, reminders.evaluate_reminder_event,
          reminders.reminder_gates_open, hre, hen]
  · cases hre : r.enabled <;> cases fr <;> cases en <;>
      simp [reminders.evaluate_reminder_time, reminders.reminder_gates_open,
        reminders.is_timed_reminder, hre] <;>
      split_ifs <;> simp_all
  · cases hre : r.enabled <;> cases fr <;> cases en <;>
      simp [reminders.evaluate_reminder_event, reminders.reminder_gates_open, hre, lift]
  · simp [reminders.settle_reminder]
  · intro h ho
    obtain ⟨z, hz, _, _⟩ := sat_inc_spec r.fired_count
    simp [reminders.settle_reminder, reminders.settle_delivered, ho, reminders.with_fired,
      hz] at h
    subst h
    rfl
  · intro h ho hpos
    have hgt : r.every_secs > 0#u64 := (hev0 _).mpr hpos
    simp only [reminders.settle_reminder, reminders.settle_delivered, ho, hgt, Bool.false_eq_true,
      ↓reduceIte] at h
    obtain ⟨r0, hr0, h⟩ := result_bind_eq_ok h
    cases r0 with
    | Err e => simp [try_branch_err, from_residual_err] at h
    | Ok v =>
      simp only [try_branch_ok, bind_ok] at h
      obtain ⟨z, hz, _, _⟩ := sat_inc_spec r.fired_count
      simp [reminders.with_fired, hz] at h
      subst h
      exact ⟨rfl, compute_next_fire_spec hr0⟩
  · intro ho hpos hov
    have hgt : r.every_secs > 0#u64 := (hev0 _).mpr hpos
    simp [reminders.settle_reminder, reminders.settle_delivered, ho, hgt,
      compute_next_fire_overflow hov, try_branch_err, from_residual_err]
  · intro ho hz0 hbit
    have hng : ¬ (r.every_secs > 0#u64) := by
      rw [hev0]; omega
    obtain ⟨z, hz, _, _⟩ := sat_inc_spec r.fired_count
    refine ⟨{ state := { r with fired_count := z }, remove := false }, ?_, rfl, rfl, rfl, rfl, rfl⟩
    simp [reminders.settle_reminder, reminders.settle_delivered, ho, hng, reminders.with_fired,
      hz, reminders.is_event_reminder, hbit]

end SanctuaryCore.Proofs
