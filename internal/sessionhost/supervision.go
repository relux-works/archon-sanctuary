package sessionhost

import (
	"context"
	"crypto/subtle"
	"errors"
	"fmt"
	"time"

	"github.com/relux-works/curator-session-host/internal/goal"
	"github.com/relux-works/curator-session-host/internal/unstuck"
)

func (h *Host) RunnerPID() int {
	h.mu.Lock()
	defer h.mu.Unlock()
	return h.runnerPID
}

func (h *Host) SetRunnerPID(pid int) {
	h.mu.Lock()
	defer h.mu.Unlock()
	h.runnerPID = pid
}

func (h *Host) SelfToken() string {
	h.mu.Lock()
	defer h.mu.Unlock()
	return h.selfToken
}

func (h *Host) VerifySelfToken(tok string) bool {
	h.mu.Lock()
	expected := h.selfToken
	h.mu.Unlock()
	if tok == "" || expected == "" {
		return false
	}
	return subtle.ConstantTimeCompare([]byte(tok), []byte(expected)) == 1
}

func (h *Host) canMutateGoalsLocked(isSelf bool) bool {
	if h.state.Features != nil && !h.state.Features.GoalChain {
		return false
	}
	if isSelf {
		if h.state.Features != nil {
			return h.state.Features.AgentSelfGoals
		}
		return true
	}
	if h.state.AccessMode == AccessLocked {
		return false
	}
	if h.state.Features != nil {
		return h.state.Features.ExternalGoals
	}
	return true
}

func (h *Host) AddBackgroundTask(delta int) int {
	if h.goalCtrl == nil {
		return 0
	}
	return h.goalCtrl.AddBackgroundTask(delta)
}

func (h *Host) SetGoal(spec goal.Spec) (goal.Status, error) {
	return h.SetGoalWithAuth(spec, spec.SelfGoal)
}

func (h *Host) SetGoalWithAuth(spec goal.Spec, isSelf bool) (goal.Status, error) {
	h.mu.Lock()
	if h.ctx.Err() != nil || h.err != nil {
		h.mu.Unlock()
		return goal.Status{}, errors.New("host_unavailable")
	}
	if h.state.StopRequested || h.state.SecurityStopped {
		h.mu.Unlock()
		return goal.Status{}, errors.New("session_stopped")
	}
	if !h.canMutateGoalsLocked(isSelf) {
		h.mu.Unlock()
		return goal.Status{}, ErrAccessLocked
	}
	spec.SelfGoal = isSelf || spec.SelfGoal
	st, err := h.goalCtrl.Set(spec)
	if err != nil {
		h.mu.Unlock()
		return goal.Status{}, err
	}
	next := cloneState(h.state)
	stCopy := st
	next.Goal = &stCopy
	if err := h.persistLocked(next); err != nil {
		h.mu.Unlock()
		return goal.Status{}, err
	}
	h.mu.Unlock()
	h.wake()
	return st, nil
}

func (h *Host) ClearGoal() (goal.Status, error) {
	return h.ClearGoalWithAuth(false)
}

func (h *Host) ClearGoalWithAuth(isSelf bool) (goal.Status, error) {
	h.mu.Lock()
	if h.ctx.Err() != nil || h.err != nil {
		h.mu.Unlock()
		return goal.Status{}, errors.New("host_unavailable")
	}
	if !h.canMutateGoalsLocked(isSelf) {
		h.mu.Unlock()
		return goal.Status{}, ErrAccessLocked
	}
	st := h.goalCtrl.Clear()
	next := cloneState(h.state)
	next.Goal = nil
	if err := h.persistLocked(next); err != nil {
		h.mu.Unlock()
		return goal.Status{}, err
	}
	h.mu.Unlock()
	return st, nil
}

func (h *Host) AdvanceGoal(ctx context.Context) (goal.Status, error) {
	return h.AdvanceGoalWithAuth(ctx, true)
}

func (h *Host) AdvanceGoalWithAuth(ctx context.Context, isSelf bool) (goal.Status, error) {
	h.mu.Lock()
	if h.ctx.Err() != nil || h.err != nil {
		h.mu.Unlock()
		return goal.Status{}, errors.New("host_unavailable")
	}
	if !h.canMutateGoalsLocked(isSelf) {
		h.mu.Unlock()
		return goal.Status{}, ErrAccessLocked
	}
	workDir := h.cfg.Workspace
	h.mu.Unlock()

	prompt, shouldNudge, st, err := h.goalCtrl.Advance(ctx, workDir)
	if err != nil {
		return st, err
	}
	h.mu.Lock()
	if h.ctx.Err() == nil && h.err == nil {
		next := cloneState(h.state)
		stCopy := st
		next.Goal = &stCopy
		_ = h.persistLocked(next)
	}
	h.mu.Unlock()

	if shouldNudge && prompt != "" {
		nudgeID := fmt.Sprintf("%s-step-%d", st.Spec.ID, st.CurrentIndex+1)
		_, _ = h.enqueueNotice(Notice{ID: nudgeID, Prompt: prompt}, true)
	}
	return st, nil
}

func (h *Host) GoalStatus() goal.Status {
	if h.goalCtrl == nil {
		return goal.Status{State: goal.StatusInactive}
	}
	return h.goalCtrl.Snapshot()
}

// StepGoal evaluates the Quiescence-Aware Goal Controller once.
func (h *Host) StepGoal(ctx context.Context) (bool, goal.Status, error) {
	if h.goalCtrl == nil {
		return false, goal.Status{State: goal.StatusInactive}, nil
	}
	if cur := h.goalCtrl.Snapshot(); cur.State != goal.StatusActive {
		return false, cur, nil
	}
	h.mu.Lock()
	if h.ctx.Err() != nil || h.err != nil {
		h.mu.Unlock()
		return false, goal.Status{}, errors.New("host_unavailable")
	}
	if h.state.Features != nil && !h.state.Features.GoalChain {
		h.mu.Unlock()
		return false, h.goalCtrl.Snapshot(), nil
	}
	idle := h.state.InputState == InputIdle && h.state.Fence == "open" && !h.state.StopRequested && !h.state.SecurityStopped
	for _, r := range h.state.Records {
		if r.State == "queued" || r.State == "unknown" {
			idle = false
			break
		}
	}
	pid := h.runnerPID
	workDir := h.cfg.Workspace
	h.mu.Unlock()

	prompt, shouldNudge, st := h.goalCtrl.Step(ctx, goal.Observation{
		InputIdle: idle,
		RunnerPID: pid,
		WorkDir:   workDir,
		Now:       time.Now(),
	})

	h.mu.Lock()
	if h.ctx.Err() == nil && h.err == nil {
		next := cloneState(h.state)
		stCopy := st
		next.Goal = &stCopy
		next.BackgroundWork = st.ActiveBackgroundWork
		_ = h.persistLocked(next)
	}
	h.mu.Unlock()

	if shouldNudge && prompt != "" {
		nudgeID := fmt.Sprintf("%s-s%d-nudge-%d", st.Spec.ID, st.CurrentIndex+1, st.NudgesSent)
		if _, err := h.enqueueNotice(Notice{ID: nudgeID, Prompt: prompt}, true); err != nil {
			return false, st, err
		}
		return true, st, nil
	}
	return false, st, nil
}

// EvaluateUnstuck checks output text against the hot-reloadable unstuck rules
// and records/dispatches the matching action if triggered.
func (h *Host) EvaluateUnstuck(text string) (unstuck.MatchResult, bool) {
	if h.unstuckEngine == nil || text == "" {
		return unstuck.MatchResult{}, false
	}
	h.mu.Lock()
	if h.state.Features != nil && !h.state.Features.AutoUnstuck {
		h.mu.Unlock()
		return unstuck.MatchResult{}, false
	}
	harness := h.state.Adapter
	mode := h.state.Mode
	tmuxSess := h.state.TmuxSession
	h.mu.Unlock()

	res, ok := h.unstuckEngine.Evaluate(harness, text, time.Now())
	if !ok {
		return unstuck.MatchResult{}, false
	}
	ev := UnstuckEvent{
		RuleID:    res.RuleID,
		Action:    res.Action,
		Payload:   res.Payload,
		Attempt:   res.Attempt,
		Timestamp: time.Now().UTC().Format(time.RFC3339),
	}
	h.mu.Lock()
	if h.ctx.Err() == nil && h.err == nil {
		next := cloneState(h.state)
		h.recordUnstuckLocked(&next, ev)
		_ = h.persistLocked(next)
	}
	h.mu.Unlock()

	if mode == ModeInteractive && tmuxSess != "" {
		ctx, cancel := context.WithTimeout(context.Background(), h.cfg.IOTimeout)
		_ = h.tmuxDriver().SendKeys(ctx, tmuxSess, res.Payload)
		cancel()
	} else if res.Action == unstuck.ActionContinue || res.Action == unstuck.ActionText || res.Action == unstuck.ActionKeys {
		noticeID := fmt.Sprintf("unstuck-%s-%d-%d", res.RuleID, res.Attempt, time.Now().UnixNano())
		_, _ = h.enqueueNotice(Notice{ID: noticeID, Prompt: res.Payload}, true)
	}
	return res, true
}
