package sessionhost_test

import (
	"context"
	"os/exec"
	"testing"
	"time"

	"github.com/relux-works/haligward-sanctuary/internal/sessiondriver/fixtureadapters"
	"github.com/relux-works/haligward-sanctuary/internal/goal"
	"github.com/relux-works/haligward-sanctuary/internal/sessionhost"
)

// TestFreezeAndUnfreezeSuspendsProcessAndQueuesEvents proves that Freeze sends SIGSTOP
// to the supervised runner process tree, holds the delivery fence, suspends GoalChain,
// WakeHooks, Reminders, and interactive queue flushing while queuing incoming prompts,
// and Unfreeze sends SIGCONT, restores the fence, and flushes queued interactive messages.
func TestFreezeAndUnfreezeSuspendsProcessAndQueuesEvents(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()

	sleepCmd := exec.CommandContext(ctx, "sleep", "30")
	if err := sleepCmd.Start(); err != nil {
		t.Fatalf("start sleep child: %v", err)
	}
	defer func() {
		_ = sleepCmd.Process.Kill()
		_ = sleepCmd.Wait()
	}()

	ft := &stubInteractiveTmux{pane: "Ready\n───\n> \n───\n"}
	cfg, _ := setup(t, fixtureadapters.JSON{}, false)
	cfg.Mode = sessionhost.ModeInteractive
	cfg.TmuxSession = "worker-1-tmux"
	cfg.Tmux = ft
	h, err := sessionhost.Open(cfg)
	if err != nil {
		t.Fatalf("open host: %v", err)
	}
	defer h.Close()

	h.SetRunnerPID(sleepCmd.Process.Pid)

	if _, err := h.SetGoal(goal.Spec{
		Objective: "Step 1",
		CheckCmd:  "false",
		GraceMs:   10,
	}); err != nil {
		t.Fatalf("set goal: %v", err)
	}
	now := time.Now().UTC()
	if _, err := h.AddReminder(sessionhost.Reminder{
		ID:           "rem-1",
		Prompt:       "periodic check",
		EverySeconds: 60,
		NextFireAt:   now.Add(-time.Second).Format(time.RFC3339),
	}, now); err != nil {
		t.Fatalf("add reminder: %v", err)
	}

	pids, err := h.Freeze(ctx, "vpn_switch")
	if err != nil {
		t.Fatalf("freeze: %v", err)
	}
	if len(pids) == 0 {
		t.Fatalf("expected frozen PIDs to include child PID %d", sleepCmd.Process.Pid)
	}
	st := h.Snapshot()
	if !st.Frozen || st.FreezeReason != "vpn_switch" || st.Fence != "held" {
		t.Fatalf("unexpected frozen state: %+v", st)
	}

	// While frozen, StepGoal and StepReminders must not fire or nudge.
	nudged, _, err := h.StepGoal(ctx)
	if err != nil || nudged {
		t.Fatalf("expected StepGoal to be no-op while frozen, got nudged=%v err=%v", nudged, err)
	}
	if fired := h.StepReminders(ctx, now.Add(time.Minute), ""); fired != 0 {
		t.Fatalf("expected StepReminders to be no-op while frozen, got %d", fired)
	}

	// EnqueueInteractive while frozen must queue the item without flushing to tmux.
	flushed, err := h.EnqueueInteractive(ctx, "wake", "wake message while frozen")
	if err != nil || flushed {
		t.Fatalf("expected EnqueueInteractive to queue without flushing while frozen, got flushed=%v err=%v", flushed, err)
	}
	if len(ft.sent) != 0 {
		t.Fatalf("expected 0 tmux SendKeys while frozen, got %v", ft.sent)
	}
	if len(h.Snapshot().PendingInteractive) != 1 {
		t.Fatalf("expected 1 PendingInteractive item while frozen")
	}

	// Unfreeze must resume the process tree, restore the fence, and flush the queued message.
	resumed, err := h.Unfreeze(ctx)
	if err != nil || len(resumed) == 0 {
		t.Fatalf("unfreeze failed: resumed=%v err=%v", resumed, err)
	}
	st = h.Snapshot()
	if st.Frozen || st.Fence != "open" || len(st.PendingInteractive) != 0 {
		t.Fatalf("expected unfrozen state with open fence and flushed queue, got %+v", st)
	}
	if len(ft.sent) != 1 {
		t.Fatalf("expected queued interactive message to flush on unfreeze, got %v", ft.sent)
	}
}
