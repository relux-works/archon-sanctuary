package goal_test

import (
	"context"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/relux-works/curator-session-host/internal/goal"
)

func TestTrueQuiescenceSuppressesNudgeWhileBackgroundChildAlive(t *testing.T) {
	ctrl := goal.NewController()
	marker := filepath.Join(t.TempDir(), "done.ok")
	_, err := ctrl.Set(goal.Spec{
		ID:        "g1",
		Objective: "Finish tests and create marker file",
		CheckCmd:  "test -f " + marker,
		GraceMs:   100,
		MaxNudges: 3,
	})
	if err != nil {
		t.Fatal(err)
	}

	parent := exec.Command("/bin/sh", "-c", "sleep 2 & wait")
	if err := parent.Start(); err != nil {
		t.Fatal(err)
	}
	defer func() {
		_ = parent.Process.Kill()
		_ = parent.Wait()
	}()

	deadline := time.Now().Add(2 * time.Second)
	for time.Now().Before(deadline) {
		if goal.CountDescendantProcesses(parent.Process.Pid) > 0 {
			break
		}
		time.Sleep(10 * time.Millisecond)
	}
	if got := goal.CountDescendantProcesses(parent.Process.Pid); got == 0 {
		t.Fatal("expected descendant child process under parent PID")
	}

	now := time.Now()
	_, nudged, _ := ctrl.Step(context.Background(), goal.Observation{
		InputIdle: true,
		RunnerPID: parent.Process.Pid,
		Now:       now,
	})
	if nudged {
		t.Fatal("goal nudged while background child process was alive")
	}
	_, nudged, st := ctrl.Step(context.Background(), goal.Observation{
		InputIdle: true,
		RunnerPID: parent.Process.Pid,
		Now:       now.Add(500 * time.Millisecond),
	})
	if nudged || st.ActiveBackgroundWork == 0 || !strings.HasPrefix(st.LastReason, "background_work_active") {
		t.Fatalf("expected suppression due to background child process, got nudged=%v st=%+v", nudged, st)
	}

	ctrl.SetProcessCounter(func(int) int { return 0 })
	t0 := now.Add(time.Second)
	if _, nudged, _ := ctrl.Step(context.Background(), goal.Observation{InputIdle: true, RunnerPID: parent.Process.Pid, Now: t0}); nudged {
		t.Fatal("nudged before grace period elapsed")
	}
	prompt, nudged, st := ctrl.Step(context.Background(), goal.Observation{InputIdle: true, RunnerPID: parent.Process.Pid, Now: t0.Add(200 * time.Millisecond)})
	if !nudged || st.NudgesSent != 1 || !strings.Contains(prompt, "Finish tests and create marker file") {
		t.Fatalf("expected nudge on true quiescence, got nudged=%v prompt=%q st=%+v", nudged, prompt, st)
	}

	if err := os.WriteFile(marker, []byte("ok"), 0600); err != nil {
		t.Fatal(err)
	}
	_, nudged, st = ctrl.Step(context.Background(), goal.Observation{InputIdle: true, RunnerPID: parent.Process.Pid, Now: t0.Add(time.Second)})
	if nudged || st.State != goal.StatusSatisfied || !st.PredicateSatisfied || !st.Completed {
		t.Fatalf("expected goal satisfied without waking LLM, got nudged=%v st=%+v", nudged, st)
	}
}

func TestGoalChainSequentialAdvancementOnQuiescence(t *testing.T) {
	ctrl := goal.NewController()
	ctrl.SetProcessCounter(func(int) int { return 0 })
	dir := t.TempDir()
	step1File := filepath.Join(dir, "step1.done")
	step2File := filepath.Join(dir, "step2.done")

	st, err := ctrl.Set(goal.Spec{
		ID:      "chain-1",
		GraceMs: 50,
		Steps: []goal.GoalStep{
			{ID: "s1", Objective: "Write design doc", CheckCmd: "test -f " + step1File},
			{ID: "s2", Objective: "Implement and pass tests", CheckCmd: "test -f " + step2File},
		},
	})
	if err != nil || len(st.Steps) != 2 || st.CurrentIndex != 0 {
		t.Fatalf("unexpected initial chain status: %+v err=%v", st, err)
	}

	now := time.Now()
	// Step 1 satisfied while busy -> must wait for True Quiescence before advancing to Step 2
	if err := os.WriteFile(step1File, []byte("ok"), 0600); err != nil {
		t.Fatal(err)
	}
	_, nudged, st := ctrl.Step(context.Background(), goal.Observation{InputIdle: false, Now: now})
	if nudged || st.CurrentIndex != 0 {
		t.Fatalf("advanced while input was busy: nudged=%v st=%+v", nudged, st)
	}

	// Now reaches True Quiescence -> automatically advances to CurrentIndex=1 and nudges Step 2!
	prompt, nudged, st := ctrl.Step(context.Background(), goal.Observation{InputIdle: true, Now: now.Add(100 * time.Millisecond)})
	if !nudged || st.CurrentIndex != 1 || !strings.Contains(prompt, "Implement and pass tests") {
		t.Fatalf("expected auto-advance to step 2 on quiescence, got nudged=%v prompt=%q st=%+v", nudged, prompt, st)
	}

	// Satisfy step 2 -> entire chain completes without extra LLM wake!
	if err := os.WriteFile(step2File, []byte("ok"), 0600); err != nil {
		t.Fatal(err)
	}
	_, nudged, st = ctrl.Step(context.Background(), goal.Observation{InputIdle: true, Now: now.Add(200 * time.Millisecond)})
	if nudged || st.State != goal.StatusSatisfied || !st.Completed {
		t.Fatalf("expected chain completed without nudge, got nudged=%v st=%+v", nudged, st)
	}
}
