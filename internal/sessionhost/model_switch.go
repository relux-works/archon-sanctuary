package sessionhost

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"time"
)

const (
	ModelSetOp    ControlOperation = "model.set"
	ModelRevertOp ControlOperation = "model.revert"
	ModelStatusOp ControlOperation = "model.status"
)

type ModelSwitchControl struct {
	Vendor        string `json:"vendor,omitempty"`
	Model         string `json:"model,omitempty"`
	Reasoning     string `json:"reasoning,omitempty"`
	RevertOnEvent string `json:"revert_on_event,omitempty"`
}

// WriteSelectionEnv persists the active Selection to <state_dir>/selection.env
// so supervised runner scripts (codex exec resume, claude --resume, agy --resume)
// automatically apply the latest model and reasoning effort on the very next turn.
func (h *Host) writeSelectionEnvLocked(sel Selection) {
	if h.cfg.StateDir == "" {
		return
	}
	envPath := filepath.Join(h.cfg.StateDir, "selection.env")
	var content string
	for _, prefix := range []string{"HALIGWARD", "ARCHON"} {
		content += fmt.Sprintf("%[1]s_VENDOR=%[2]q\n%[1]s_MODEL=%[3]q\n%[1]s_REASONING=%[4]q\n",
			prefix, sel.Vendor, sel.Model, sel.Reasoning)
	}
	_ = os.WriteFile(envPath, []byte(content), 0600)
}

// SwitchModel updates the session's active Model and/or Reasoning selection and
// optionally arms an automatic revert trigger (e.g. "quiescent", "goal_step",
// "goal_completed", "goal_stalled") that restores the previous Selection when fired.
func (h *Host) SwitchModel(ctrl ModelSwitchControl) (State, error) {
	ctrl.Vendor = strings.TrimSpace(ctrl.Vendor)
	ctrl.Model = strings.TrimSpace(ctrl.Model)
	ctrl.Reasoning = strings.TrimSpace(ctrl.Reasoning)
	ctrl.RevertOnEvent = strings.TrimSpace(ctrl.RevertOnEvent)

	if ctrl.Vendor == "" && ctrl.Model == "" && ctrl.Reasoning == "" {
		return State{}, errors.New("invalid_model_selection")
	}
	if ctrl.RevertOnEvent != "" {
		switch ctrl.RevertOnEvent {
		case WakeEventQuiescent, WakeEventGoalStep, WakeEventGoalCompleted, WakeEventGoalStalled:
		default:
			return State{}, errors.New("invalid_revert_event")
		}
	}

	h.mu.Lock()
	defer h.mu.Unlock()
	if h.ctx.Err() != nil || h.err != nil {
		return State{}, errors.New("host_unavailable")
	}
	if h.state.Features != nil && !h.state.Features.ModelSwitch {
		return State{}, ErrAccessLocked
	}
	next := cloneState(h.state)
	if ctrl.RevertOnEvent != "" && next.SavedSelection == nil {
		prev := next.Selection
		next.SavedSelection = &prev
	}
	if ctrl.RevertOnEvent != "" {
		next.RevertOnEvent = ctrl.RevertOnEvent
	}
	if ctrl.Vendor != "" {
		next.Selection.Vendor = ctrl.Vendor
	}
	if ctrl.Model != "" {
		next.Selection.Model = ctrl.Model
	}
	if ctrl.Reasoning != "" {
		next.Selection.Reasoning = ctrl.Reasoning
	}
	if err := h.persistLocked(next); err != nil {
		return State{}, err
	}
	h.writeSelectionEnvLocked(next.Selection)
	return debugPublicState(cloneState(h.state), time.Now()), nil
}

// RevertModel restores SavedSelection immediately if one is armed.
func (h *Host) RevertModel() (bool, State, error) {
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.ctx.Err() != nil || h.err != nil {
		return false, State{}, errors.New("host_unavailable")
	}
	if h.state.SavedSelection == nil {
		return false, debugPublicState(cloneState(h.state), time.Now()), nil
	}
	next := cloneState(h.state)
	next.Selection = *next.SavedSelection
	next.SavedSelection = nil
	next.RevertOnEvent = ""
	if err := h.persistLocked(next); err != nil {
		return false, State{}, err
	}
	h.writeSelectionEnvLocked(next.Selection)
	return true, debugPublicState(cloneState(h.state), time.Now()), nil
}

// CheckModelRevert evaluates whether event matches RevertOnEvent and restores
// SavedSelection automatically.
func (h *Host) CheckModelRevert(event string) bool {
	if event == "" {
		return false
	}
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.ctx.Err() != nil || h.err != nil || h.state.SavedSelection == nil || h.state.RevertOnEvent != event {
		return false
	}
	next := cloneState(h.state)
	next.Selection = *next.SavedSelection
	next.SavedSelection = nil
	next.RevertOnEvent = ""
	if err := h.persistLocked(next); err != nil {
		return false
	}
	h.writeSelectionEnvLocked(next.Selection)
	return true
}
