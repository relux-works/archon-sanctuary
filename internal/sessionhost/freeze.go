package sessionhost

import (
	"context"
	"encoding/json"
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"syscall"
	"time"

	"github.com/relux-works/haligward-sanctuary/internal/goal"
	"github.com/relux-works/haligward-sanctuary/internal/runner"
)

const (
	FreezeOp   ControlOperation = "freeze"
	UnfreezeOp ControlOperation = "unfreeze"
)

// Freeze atomically suspends the supervised session:
//  1. Marks State.Frozen = true (with FrozenAt and FreezeReason) and holds the delivery fence FIRST
//     under h.mu.Lock(), preventing GoalChain ticks, WakeHooks, Reminders, Auto-Unstuck, and h.loop() writes.
//  2. Discovers the runner PID and all live descendant PIDs in its process tree and sends SIGSTOP
//     so in-flight network/API requests and background tools pause immediately at the OS level.
func (h *Host) Freeze(ctx context.Context, reason string) ([]int, error) {
	reason = strings.TrimSpace(reason)
	if reason == "" {
		reason = "operator_freeze"
	}
	h.mu.Lock()
	if h.ctx.Err() != nil || h.err != nil {
		h.mu.Unlock()
		return nil, errors.New("host_unavailable")
	}
	pid := h.runnerPID
	if pid == 0 {
		pid = h.state.RunnerPID
	}
	execID := h.state.Execution
	rSock := h.cfg.Socket
	interactiveActive := h.isInteractiveActiveLocked()
	backendName := h.effectiveInteractiveBackendLocked()
	backend := h.interactiveBackendLocked()
	sessID := h.interactiveSessionIDForLocked(backendName)

	// 1. Immediately mark Frozen = true and hold fence BEFORE sending SIGSTOP
	// so h.loop(), StepReminders, and StepGoal never write to a stopped runner.
	first := cloneState(h.state)
	if !first.Frozen {
		first.PreFreezeFence = first.Fence
	}
	first.Frozen = true
	first.FrozenAt = time.Now().UTC().Format(time.RFC3339)
	first.FreezeReason = reason
	if first.Fence == "open" {
		first.Fence = "held"
	}
	if err := h.persistLocked(first); err != nil {
		h.mu.Unlock()
		return nil, err
	}
	h.mu.Unlock()

	if pid == 0 && rSock != "" {
		if rc, derr := runner.Dial(ctx, rSock); derr == nil {
			if rstat, rerr := rc.Call(ctx, runner.Request{Op: "status", Execution: execID}); rerr == nil && rstat.PID > 0 {
				pid = rstat.PID
			}
			_ = rc.Close()
		}
	}
	if pid == 0 && interactiveActive {
		pid = backend.ProcessPID(ctx, sessID)
	}

	selfPID := os.Getpid()
	var frozenPIDs []int
	if pid > 0 {
		targets := append([]int{pid}, goal.ListDescendantPIDs(pid)...)
		for _, targetPID := range targets {
			if targetPID <= 1 || targetPID == selfPID {
				continue
			}
			if err := syscall.Kill(targetPID, syscall.SIGSTOP); err == nil {
				frozenPIDs = append(frozenPIDs, targetPID)
			}
		}
	}

	h.mu.Lock()
	defer h.mu.Unlock()
	if h.ctx.Err() != nil || h.err != nil {
		return frozenPIDs, errors.New("host_unavailable")
	}
	if pid > 0 {
		h.runnerPID = pid
	}
	next := cloneState(h.state)
	if pid > 0 {
		if next.RunnerPID != pid {
			next.RunnerStartedAt = processStartedAtToken(pid)
		}
		next.RunnerPID = pid
	}
	for _, p := range frozenPIDs {
		if !slices.Contains(next.FrozenPIDs, p) {
			next.FrozenPIDs = append(next.FrozenPIDs, p)
		}
	}
	if err := h.persistLocked(next); err != nil {
		return frozenPIDs, err
	}
	return slices.Clone(h.state.FrozenPIDs), nil
}

// Unfreeze resumes a frozen session:
//  1. Sends SIGCONT to all recorded FrozenPIDs and current descendant processes of the runner FIRST.
//  2. Clears State.Frozen, restores the pre-freeze delivery fence, and flushes pending interactive/headless queues.
func (h *Host) Unfreeze(ctx context.Context) ([]int, error) {
	h.mu.Lock()
	if h.ctx.Err() != nil || h.err != nil {
		h.mu.Unlock()
		return nil, errors.New("host_unavailable")
	}
	pid := h.runnerPID
	if pid == 0 {
		pid = h.state.RunnerPID
	}
	recorded := slices.Clone(h.state.FrozenPIDs)
	preFence := h.state.PreFreezeFence
	interactiveActive := h.isInteractiveActiveLocked()
	h.mu.Unlock()

	selfPID := os.Getpid()
	targets := slices.Clone(recorded)
	if pid > 0 {
		for _, p := range append([]int{pid}, goal.ListDescendantPIDs(pid)...) {
			if !slices.Contains(targets, p) {
				targets = append(targets, p)
			}
		}
	}
	var resumed []int
	for _, targetPID := range targets {
		if targetPID <= 1 || targetPID == selfPID {
			continue
		}
		if err := syscall.Kill(targetPID, syscall.SIGCONT); err == nil {
			resumed = append(resumed, targetPID)
		}
	}

	h.mu.Lock()
	if h.ctx.Err() != nil || h.err != nil {
		h.mu.Unlock()
		return resumed, errors.New("host_unavailable")
	}
	next := cloneState(h.state)
	next.Frozen = false
	next.FrozenAt = ""
	next.FreezeReason = ""
	next.FrozenPIDs = nil
	if preFence != "" {
		next.Fence = preFence
	} else if next.Fence == "held" {
		next.Fence = "open"
	}
	next.PreFreezeFence = ""
	if err := h.persistLocked(next); err != nil {
		h.mu.Unlock()
		return resumed, err
	}
	h.mu.Unlock()

	h.wake()
	h.notifyWaiters()
	if interactiveActive {
		_, _ = h.FlushInteractiveQueue(ctx)
	}
	return resumed, nil
}

func resolveTmuxPanePID(ctx context.Context, tmuxSession string) int {
	cctx, cancel := context.WithTimeout(ctx, 1500*time.Millisecond)
	defer cancel()
	out, err := exec.CommandContext(cctx, "tmux", "list-panes", "-t", tmuxSession, "-F", "#{pane_pid}").Output()
	if err != nil {
		return 0
	}
	for _, line := range strings.Split(strings.TrimSpace(string(out)), "\n") {
		if pid, err := strconv.Atoi(strings.TrimSpace(line)); err == nil && pid > 0 {
			return pid
		}
	}
	return 0
}

type StandaloneTmuxFreezeRecord struct {
	Session  string `json:"session"`
	PanePID  int    `json:"pane_pid"`
	PIDs     []int  `json:"pids"`
	FrozenAt string `json:"frozen_at"`
	Reason   string `json:"reason"`
}

// FreezeStandaloneTmuxAgents discovers unmanaged tmux panes running agent harnesses
// (codex, claude, agy) outside of excluded session names, sends SIGSTOP to their
// descendant agent trees, and persists the frozen PID ledger in <homeDir>/frozen-tmux.json.
func FreezeStandaloneTmuxAgents(ctx context.Context, homeDir string, exclude map[string]bool, reason string) ([]StandaloneTmuxFreezeRecord, error) {
	if homeDir == "" {
		homeDir = DefaultHomeDir()
	}
	cctx, cancel := context.WithTimeout(ctx, 2*time.Second)
	defer cancel()
	out, err := exec.CommandContext(cctx, "tmux", "list-panes", "-a", "-F", "#{session_name}\t#{pane_pid}").Output()
	if err != nil {
		return nil, nil
	}
	selfPID := os.Getpid()
	var records []StandaloneTmuxFreezeRecord
	for _, line := range strings.Split(strings.TrimSpace(string(out)), "\n") {
		parts := strings.Split(line, "\t")
		if len(parts) < 2 {
			continue
		}
		sessName := strings.TrimSpace(parts[0])
		panePID, err := strconv.Atoi(strings.TrimSpace(parts[1]))
		if err != nil || panePID <= 1 || exclude[sessName] {
			continue
		}
		desc := goal.ListDescendantPIDs(panePID)
		if len(desc) == 0 {
			continue
		}
		var frozen []int
		for _, p := range desc {
			if p <= 1 || p == selfPID {
				continue
			}
			if syscall.Kill(p, syscall.SIGSTOP) == nil {
				frozen = append(frozen, p)
			}
		}
		if len(frozen) > 0 {
			records = append(records, StandaloneTmuxFreezeRecord{
				Session:  sessName,
				PanePID:  panePID,
				PIDs:     frozen,
				FrozenAt: time.Now().UTC().Format(time.RFC3339),
				Reason:   reason,
			})
		}
	}
	_ = os.MkdirAll(homeDir, 0700)
	raw, _ := json.MarshalIndent(records, "", "  ")
	_ = os.WriteFile(filepath.Join(homeDir, "frozen-tmux.json"), raw, 0600)
	return records, nil
}

// UnfreezeStandaloneTmuxAgents resumes all PIDs recorded in <homeDir>/frozen-tmux.json
// and removes the ledger file.
func UnfreezeStandaloneTmuxAgents(homeDir string) ([]StandaloneTmuxFreezeRecord, error) {
	if homeDir == "" {
		homeDir = DefaultHomeDir()
	}
	ledgerPath := filepath.Join(homeDir, "frozen-tmux.json")
	raw, err := os.ReadFile(ledgerPath)
	if err != nil {
		if os.IsNotExist(err) {
			return nil, nil
		}
		return nil, err
	}
	var records []StandaloneTmuxFreezeRecord
	if err := json.Unmarshal(raw, &records); err != nil {
		return nil, err
	}
	for _, rec := range records {
		targets := slices.Clone(rec.PIDs)
		for _, p := range goal.ListDescendantPIDs(rec.PanePID) {
			if !slices.Contains(targets, p) {
				targets = append(targets, p)
			}
		}
		for _, p := range targets {
			if p > 1 {
				_ = syscall.Kill(p, syscall.SIGCONT)
			}
		}
	}
	_ = os.Remove(ledgerPath)
	return records, nil
}

type FallbackFreezeRecord struct {
	Execution string `json:"execution"`
	Reason    string `json:"reason"`
	FrozenAt  string `json:"frozen_at"`
	PIDs      []int  `json:"pids"`
}

func FallbackFreezeSession(ctx context.Context, homeDir, sock string, state State, reason string) (FallbackFreezeRecord, error) {
	if homeDir == "" {
		homeDir = DefaultHomeDir()
	}
	if reason == "" {
		reason = "operator_vpn_switch"
	}
	execID := state.Execution
	if sock != "" && execID != "" {
		_, _ = Call(ctx, sock, Request{Op: "hold", Execution: execID, Epoch: state.Epoch})
	}
	selfPID := os.Getpid()
	var targets []int
	addTarget := func(p int) {
		if p > 1 && p != selfPID && !slices.Contains(targets, p) {
			targets = append(targets, p)
		}
	}
	runnerPID := state.RunnerPID
	if runnerPID == 0 && execID != "" {
		paths := ResolveSessionPaths(homeDir, execID, "", "", "")
		if rc, err := runner.Dial(ctx, paths.RunnerSocket); err == nil {
			if rstat, err := rc.Call(ctx, runner.Request{Op: "status", Execution: execID}); err == nil && rstat.PID > 0 {
				runnerPID = rstat.PID
			}
			_ = rc.Close()
		}
	}
	if runnerPID > 0 {
		addTarget(runnerPID)
		for _, p := range goal.ListDescendantPIDs(runnerPID) {
			addTarget(p)
		}
	}
	if state.TmuxSession != "" {
		if panePID := resolveTmuxPanePID(ctx, state.TmuxSession); panePID > 0 {
			for _, p := range goal.ListDescendantPIDs(panePID) {
				addTarget(p)
			}
		}
	}
	if execID != "" {
		for _, hp := range findHostDaemonPIDs(ctx, execID) {
			for _, p := range goal.ListDescendantPIDs(hp) {
				addTarget(p)
			}
			addTarget(hp)
		}
	}
	var frozen []int
	for _, p := range targets {
		if syscall.Kill(p, syscall.SIGSTOP) == nil {
			frozen = append(frozen, p)
		}
	}
	rec := FallbackFreezeRecord{
		Execution: execID,
		Reason:    reason,
		FrozenAt:  time.Now().UTC().Format(time.RFC3339),
		PIDs:      frozen,
	}
	if execID != "" {
		sessDir := filepath.Join(homeDir, "sessions", execID)
		_ = os.MkdirAll(sessDir, 0700)
		raw, _ := json.MarshalIndent(rec, "", "  ")
		_ = os.WriteFile(filepath.Join(sessDir, "frozen-fallback.json"), raw, 0600)
	}
	return rec, nil
}

func FallbackUnfreezeSession(ctx context.Context, homeDir, sock, execID string) ([]int, bool) {
	if homeDir == "" {
		homeDir = DefaultHomeDir()
	}
	fbPath := filepath.Join(homeDir, "sessions", execID, "frozen-fallback.json")
	raw, err := os.ReadFile(fbPath)
	if err != nil {
		return nil, false
	}
	var rec FallbackFreezeRecord
	_ = json.Unmarshal(raw, &rec)
	var resumed []int
	for _, p := range rec.PIDs {
		if p > 1 && syscall.Kill(p, syscall.SIGCONT) == nil {
			resumed = append(resumed, p)
		}
	}
	_ = os.Remove(fbPath)
	if sock != "" {
		if stResp, err := Call(ctx, sock, Request{Op: "status"}); err == nil && stResp.Code == "ok" {
			_, _ = Call(ctx, sock, Request{Op: "release", Execution: stResp.State.Execution, Epoch: stResp.State.Epoch})
		}
	}
	return resumed, true
}

func findHostDaemonPIDs(ctx context.Context, execID string) []int {
	cctx, cancel := context.WithTimeout(ctx, 1500*time.Millisecond)
	defer cancel()
	out, err := exec.CommandContext(cctx, "pgrep", "-f", "execution[= ]+"+execID+"([[:space:]]|$)").Output()
	if err != nil {
		return nil
	}
	var pids []int
	for _, line := range strings.Split(strings.TrimSpace(string(out)), "\n") {
		if p, err := strconv.Atoi(strings.TrimSpace(line)); err == nil && p > 1 {
			pids = append(pids, p)
		}
	}
	return pids
}

