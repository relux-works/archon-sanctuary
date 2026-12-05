package sessionhost

import (
	"bytes"
	"context"
	"crypto/subtle"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/relux-works/haligward-sanctuary/internal/goal"
	"github.com/relux-works/haligward-sanctuary/internal/runner"
	"github.com/relux-works/haligward-sanctuary/internal/unstuck"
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
	if h.ctx.Err() == nil && h.err == nil && h.state.RunnerPID != pid {
		next := cloneState(h.state)
		next.RunnerPID = pid
		next.RunnerStartedAt = processStartedAtToken(pid)
		_ = h.persistLocked(next)
	}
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

// StepGoal evaluates the Quiescence-Aware Goal Controller and registered WakeHooks once.
func (h *Host) StepGoal(ctx context.Context) (bool, goal.Status, error) {
	if h.goalCtrl == nil {
		return false, goal.Status{State: goal.StatusInactive}, nil
	}
	h.reconcileAppliedFixtureRecords(ctx)
	h.mu.Lock()
	if h.ctx.Err() != nil || h.err != nil {
		h.mu.Unlock()
		return false, goal.Status{}, errors.New("host_unavailable")
	}
	if h.state.Frozen {
		h.mu.Unlock()
		return false, h.goalCtrl.Snapshot(), nil
	}
	hasQueued := false
	for _, r := range h.state.Records {
		if r.State == "queued" {
			hasQueued = true
			break
		}
	}
	if hasQueued && h.state.Fence == "open" && h.runnerPID > 0 && goal.CountDescendantProcesses(h.runnerPID) == 0 {
		h.wake()
	}
	idle := h.state.InputState == InputIdle && h.state.Fence == "open" && !h.state.StopRequested && !h.state.SecurityStopped
	for _, r := range h.state.Records {
		if r.State == "queued" || r.State == "unknown" {
			idle = false
			break
		}
	}
	pid := h.runnerPID
	execID := h.state.Execution
	rSock := h.cfg.Socket
	workDir := h.cfg.Workspace
	seq := h.state.Sequence
	goalEnabled := h.state.Features == nil || h.state.Features.GoalChain
	hasHooks := (h.wakeHooksEnabledLocked() && len(h.state.WakeHooks) > 0) || len(h.state.Reminders) > 0 || h.state.RevertOnEvent != ""
	h.mu.Unlock()

	if pid == 0 && rSock != "" {
		if rc, derr := runner.Dial(ctx, rSock); derr == nil {
			if rstat, rerr := rc.Call(ctx, runner.Request{Op: "status", Execution: execID}); rerr == nil && rstat.PID > 0 {
				pid = rstat.PID
				h.SetRunnerPID(pid)
			}
			_ = rc.Close()
		}
	}

	cur := h.goalCtrl.Snapshot()
	if cur.State != goal.StatusActive || !goalEnabled {
		if hasHooks && idle {
			bg := h.goalCtrl.AddBackgroundTask(0) + goal.CountDescendantProcesses(pid)
			if bg == 0 {
				h.FireWakeHooks(ctx, WakeEventQuiescent, fmt.Sprintf("quiescent-seq-%d", seq), "idle_no_bg")
			}
		}
		return false, cur, nil
	}

	prevState := cur.State
	prevIdx := cur.CurrentIndex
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

	if hasHooks {
		if (st.State == goal.StatusCompleted || st.State == goal.StatusSatisfied) && prevState != st.State {
			h.FireWakeHooks(ctx, WakeEventGoalCompleted, fmt.Sprintf("goal-completed-%s", st.Spec.ID), st.Spec.Objective)
		} else if st.State == goal.StatusExhausted && prevState != goal.StatusExhausted {
			h.FireWakeHooks(ctx, WakeEventGoalStalled, fmt.Sprintf("goal-stalled-%s-%d", st.Spec.ID, st.CurrentIndex), st.LastReason)
		} else if st.CurrentIndex > prevIdx {
			h.FireWakeHooks(ctx, WakeEventGoalStep, fmt.Sprintf("goal-step-%s-%d", st.Spec.ID, st.CurrentIndex), st.Spec.Objective)
		}
		if idle && st.ActiveBackgroundWork == 0 && st.LastReason != "waiting_grace_period" && st.LastReason != "nudge_cooldown" {
			h.FireWakeHooks(ctx, WakeEventQuiescent, fmt.Sprintf("quiescent-goal-%s-step-%d", st.Spec.ID, st.CurrentIndex), "quiescent")
		}
	}

	if shouldNudge && prompt != "" {
		h.mu.Lock()
		interactiveActive := h.isInteractiveActiveLocked()
		h.mu.Unlock()
		if interactiveActive || h.HasWaitSubscribers() {
			_, err := h.EnqueueInteractive(ctx, "goal", prompt)
			return err == nil, st, err
		}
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
	return h.EvaluateUnstuckWithMode(text, false)
}

// EvaluateUnstuckWithMode evaluates unstuck rules (optionally restricted to modal-eligible
// rules when IsTmuxInputReady is false), performs any configured auto-poke, and fires
// WakeEventUnstuck / WakeEventInterventionNeeded hooks to subscribed supervisors.
func (h *Host) EvaluateUnstuckWithMode(text string, onlyModal bool) (unstuck.MatchResult, bool) {
	if h.unstuckEngine == nil || text == "" {
		return unstuck.MatchResult{}, false
	}
	h.mu.Lock()
	if h.state.Frozen || (h.state.Features != nil && !h.state.Features.AutoUnstuck) {
		h.mu.Unlock()
		return unstuck.MatchResult{}, false
	}
	harness := h.state.Adapter
	if h.state.Selection.Vendor != "" {
		switch strings.ToLower(h.state.Selection.Vendor) {
		case "anthropic":
			if harness == "" || harness == "json-fixture" {
				harness = "claude"
			}
		case "openai":
			if harness == "" || harness == "json-fixture" {
				harness = "codex"
			}
		}
	}
	interactiveActive := h.isInteractiveActiveLocked()
	backendName := h.effectiveInteractiveBackendLocked()
	backend := h.interactiveBackendLocked()
	sessID := h.interactiveSessionIDForLocked(backendName)
	tmuxSess := h.state.TmuxSession
	execID := h.state.Execution
	h.mu.Unlock()

	res, ok := h.unstuckEngine.EvaluateSupervision(harness, text, onlyModal, time.Now())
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

	ctx, cancel := context.WithTimeout(context.Background(), h.cfg.IOTimeout)
	defer cancel()

	if !res.Exhausted && res.Action != unstuck.ActionNotifySupervisor {
		if interactiveActive {
			if res.Action == unstuck.ActionKeys {
				// Modal dialogs hide the normal input prompt, so send keys directly to the interactive backend
				keyPayload := res.Payload
				if !strings.HasSuffix(keyPayload, "\n") && !strings.HasSuffix(keyPayload, ">") {
					keyPayload += "\n"
				}
				_ = backend.SendKeys(ctx, sessID, keyPayload)
			} else {
				_, _ = h.EnqueueInteractive(ctx, "unstuck:"+res.RuleID, strings.TrimSuffix(res.Payload, "\n"))
			}
		} else if res.Action == unstuck.ActionContinue || res.Action == unstuck.ActionText || res.Action == unstuck.ActionKeys {
			noticeID := fmt.Sprintf("unstuck-%s-%d-%d", res.RuleID, res.Attempt, time.Now().UnixNano())
			_, _ = h.enqueueNotice(Notice{ID: noticeID, Prompt: res.Payload}, true)
		}
	}

	excerpt := strings.TrimSpace(strings.ReplaceAll(text, "\r\n", "\n"))
	if len(excerpt) > 360 {
		excerpt = excerpt[len(excerpt)-360:]
	}
	detail := fmt.Sprintf("session=%s tmux=%s rule=%s attempt=%d action=%s exhausted=%v matched=%q suggested_action=%q excerpt=%q",
		execID, tmuxSess, res.RuleID, res.Attempt, res.Action, res.Exhausted, res.MatchedText, res.SuggestedAction, excerpt)
	triggerBase := fmt.Sprintf("%s-%d-ex-%v-%d", res.RuleID, res.Attempt, res.Exhausted, time.Now().UnixNano())
	h.FireWakeHooks(ctx, WakeEventUnstuck, "unstuck-"+triggerBase, detail)
	if res.NotifySupervisor || res.Exhausted || res.Action == unstuck.ActionNotifySupervisor {
		h.FireWakeHooks(ctx, WakeEventInterventionNeeded, "intervention-"+triggerBase, detail)
	}
	return res, true
}

func (h *Host) reconcileAppliedFixtureRecords(ctx context.Context) {
	h.mu.Lock()
	if h.driver != nil || h.ctx.Err() != nil || h.err != nil || h.state.Frozen || h.state.Fence != "unknown" {
		h.mu.Unlock()
		return
	}
	hasUnknown := false
	for _, r := range h.state.Records {
		if r.State == "unknown" {
			hasUnknown = true
			break
		}
	}
	if !hasUnknown {
		h.mu.Unlock()
		return
	}
	execID := h.state.Execution
	epoch := h.state.Epoch
	h.mu.Unlock()

	rctx, cancel := context.WithTimeout(ctx, h.cfg.IOTimeout)
	defer cancel()
	rawOut, ok := h.readRunnerBufferAll(rctx, execID, epoch)
	if !ok || len(rawOut) == 0 {
		return
	}

	h.mu.Lock()
	defer h.mu.Unlock()
	if h.ctx.Err() != nil || h.err != nil || h.state.Epoch != epoch {
		return
	}
	next := cloneState(h.state)
	changed := false
	stillUnknown := false
	for i := range next.Records {
		if next.Records[i].State != "unknown" {
			continue
		}
		targetNotice := next.Records[i].Notice.toAdapter()
		cleaned := stripReadyPrelude(rawOut)
		matched := false
		if applied, aerr := h.cfg.Adapter.Applied(cleaned, targetNotice, h.cfg.Selection); aerr == nil && applied {
			matched = true
		} else {
			for _, line := range bytes.Split(cleaned, []byte{'\n'}) {
				if len(bytes.TrimSpace(line)) == 0 {
					continue
				}
				frame := append(bytes.Clone(line), '\n')
				if applied, aerr := h.cfg.Adapter.Applied(frame, targetNotice, h.cfg.Selection); aerr == nil && applied {
					matched = true
					break
				}
			}
		}
		if matched {
			next.Records[i].State = "applied"
			changed = true
		} else {
			stillUnknown = true
		}
	}
	if changed {
		if !stillUnknown && !next.StopRequested && !next.SecurityStopped && (next.Admission == nil || !next.Admission.Failed) {
			next.Fence = "open"
		}
		if err := h.persistLocked(next); err == nil && next.Fence == "open" {
			h.wake()
		}
	}
}

func (h *Host) readRunnerBufferAll(ctx context.Context, execID string, epoch uint64) ([]byte, bool) {
	if h.client == nil {
		return nil, false
	}
	st, err := h.client.Call(ctx, runner.Request{Op: "status", Execution: execID})
	if err != nil || st.Code != "ok" || st.Overflow || st.Offset <= st.BaseOffset {
		return nil, false
	}
	offset := st.BaseOffset
	target := st.Offset
	var buf []byte
	for offset < target && len(buf) < runner.MaxOutput && ctx.Err() == nil {
		read, rerr := h.client.Call(ctx, runner.Request{Op: "read", Execution: execID, Epoch: epoch, Offset: offset})
		if rerr != nil || read.Code != "ok" || len(read.Data) == 0 {
			break
		}
		buf = append(buf, read.Data...)
		offset = read.Offset
		if read.AtTail {
			break
		}
	}
	return buf, len(buf) > 0
}

// ReadHeadlessOutputWindow reads ONLY newly appended bytes (up to 4 KiB) since
// the last watermark from a headless runner buffer and/or the latest *-exec.log
// in StateDir so the 1-second supervision loop runs EvaluateUnstuck on fresh
// errors/refusals without ever re-triggering on historical already-handled lines.
func (h *Host) ReadHeadlessOutputWindow(ctx context.Context) string {
	h.mu.Lock()
	if h.ctx.Err() != nil || h.err != nil || h.state.Frozen {
		h.mu.Unlock()
		return ""
	}
	execID := h.state.Execution
	epoch := h.state.Epoch
	stateDir := h.cfg.StateDir
	hasClient := h.client != nil
	runnerWM := h.headlessRunnerWatermark
	logPathWM := h.headlessLogPath
	logOffWM := h.headlessLogWatermark
	h.mu.Unlock()

	const maxTail = 4096
	var out string
	newRunnerWM := runnerWM
	if hasClient {
		rctx, cancel := context.WithTimeout(ctx, h.cfg.IOTimeout)
		st, err := h.client.Call(rctx, runner.Request{Op: "status", Execution: execID})
		if err == nil && st.Code == "ok" && !st.Overflow {
			if st.BaseOffset > newRunnerWM {
				newRunnerWM = st.BaseOffset
			}
			if st.Offset > newRunnerWM {
				var buf []byte
				off := newRunnerWM
				for off < st.Offset && rctx.Err() == nil {
					read, rerr := h.client.Call(rctx, runner.Request{Op: "read", Execution: execID, Epoch: epoch, Offset: off})
					if rerr != nil || read.Code != "ok" || len(read.Data) == 0 {
						break
					}
					buf = append(buf, read.Data...)
					if len(buf) > maxTail*2 {
						buf = buf[len(buf)-maxTail:]
					}
					off = read.Offset
					if read.AtTail {
						break
					}
				}
				newRunnerWM = off
				if len(buf) > maxTail {
					buf = buf[len(buf)-maxTail:]
				}
				if filtered := filterHeadlessUnstuckLines(string(buf), true); filtered != "" {
					out = filtered
				}
			}
		}
		cancel()
	}

	newLogPath := logPathWM
	newLogOff := logOffWM
	if stateDir != "" {
		if matches, err := filepath.Glob(filepath.Join(stateDir, "*-exec.log")); err == nil && len(matches) > 0 {
			latestPath := ""
			var latestTime time.Time
			for _, m := range matches {
				if fi, err := os.Stat(m); err == nil && fi.Size() > 0 && fi.ModTime().After(latestTime) {
					latestTime = fi.ModTime()
					latestPath = m
				}
			}
			if latestPath != "" {
				if f, err := os.Open(latestPath); err == nil {
					if fi, err := f.Stat(); err == nil && fi.Size() > 0 {
						size := fi.Size()
						if latestPath != newLogPath || size < newLogOff {
							newLogPath = latestPath
							newLogOff = 0
						}
						if size > newLogOff {
							off := newLogOff
							if size-off > maxTail {
								off = size - maxTail
							}
							buf := make([]byte, size-off)
							if n, _ := f.ReadAt(buf, off); n > 0 {
								newLogOff = off + int64(n)
								if filtered := filterHeadlessUnstuckLines(string(buf[:n]), false); filtered != "" {
									if out != "" {
										out += "\n"
									}
									out += filtered
								}
							}
						}
					}
					_ = f.Close()
				}
			}
		}
	}

	h.mu.Lock()
	if newRunnerWM > h.headlessRunnerWatermark {
		h.headlessRunnerWatermark = newRunnerWM
	}
	if newLogPath != "" {
		if newLogPath != h.headlessLogPath || newLogOff < h.headlessLogWatermark || newLogOff > h.headlessLogWatermark {
			h.headlessLogPath = newLogPath
			h.headlessLogWatermark = newLogOff
		}
	}
	h.mu.Unlock()
	return strings.TrimSpace(out)
}

func filterHeadlessUnstuckLines(raw string, skipFixtureJSON bool) string {
	lines := strings.Split(strings.ReplaceAll(raw, "\r\n", "\n"), "\n")
	var kept []string
	for _, line := range lines {
		t := strings.TrimSpace(line)
		if t == "" {
			continue
		}
		if skipFixtureJSON && (t == `{"kind":"ready"}` || (strings.HasPrefix(t, `{"kind":"applied",`) && strings.HasSuffix(t, "}"))) {
			continue
		}
		// Skip markdown bullet/quote/table/heading prose lines quoting error text in backticks
		cleaned := strings.TrimSpace(strings.TrimPrefix(strings.TrimPrefix(t, "⏺"), "•"))
		if strings.Contains(cleaned, "`") && (strings.HasPrefix(cleaned, "- ") || strings.HasPrefix(cleaned, "* ") || strings.HasPrefix(cleaned, "1.") || strings.HasPrefix(cleaned, "2.") || strings.HasPrefix(cleaned, "3.") || strings.HasPrefix(cleaned, "|") || strings.HasPrefix(cleaned, "#") || strings.HasPrefix(cleaned, ">")) {
			continue
		}
		kept = append(kept, t)
	}
	return strings.Join(kept, "\n")
}

func stripReadyPrelude(data []byte) []byte {
	const readyLine = "{\"kind\":\"ready\"}\n"
	for bytes.HasPrefix(data, []byte(readyLine)) {
		data = data[len(readyLine):]
	}
	return data
}
