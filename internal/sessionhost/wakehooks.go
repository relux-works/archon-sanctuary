package sessionhost

import (
	"context"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"time"

	"github.com/relux-works/haligward-sanctuary/internal/goal"
)

const (
	WakeEventQuiescent          = "quiescent"
	WakeEventGoalStep           = "goal_step"
	WakeEventGoalCompleted      = "goal_completed"
	WakeEventGoalStalled        = "goal_stalled"
	WakeEventUnstuck            = "unstuck"
	WakeEventInterventionNeeded = "intervention_needed"
)

// WakeHook defines a local supervisor wake subscription evaluated on the same
// quiescence criteria as GoalChain progression (no HTTP webhooks required).
type WakeHook struct {
	ID              string   `json:"id"`
	Events          []string `json:"events,omitempty"`
	TargetExecution string   `json:"target_execution,omitempty"`
	TmuxSession     string   `json:"tmux_session,omitempty"`
	Command         string   `json:"command,omitempty"`
	PromptTemplate  string   `json:"prompt_template,omitempty"`
	Once            bool     `json:"once,omitempty"`
	FiredCount      int      `json:"fired_count"`
	LastFiredAt     string   `json:"last_fired_at,omitempty"`
	LastTriggerKey  string   `json:"last_trigger_key,omitempty"`
}

func (w WakeHook) matchesEvent(ev string) bool {
	if len(w.Events) == 0 {
		return true
	}
	for _, candidate := range w.Events {
		c := strings.TrimSpace(candidate)
		if c == "*" || strings.EqualFold(c, ev) {
			return true
		}
		if strings.EqualFold(ev, WakeEventInterventionNeeded) && strings.EqualFold(c, "supervisor_required") {
			return true
		}
	}
	return false
}

func (h *Host) wakeHooksEnabledLocked() bool {
	if h.state.Features != nil {
		return h.state.Features.WakeHooks
	}
	return true
}

func (h *Host) AutoSupervisorHookEnabled() bool {
	h.mu.Lock()
	defer h.mu.Unlock()
	if !h.wakeHooksEnabledLocked() {
		return false
	}
	if h.state.Features != nil {
		return h.state.Features.AutoSupervisorHook
	}
	return true
}

// EnsureAutoSupervisorHook registers a default-on, repeatable (Once: false)
// supervisor WakeHook for parentExec on session startup whenever
// AutoSupervisorHook is enabled and parentExec is non-empty and distinct from
// the supervised session's own Execution ID.
func (h *Host) EnsureAutoSupervisorHook(parentExec string) (WakeHook, bool) {
	parentExec = strings.TrimSpace(parentExec)
	if parentExec == "" || !h.AutoSupervisorHookEnabled() {
		return WakeHook{}, false
	}
	h.mu.Lock()
	selfExec := strings.TrimSpace(h.state.Execution)
	h.mu.Unlock()
	if selfExec == "" || strings.EqualFold(parentExec, selfExec) {
		return WakeHook{}, false
	}
	hookID := fmt.Sprintf("sup-%s-%s", parentExec, selfExec)
	for _, existing := range h.ListWakeHooks() {
		if existing.ID == hookID || (existing.TargetExecution == parentExec && !existing.Once && existing.matchesEvent(WakeEventInterventionNeeded)) {
			return existing, false
		}
	}
	wh, err := h.AddWakeHook(WakeHook{
		ID:              hookID,
		Events:          []string{WakeEventInterventionNeeded, WakeEventUnstuck, WakeEventGoalStalled, WakeEventGoalCompleted, WakeEventQuiescent},
		TargetExecution: parentExec,
		Once:            false,
		LastTriggerKey:  "quiescent-seq-0",
	})
	if err != nil {
		return WakeHook{}, false
	}
	return wh, true
}

func (h *Host) AddWakeHook(hook WakeHook) (WakeHook, error) {
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.ctx.Err() != nil || h.err != nil {
		return WakeHook{}, errors.New("host_unavailable")
	}
	if !h.wakeHooksEnabledLocked() {
		return WakeHook{}, errors.New("wake_hooks_disabled")
	}
	hook.ID = strings.TrimSpace(hook.ID)
	if hook.ID == "" {
		hook.ID = fmt.Sprintf("wh-%d", time.Now().UnixNano())
	}
	if hook.TargetExecution == "" && hook.TmuxSession == "" && hook.Command == "" {
		return WakeHook{}, errors.New("invalid_wake_hook_target")
	}
	next := cloneState(h.state)
	replaced := false
	for i := range next.WakeHooks {
		if next.WakeHooks[i].ID == hook.ID {
			next.WakeHooks[i] = hook
			replaced = true
			break
		}
	}
	if !replaced {
		next.WakeHooks = append(next.WakeHooks, hook)
	}
	if err := h.persistLocked(next); err != nil {
		return WakeHook{}, err
	}
	return hook, nil
}

func (h *Host) RemoveWakeHook(id string) error {
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.ctx.Err() != nil || h.err != nil {
		return errors.New("host_unavailable")
	}
	next := cloneState(h.state)
	filtered := next.WakeHooks[:0]
	for _, wh := range next.WakeHooks {
		if wh.ID != id {
			filtered = append(filtered, wh)
		}
	}
	next.WakeHooks = slices.Clone(filtered)
	return h.persistLocked(next)
}

func (h *Host) ClearWakeHooks() error {
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.ctx.Err() != nil || h.err != nil {
		return errors.New("host_unavailable")
	}
	next := cloneState(h.state)
	next.WakeHooks = nil
	return h.persistLocked(next)
}

func (h *Host) ListWakeHooks() []WakeHook {
	h.mu.Lock()
	defer h.mu.Unlock()
	return slices.Clone(h.state.WakeHooks)
}

// FireWakeHooks evaluates and dispatches registered WakeHooks when the session
// reaches true quiescence or a GoalChain lifecycle transition.
func (h *Host) FireWakeHooks(ctx context.Context, event, triggerKey, detail string) int {
	h.mu.Lock()
	if h.state.Frozen {
		h.mu.Unlock()
		return 0
	}
	h.mu.Unlock()
	h.CheckModelRevert(event)
	h.StepReminders(ctx, time.Now(), event)
	h.mu.Lock()
	if h.ctx.Err() != nil || h.err != nil || !h.wakeHooksEnabledLocked() || len(h.state.WakeHooks) == 0 {
		h.mu.Unlock()
		return 0
	}
	execID := h.state.Execution
	epoch := h.state.Epoch
	goalStatus := goal.StatusInactive
	goalStep := 0
	if h.state.Goal != nil {
		goalStatus = h.state.Goal.State
		goalStep = h.state.Goal.CurrentIndex + 1
	}
	next := cloneState(h.state)
	var toFire []WakeHook
	var kept []WakeHook
	nowStr := time.Now().UTC().Format(time.RFC3339)

	for _, wh := range next.WakeHooks {
		if !wh.matchesEvent(event) || (triggerKey != "" && wh.LastTriggerKey == triggerKey) {
			kept = append(kept, wh)
			continue
		}
		wh.FiredCount++
		wh.LastFiredAt = nowStr
		wh.LastTriggerKey = triggerKey
		toFire = append(toFire, wh)
		if !wh.Once {
			kept = append(kept, wh)
		}
	}
	if len(toFire) == 0 {
		h.mu.Unlock()
		return 0
	}
	next.WakeHooks = kept
	_ = h.persistLocked(next)
	h.mu.Unlock()

	for _, wh := range toFire {
		msg := wh.PromptTemplate
		if msg == "" {
			msg = fmt.Sprintf("[Sanctuary WakeHook %s] session=%s event=%s goal_state=%s step=%d %s",
				wh.ID, execID, event, goalStatus, goalStep, detail)
		} else if (event == WakeEventInterventionNeeded || event == WakeEventUnstuck) && detail != "" && !strings.Contains(msg, detail) {
			msg = fmt.Sprintf("%s\n[Sanctuary %s] session=%s %s", msg, event, execID, detail)
		}
		if wh.TargetExecution != "" {
			homeDir := ""
			if h.cfg.StateDir != "" {
				homeDir = filepath.Dir(filepath.Dir(h.cfg.StateDir))
			}
			targetPaths := ResolveSessionPaths(homeDir, wh.TargetExecution, "", "", "")
			cctx, cancel := context.WithTimeout(ctx, 2*time.Second)
			if stResp, err := Call(cctx, targetPaths.HostSocket, Request{Op: "status"}); err == nil && stResp.Code == "ok" {
				noticeID := fmt.Sprintf("wake-%s-%s-%d", execID, wh.ID, time.Now().UnixNano())
				_, _ = Call(cctx, targetPaths.HostSocket, Request{
					Op:        "enqueue",
					Execution: stResp.State.Execution,
					Epoch:     stResp.State.Epoch,
					Notice:    Notice{ID: noticeID, Reference: noticeID, Prompt: msg},
				})
			}
			cancel()
		}
		if wh.TmuxSession != "" {
			homeDir := DefaultHomeDir()
			if h.cfg.StateDir != "" {
				homeDir = filepath.Dir(filepath.Dir(h.cfg.StateDir))
			}
			if _, err := os.Stat(filepath.Join(homeDir, "frozen-tmux.json")); err == nil {
				continue
			}
			if _, err := os.Stat(filepath.Join(homeDir, "sessions", wh.TmuxSession, "frozen-fallback.json")); err == nil {
				continue
			}
			if wh.TargetExecution == "" {
				targetPaths := ResolveSessionPaths(homeDir, wh.TmuxSession, "", "", "")
				cctx, cancel := context.WithTimeout(ctx, 2*time.Second)
				stResp, err := Call(cctx, targetPaths.HostSocket, Request{Op: "status"})
				if err == nil && stResp.Code == "ok" {
					if stResp.State.Frozen {
						cancel()
						continue
					}
					noticeID := fmt.Sprintf("wake-%s-%s-%d", execID, wh.ID, time.Now().UnixNano())
					if enqResp, enqErr := Call(cctx, targetPaths.HostSocket, Request{
						Op:        "enqueue",
						Execution: stResp.State.Execution,
						Epoch:     stResp.State.Epoch,
						Notice:    Notice{ID: noticeID, Reference: noticeID, Prompt: msg},
					}); enqErr == nil && enqResp.Code == "ok" {
						cancel()
						continue
					}
				}
				cancel()
			}
			cctx, cancel := context.WithTimeout(ctx, 5*time.Second)
			drv := h.tmuxDriver()
			pane, perr := drv.CapturePane(cctx, wh.TmuxSession)
			if perr == nil && (strings.TrimSpace(pane) == "" || func() bool { r, _ := IsTmuxInputReady(pane); return r }()) {
				flatMsg := strings.Join(strings.Fields(msg), " ")
				if flatMsg != "" {
					_ = deliverTmuxMessage(cctx, drv, wh.TmuxSession, wh.ID, flatMsg)
				}
			}
			cancel()
		}
		if wh.Command != "" {
			cctx, cancel := context.WithTimeout(ctx, 5*time.Second)
			cmd := exec.CommandContext(cctx, "sh", "-c", wh.Command)
			cmd.Env = os.Environ()
			for _, prefix := range []string{"HALIGWARD_WAKE_", "ARCHON_WAKE_"} {
				cmd.Env = append(cmd.Env,
					prefix+"EXECUTION="+execID,
					fmt.Sprintf("%sEPOCH=%d", prefix, epoch),
					prefix+"EVENT="+event,
					prefix+"GOAL_STATUS="+goalStatus,
					fmt.Sprintf("%sSTEP=%d", prefix, goalStep),
					prefix+"MESSAGE="+msg,
				)
			}
			_ = cmd.Run()
			cancel()
		}
	}
	return len(toFire)
}
