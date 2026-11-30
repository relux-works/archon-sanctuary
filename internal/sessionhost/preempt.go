package sessionhost

import (
	"context"
	"os"
	"slices"
	"syscall"
	"time"

	"github.com/relux-works/haligward-sanctuary/internal/goal"
	"github.com/relux-works/haligward-sanctuary/internal/runner"
)

// PreemptHeadlessTurn interrupts runaway descendant processes of the supervised
// runner (e.g. a stalled headless turn subprocess) via bounded SIGINT -> SIGTERM
// -> SIGKILL escalation WITHOUT signalling the runner loop PID itself, so the
// supervised session stays alive and immediately picks up the urgent notice.
func (h *Host) PreemptHeadlessTurn(ctx context.Context) []int {
	h.mu.Lock()
	if h.ctx.Err() != nil || h.err != nil || h.state.Frozen {
		h.mu.Unlock()
		return nil
	}
	pid := h.runnerPID
	if pid == 0 {
		pid = h.state.RunnerPID
	}
	execID := h.state.Execution
	rSock := h.cfg.Socket
	h.mu.Unlock()

	if pid == 0 && rSock != "" {
		rctx, cancel := context.WithTimeout(ctx, 500*time.Millisecond)
		if rc, err := runner.Dial(rctx, rSock); err == nil {
			if rstat, err := rc.Call(rctx, runner.Request{Op: "status", Execution: execID}); err == nil && rstat.PID > 0 {
				pid = rstat.PID
				h.SetRunnerPID(pid)
			}
			_ = rc.Close()
		}
		cancel()
	}
	if pid <= 1 {
		return nil
	}

	selfPID := os.Getpid()
	rawDesc := goal.ListDescendantPIDs(pid)
	var targets []int
	for _, p := range rawDesc {
		if p <= 1 || p == selfPID || p == pid || slices.Contains(targets, p) {
			continue
		}
		targets = append(targets, p)
	}
	if len(targets) == 0 {
		return nil
	}

	// Signal deepest descendants first when interrupting a process subtree.
	slices.Reverse(targets)
	var signaled []int
	for _, p := range targets {
		if syscall.Kill(p, syscall.SIGINT) == nil {
			signaled = append(signaled, p)
		}
	}
	if len(signaled) == 0 {
		return nil
	}

	if waitPIDsExited(ctx, signaled, 400*time.Millisecond) {
		return signaled
	}
	for _, p := range signaled {
		if pidAlive(p) {
			_ = syscall.Kill(p, syscall.SIGTERM)
		}
	}
	if waitPIDsExited(ctx, signaled, 400*time.Millisecond) {
		return signaled
	}
	for _, p := range signaled {
		if pidAlive(p) {
			_ = syscall.Kill(p, syscall.SIGKILL)
		}
	}
	_ = waitPIDsExited(ctx, signaled, 200*time.Millisecond)
	return signaled
}

func pidAlive(pid int) bool {
	if pid <= 1 {
		return false
	}
	err := syscall.Kill(pid, 0)
	return err == nil || err == syscall.EPERM
}

func waitPIDsExited(ctx context.Context, pids []int, budget time.Duration) bool {
	deadline := time.Now().Add(budget)
	for {
		anyAlive := false
		for _, p := range pids {
			if pidAlive(p) {
				anyAlive = true
				break
			}
		}
		if !anyAlive {
			return true
		}
		if time.Now().After(deadline) {
			return false
		}
		select {
		case <-ctx.Done():
			return false
		case <-time.After(20 * time.Millisecond):
		}
	}
}
