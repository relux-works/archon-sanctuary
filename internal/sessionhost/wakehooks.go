package sessionhost

import (
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"syscall"
	"time"

	"github.com/relux-works/haligward-sanctuary/internal/goal"
)

var (
	wakeLogMu     sync.Mutex
	wakeLogOutput io.Writer = os.Stderr

	wakeRetryMu      sync.RWMutex
	wakeRetryBackoff = []time.Duration{
		250 * time.Millisecond,
		500 * time.Millisecond,
		1 * time.Second,
		2 * time.Second,
		4 * time.Second,
	}
)

// SetWakeHookRetryBackoff overrides the bounded retry backoff schedule used by
// FireWakeHooks for transient target delivery failures (host_unavailable,
// connection refused, mid-restart reset/EOF, or epoch_mismatch) and returns a
// restore function. Passing nil resets to the default schedule.
func SetWakeHookRetryBackoff(delays []time.Duration) func() {
	wakeRetryMu.Lock()
	prev := slices.Clone(wakeRetryBackoff)
	if delays == nil {
		wakeRetryBackoff = []time.Duration{
			250 * time.Millisecond,
			500 * time.Millisecond,
			1 * time.Second,
			2 * time.Second,
			4 * time.Second,
		}
	} else {
		wakeRetryBackoff = slices.Clone(delays)
	}
	wakeRetryMu.Unlock()
	return func() {
		wakeRetryMu.Lock()
		wakeRetryBackoff = prev
		wakeRetryMu.Unlock()
	}
}

func currentWakeHookRetryBackoff() []time.Duration {
	wakeRetryMu.RLock()
	defer wakeRetryMu.RUnlock()
	return slices.Clone(wakeRetryBackoff)
}

func logWakeHookInfo(execID, hookID, event, detail string) {
	wakeLogMu.Lock()
	w := wakeLogOutput
	wakeLogMu.Unlock()
	if w == nil {
		return
	}
	_, _ = fmt.Fprintf(w, "[haligward-sanctuary] wakehook delivery recovered: execution=%s hook=%s event=%s %s\n", execID, hookID, event, detail)
}

// isTransientWakeHookTransportError reports whether a WakeHook target IPC error
// is a transient transport/startup failure (e.g. target host restarting or not
// yet bound after reboot) that merits bounded backoff retry.
func isTransientWakeHookTransportError(err error) bool {
	if err == nil {
		return false
	}
	if errors.Is(err, context.Canceled) || errors.Is(err, context.DeadlineExceeded) {
		return false
	}
	if errors.Is(err, syscall.ECONNREFUSED) || errors.Is(err, syscall.ENOENT) || errors.Is(err, io.EOF) || errors.Is(err, io.ErrUnexpectedEOF) {
		return true
	}
	msg := strings.ToLower(err.Error())
	return msg == "host_unavailable" ||
		msg == "host_request_unknown" ||
		msg == "host_response_unknown" ||
		strings.Contains(msg, "host_unavailable") ||
		strings.Contains(msg, "connection refused") ||
		strings.Contains(msg, "no such file or directory")
}

func isTransientWakeHookCode(code string) bool {
	switch strings.ToLower(strings.TrimSpace(code)) {
	case "host_unavailable", "epoch_mismatch":
		return true
	default:
		return false
	}
}

func sleepWakeRetry(ctx context.Context, delay time.Duration) bool {
	if delay <= 0 {
		return ctx.Err() == nil
	}
	if deadline, ok := ctx.Deadline(); ok {
		// Leave headroom so bounded retries preserve the concrete transport error
		// instead of exhausting the caller's deadline into DeadlineExceeded.
		if time.Until(deadline) <= delay+150*time.Millisecond {
			return false
		}
	}
	timer := time.NewTimer(delay)
	defer timer.Stop()
	select {
	case <-timer.C:
		return ctx.Err() == nil
	case <-ctx.Done():
		return false
	}
}

func deliverWakeHookTarget(ctx context.Context, homeDir, execID string, wh WakeHook, event, msg string) string {
	targetSocket := strings.TrimSpace(wh.TargetSocket)
	targetLabel := wh.TargetExecution
	if targetSocket == "" {
		targetSocket = ResolveExistingHostSocket(homeDir, wh.TargetExecution)
	} else if targetLabel == "" {
		targetLabel = targetSocket
	}
	backoffs := currentWakeHookRetryBackoff()
	maxAttempts := len(backoffs) + 1
	var lastErr string
	attempts := 0

	for attempt := 0; attempt < maxAttempts; attempt++ {
		if ctx.Err() != nil {
			if lastErr == "" {
				lastErr = fmt.Sprintf("target_execution=%s status_error=%v", targetLabel, ctx.Err())
			}
			break
		}
		attempts = attempt + 1
		cctx, cancel := context.WithTimeout(ctx, 2*time.Second)
		stResp, err := Call(cctx, targetSocket, Request{Op: "status"})
		transient := false
		if err != nil {
			lastErr = fmt.Sprintf("target_execution=%s status_error=%v", targetLabel, err)
			transient = isTransientWakeHookTransportError(err)
		} else if stResp.Code != "ok" {
			lastErr = fmt.Sprintf("target_execution=%s status_code=%s", targetLabel, stResp.Code)
			transient = isTransientWakeHookCode(stResp.Code)
		} else {
			noticeID := fmt.Sprintf("wake-%s-%s-%d", execID, wh.ID, time.Now().UnixNano())
			enqResp, enqErr := Call(cctx, targetSocket, Request{
				Op:        "enqueue",
				Execution: stResp.State.Execution,
				Epoch:     stResp.State.Epoch,
				Notice:    Notice{ID: noticeID, Reference: noticeID, Prompt: msg},
			})
			if enqErr != nil {
				lastErr = fmt.Sprintf("target_execution=%s enqueue_error=%v", targetLabel, enqErr)
				transient = isTransientWakeHookTransportError(enqErr)
			} else if enqResp.Code != "ok" {
				lastErr = fmt.Sprintf("target_execution=%s enqueue_code=%s", targetLabel, enqResp.Code)
				transient = isTransientWakeHookCode(enqResp.Code)
			} else {
				cancel()
				if attempts > 1 {
					logWakeHookInfo(execID, wh.ID, event, fmt.Sprintf("target_execution=%s attempts=%d", targetLabel, attempts))
				}
				return ""
			}
		}
		cancel()
		if !transient || attempt >= len(backoffs) {
			break
		}
		if !sleepWakeRetry(ctx, backoffs[attempt]) {
			break
		}
	}
	if attempts > 1 && lastErr != "" {
		return fmt.Sprintf("%s attempts=%d", lastErr, attempts)
	}
	return lastErr
}

// SetWakeHookLogOutput redirects WakeHook delivery diagnostics (defaulting to
// os.Stderr / host.log) and returns a restore function.
func SetWakeHookLogOutput(w io.Writer) func() {
	wakeLogMu.Lock()
	prev := wakeLogOutput
	if w == nil {
		wakeLogOutput = os.Stderr
	} else {
		wakeLogOutput = w
	}
	wakeLogMu.Unlock()
	return func() {
		wakeLogMu.Lock()
		wakeLogOutput = prev
		wakeLogMu.Unlock()
	}
}

func logWakeHookError(execID, hookID, event, errMsg string) {
	wakeLogMu.Lock()
	w := wakeLogOutput
	wakeLogMu.Unlock()
	if w == nil {
		return
	}
	_, _ = fmt.Fprintf(w, "[haligward-sanctuary] wakehook delivery failed: execution=%s hook=%s event=%s %s\n", execID, hookID, event, errMsg)
}

const (
	WakeEventQuiescent          = "quiescent"
	WakeEventGoalStep           = "goal_step"
	WakeEventGoalCompleted      = "goal_completed"
	WakeEventGoalStalled        = "goal_stalled"
	WakeEventUnstuck            = "unstuck"
	WakeEventInterventionNeeded = "intervention_needed"
)

// DefaultSupervisorWakeEvents returns the default event set for standing
// repeatable supervisor WakeHooks and auto_supervisor_hook. Quiescent is
// intentionally excluded by default to avoid routine reminder false wakeups;
// callers wanting quiescence watches pass explicit --on quiescent (or
// --once --on quiescent).
func DefaultSupervisorWakeEvents() []string {
	return []string{WakeEventInterventionNeeded, WakeEventGoalStalled, WakeEventGoalCompleted}
}

// WakeHook defines a local supervisor wake subscription evaluated on the same
// quiescence criteria as GoalChain progression (no HTTP webhooks required).
type WakeHook struct {
	ID                string   `json:"id"`
	Events            []string `json:"events,omitempty"`
	TargetExecution   string   `json:"target_execution,omitempty"`
	TargetSocket      string   `json:"target_socket,omitempty"`
	TmuxSession       string   `json:"tmux_session,omitempty"`
	Command           string   `json:"command,omitempty"`
	PromptTemplate    string   `json:"prompt_template,omitempty"`
	Once              bool     `json:"once,omitempty"`
	FiredCount        int      `json:"fired_count"`
	LastFiredAt       string   `json:"last_fired_at,omitempty"`
	LastTriggerKey    string   `json:"last_trigger_key,omitempty"`
	LastDeliveryError string   `json:"last_delivery_error,omitempty"`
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
	return h.EnsureAutoSupervisorHookWithSocket(parentExec, "")
}

// EnsureAutoSupervisorHookWithSocket registers a default-on repeatable
// supervisor WakeHook optionally targeting a cross-UID parentSocket.
func (h *Host) EnsureAutoSupervisorHookWithSocket(parentExec, parentSocket string) (WakeHook, bool) {
	parentExec = strings.TrimSpace(parentExec)
	parentSocket = strings.TrimSpace(parentSocket)
	if (parentExec == "" && parentSocket == "") || !h.AutoSupervisorHookEnabled() {
		return WakeHook{}, false
	}
	h.mu.Lock()
	selfExec := strings.TrimSpace(h.state.Execution)
	h.mu.Unlock()
	if selfExec == "" || (parentExec != "" && strings.EqualFold(parentExec, selfExec)) {
		return WakeHook{}, false
	}
	supLabel := parentExec
	if supLabel == "" {
		supLabel = "supervisor"
	}
	hookID := fmt.Sprintf("sup-%s-%s", supLabel, selfExec)
	for _, existing := range h.ListWakeHooks() {
		if existing.ID == hookID || (parentExec != "" && existing.TargetExecution == parentExec && !existing.Once && existing.matchesEvent(WakeEventInterventionNeeded)) {
			return existing, false
		}
	}
	wh, err := h.AddWakeHook(WakeHook{
		ID:              hookID,
		Events:          DefaultSupervisorWakeEvents(),
		TargetExecution: parentExec,
		TargetSocket:    parentSocket,
		Once:            false,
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
	if hook.TargetExecution == "" && strings.TrimSpace(hook.TargetSocket) == "" && hook.TmuxSession == "" && hook.Command == "" {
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

	deliverCtx, cancelDeliver := context.WithCancel(ctx)
	stopHostWatch := context.AfterFunc(h.ctx, cancelDeliver)
	defer func() {
		stopHostWatch()
		cancelDeliver()
	}()

	type hookResult struct {
		id     string
		errMsg string
	}
	resultsSlice := make([]hookResult, len(toFire))
	var wg sync.WaitGroup
	for idx, wh := range toFire {
		wg.Add(1)
		go func(i int, wh WakeHook) {
			defer wg.Done()
			msg := wh.PromptTemplate
			if msg == "" {
				msg = fmt.Sprintf("[Sanctuary WakeHook %s] session=%s event=%s goal_state=%s step=%d %s",
					wh.ID, execID, event, goalStatus, goalStep, detail)
			} else if (event == WakeEventInterventionNeeded || event == WakeEventUnstuck) && detail != "" && !strings.Contains(msg, detail) {
				msg = fmt.Sprintf("%s\n[Sanctuary %s] session=%s %s", msg, event, execID, detail)
			}
			var errs []string
			if wh.TargetExecution != "" || strings.TrimSpace(wh.TargetSocket) != "" {
				homeDir := ""
				if h.cfg.StateDir != "" {
					homeDir = filepath.Dir(filepath.Dir(h.cfg.StateDir))
				}
				if targetErr := deliverWakeHookTarget(deliverCtx, homeDir, execID, wh, event, msg); targetErr != "" {
					errs = append(errs, targetErr)
				}
			}
			if wh.TmuxSession != "" {
				homeDir := DefaultHomeDir()
				if h.cfg.StateDir != "" {
					homeDir = filepath.Dir(filepath.Dir(h.cfg.StateDir))
				}
				skipTmux := false
				if _, err := os.Stat(filepath.Join(homeDir, "frozen-tmux.json")); err == nil {
					skipTmux = true
				}
				if !skipTmux {
					if _, err := os.Stat(filepath.Join(homeDir, "sessions", wh.TmuxSession, "frozen-fallback.json")); err == nil {
						skipTmux = true
					}
				}
				if !skipTmux && wh.TargetExecution == "" {
					targetPaths := ResolveSessionPaths(homeDir, wh.TmuxSession, "", "", "")
					cctx, cancel := context.WithTimeout(deliverCtx, 2*time.Second)
					stResp, err := Call(cctx, targetPaths.HostSocket, Request{Op: "status"})
					if err == nil && stResp.Code == "ok" {
						if stResp.State.Frozen {
							skipTmux = true
						} else {
							noticeID := fmt.Sprintf("wake-%s-%s-%d", execID, wh.ID, time.Now().UnixNano())
							enqResp, enqErr := Call(cctx, targetPaths.HostSocket, Request{
								Op:        "enqueue",
								Execution: stResp.State.Execution,
								Epoch:     stResp.State.Epoch,
								Notice:    Notice{ID: noticeID, Reference: noticeID, Prompt: msg},
							})
							if enqErr == nil && enqResp.Code == "ok" {
								skipTmux = true
							} else if enqErr != nil {
								logWakeHookError(execID, wh.ID, event, fmt.Sprintf("tmux_host=%s enqueue_error=%v (falling back to tmux)", wh.TmuxSession, enqErr))
							} else {
								logWakeHookError(execID, wh.ID, event, fmt.Sprintf("tmux_host=%s enqueue_code=%s (falling back to tmux)", wh.TmuxSession, enqResp.Code))
							}
						}
					} else if err != nil && err.Error() != "host_unavailable" {
						logWakeHookError(execID, wh.ID, event, fmt.Sprintf("tmux_host=%s status_error=%v (falling back to tmux)", wh.TmuxSession, err))
					}
					cancel()
				}
				if !skipTmux {
					cctx, cancel := context.WithTimeout(deliverCtx, 5*time.Second)
					drv := h.tmuxDriver()
					pane, perr := drv.CapturePane(cctx, wh.TmuxSession)
					if perr != nil {
						errs = append(errs, fmt.Sprintf("tmux_session=%s capture_error=%v", wh.TmuxSession, perr))
					} else if strings.TrimSpace(pane) == "" || func() bool { r, _ := IsTmuxInputReady(pane); return r }() {
						flatMsg := strings.Join(strings.Fields(msg), " ")
						if flatMsg != "" {
							if derr := deliverTmuxMessage(cctx, drv, wh.TmuxSession, wh.ID, flatMsg); derr != nil {
								errs = append(errs, fmt.Sprintf("tmux_session=%s deliver_error=%v", wh.TmuxSession, derr))
							}
						}
					}
					cancel()
				}
			}
			if wh.Command != "" {
				cctx, cancel := context.WithTimeout(deliverCtx, 5*time.Second)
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
				if cerr := cmd.Run(); cerr != nil {
					errs = append(errs, fmt.Sprintf("command_error=%v", cerr))
				}
				cancel()
			}
			errSummary := strings.Join(errs, "; ")
			if len(errSummary) > 256 {
				errSummary = errSummary[:256]
			}
			if errSummary != "" {
				logWakeHookError(execID, wh.ID, event, errSummary)
			}
			resultsSlice[i] = hookResult{id: wh.ID, errMsg: errSummary}
		}(idx, wh)
	}
	wg.Wait()

	deliveryResults := make(map[string]string, len(resultsSlice))
	for _, r := range resultsSlice {
		deliveryResults[r.id] = r.errMsg
	}
	h.recordWakeHookDeliveryErrors(deliveryResults)
	return len(toFire)
}

func (h *Host) recordWakeHookDeliveryErrors(results map[string]string) {
	if len(results) == 0 {
		return
	}
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.ctx.Err() != nil || h.err != nil {
		return
	}
	changed := false
	next := cloneState(h.state)
	for i := range next.WakeHooks {
		if errText, ok := results[next.WakeHooks[i].ID]; ok && next.WakeHooks[i].LastDeliveryError != errText {
			next.WakeHooks[i].LastDeliveryError = errText
			changed = true
		}
	}
	if changed {
		_ = h.persistLocked(next)
	}
}
