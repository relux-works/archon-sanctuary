package sessionhost_test

import (
	"context"
	"os"
	"path/filepath"
	"testing"
	"time"

	"github.com/relux-works/archon-pantheon/pkg/sessiondriver/fixtureadapters"
	"github.com/relux-works/archon-sanctuary/internal/goal"
	"github.com/relux-works/archon-sanctuary/internal/sessionhost"
)

func TestQuiescenceWakeHooksAndFeatureToggle(t *testing.T) {
	cfg, _ := setup(t, fixtureadapters.JSON{}, false)
	markerFile := filepath.Join(t.TempDir(), "woke.txt")
	h := openHost(t, cfg)

	// 1. Register a WakeHook that fires on quiescent and writes ARCHON_WAKE_EXECUTION to markerFile
	wh, err := h.AddWakeHook(sessionhost.WakeHook{
		ID:      "notify-supervisor",
		Events:  []string{sessionhost.WakeEventQuiescent, sessionhost.WakeEventGoalCompleted},
		Command: "printf '%s:%s' \"$ARCHON_WAKE_EXECUTION\" \"$ARCHON_WAKE_EVENT\" > " + markerFile,
	})
	if err != nil || wh.ID != "notify-supervisor" {
		t.Fatalf("AddWakeHook: %+v err=%v", wh, err)
	}

	// 2. While background child work is active (simulating spawned subagents), StepGoal MUST NOT fire WakeHook or nudge!
	h.AddBackgroundTask(2)
	_, err = h.SetGoal(goal.Spec{
		Objective: "Coordinate subagents",
		GraceMs:   10,
	})
	if err != nil {
		t.Fatalf("SetGoal: %v", err)
	}
	time.Sleep(25 * time.Millisecond)
	nudged, st, err := h.StepGoal(context.Background())
	if err != nil || nudged || st.ActiveBackgroundWork != 2 {
		t.Fatalf("expected no nudge while 2 subagents active: nudged=%v st=%+v err=%v", nudged, st, err)
	}
	if _, err := os.Stat(markerFile); err == nil {
		t.Fatalf("expected WakeHook NOT to fire while subagents are still running")
	}

	// 3. Subagents finish (BackgroundWork -> 0) -> session reaches true quiescence -> WakeHook fires!
	h.AddBackgroundTask(-2)
	time.Sleep(25 * time.Millisecond)
	_, _, err = h.StepGoal(context.Background())
	if err != nil {
		t.Fatalf("StepGoal after quiescence: %v", err)
	}
	raw, err := os.ReadFile(markerFile)
	if err != nil || string(raw) != cfg.Execution+":quiescent" {
		t.Fatalf("expected WakeHook marker '%s:quiescent', got %q err=%v", cfg.Execution, string(raw), err)
	}

	// 4. Feature toggle: when WakeHooks=false, AddWakeHook refuses with wake_hooks_disabled
	cfg2, _ := setup(t, fixtureadapters.JSON{}, false)
	f := sessionhost.DefaultFeaturesForAccess(sessionhost.AccessLocal)
	f.WakeHooks = false
	cfg2.Features = &f
	h2 := openHost(t, cfg2)
	if _, err := h2.AddWakeHook(sessionhost.WakeHook{ID: "blocked", Command: "true"}); err == nil {
		t.Fatalf("expected wake_hooks_disabled when feature toggle is off")
	}
}
