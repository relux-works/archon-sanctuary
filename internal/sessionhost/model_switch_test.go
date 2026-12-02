package sessionhost_test

import (
	"context"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/relux-works/haligward-sanctuary/internal/sessiondriver/fixtureadapters"
	"github.com/relux-works/haligward-sanctuary/internal/goal"
	"github.com/relux-works/haligward-sanctuary/internal/sessionhost"
)

func TestModelSwitchAndAutoRevertOnGoalStepAndQuiescent(t *testing.T) {
	cfg, _ := setup(t, fixtureadapters.JSON{}, false)
	h := openHost(t, cfg)

	origSel := h.Snapshot().Selection
	if origSel.Model == "" || origSel.Reasoning == "" {
		t.Fatalf("expected initial selection, got %+v", origSel)
	}

	// 1. Switch model/reasoning to fast/low with --revert-on goal_step
	st, err := h.SwitchModel(sessionhost.ModelSwitchControl{
		Model:         "gpt-5-codex-mini",
		Reasoning:     "low",
		RevertOnEvent: sessionhost.WakeEventGoalStep,
	})
	if err != nil {
		t.Fatalf("SwitchModel: %v", err)
	}
	if st.Selection.Model != "gpt-5-codex-mini" || st.Selection.Reasoning != "low" {
		t.Fatalf("expected updated selection, got %+v", st.Selection)
	}
	if st.SavedSelection == nil || st.SavedSelection.Model != origSel.Model || st.RevertOnEvent != sessionhost.WakeEventGoalStep {
		t.Fatalf("expected SavedSelection=%+v and RevertOnEvent=goal_step, got saved=%+v ev=%q", origSel, st.SavedSelection, st.RevertOnEvent)
	}

	// Verify selection.env was written for runner scripts
	envBytes, err := os.ReadFile(filepath.Join(cfg.StateDir, "selection.env"))
	if err != nil || !strings.Contains(string(envBytes), `ARCHON_REASONING="low"`) {
		t.Fatalf("expected selection.env with ARCHON_REASONING=\"low\", got %q err=%v", string(envBytes), err)
	}

	// 2. Configure a 2-step GoalChain where Step 1 passes immediately (check_cmd: "true")
	_, err = h.SetGoal(goal.Spec{
		Steps: []goal.GoalStep{
			{Objective: "Step 1 mechanical cleanup on low reasoning", CheckCmd: "true"},
			{Objective: "Step 2 deep architecture review on original high reasoning", CheckCmd: "false"},
		},
		GraceMs:   1,
		MaxNudges: 3,
	})
	if err != nil {
		t.Fatalf("SetGoal: %v", err)
	}

	// 3. StepGoal evaluates Step 1 -> advances to Step 2 (goal_step event!) -> auto-reverts Selection!
	_, gst, err := h.StepGoal(context.Background())
	if err != nil || gst.CurrentIndex != 1 {
		t.Fatalf("expected advance to step 2 (idx=1), got idx=%d err=%v", gst.CurrentIndex, err)
	}

	after := h.Snapshot()
	if after.Selection.Model != origSel.Model || after.Selection.Reasoning != origSel.Reasoning {
		t.Fatalf("expected auto-revert to %+v on goal_step, got %+v", origSel, after.Selection)
	}
	if after.SavedSelection != nil || after.RevertOnEvent != "" {
		t.Fatalf("expected SavedSelection cleared after revert, got saved=%+v ev=%q", after.SavedSelection, after.RevertOnEvent)
	}
	envBytesAfter, _ := os.ReadFile(filepath.Join(cfg.StateDir, "selection.env"))
	if !strings.Contains(string(envBytesAfter), `ARCHON_REASONING="`+origSel.Reasoning+`"`) {
		t.Fatalf("expected selection.env restored to %q, got %q", origSel.Reasoning, string(envBytesAfter))
	}
}
