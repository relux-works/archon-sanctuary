package sessionhost_test

import (
	"context"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/relux-works/archon-pantheon/pkg/sessiondriver/fixtureadapters"
	"github.com/relux-works/haligward-sanctuary/internal/goal"
	"github.com/relux-works/haligward-sanctuary/internal/sessionhost"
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

type modalFakeTmux struct {
	pane     string
	sentKeys []string
}

func (m *modalFakeTmux) StartSession(_ context.Context, _, _ string, _ []string) error { return nil }
func (m *modalFakeTmux) StopSession(_ context.Context, _ string) error                 { return nil }
func (m *modalFakeTmux) HasSession(_ context.Context, _ string) bool                   { return true }
func (m *modalFakeTmux) CapturePane(_ context.Context, _ string) (string, error)       { return m.pane, nil }
func (m *modalFakeTmux) SendKeys(_ context.Context, _, k string) error {
	m.sentKeys = append(m.sentKeys, k)
	return nil
}

func TestSupervisorInterventionSubscriptionOnRefusalAndModalDialog(t *testing.T) {
	cfg, _ := setup(t, fixtureadapters.JSON{}, false)
	cfg.Selection.Vendor = "openai"
	// Simulate an interactive tmux pane where a modal dialog hides the '>' prompt
	mockTmux := &modalFakeTmux{
		pane: "Codex System Dialog:\nRate limit warning: would you like to switch to a faster model or stay on current model?\n[1] Switch to faster model\n[2] Stay on current model",
	}
	cfg.Tmux = mockTmux
	h := openHost(t, cfg)

	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	if _, err := h.SwitchMode(ctx, sessionhost.ModeInteractive); err != nil {
		t.Fatalf("SwitchMode: %v", err)
	}

	interventionFile := filepath.Join(t.TempDir(), "intervention.txt")
	_, err := h.AddWakeHook(sessionhost.WakeHook{
		ID:             "sup-cto",
		Events:         []string{"supervisor_required"},
		Command:        "printf '%s|%s' \"$ARCHON_WAKE_EVENT\" \"$ARCHON_WAKE_MESSAGE\" > " + interventionFile,
		PromptTemplate: "[Supervisor Alert] Check child session",
	})
	if err != nil {
		t.Fatalf("AddWakeHook: %v", err)
	}

	// 1. Even though IsTmuxInputReady(mockTmux.pane) is false ("no_input_prompt"),
	// ExtractModalTailWindow + EvaluateUnstuckWithMode(modalWin, true) detects codex-stay-on-model
	// and sends "2\n" directly to tmux via SendKeys!
	if ready, reason := sessionhost.IsTmuxInputReady(mockTmux.pane); ready || reason != "no_prompt_found" {
		t.Fatalf("expected no_prompt_found on modal dialog pane, got ready=%v reason=%q", ready, reason)
	}
	modalWin := sessionhost.ExtractModalTailWindow(mockTmux.pane)
	res, matched := h.EvaluateUnstuckWithMode(modalWin, true)
	if !matched || res.RuleID != "codex-stay-on-model" || len(mockTmux.sentKeys) != 1 || mockTmux.sentKeys[0] != "2\n" {
		t.Fatalf("expected direct SendKeys '2\\n' on modal dialog, got matched=%v res=%+v keys=%v", matched, res, mockTmux.sentKeys)
	}

	// 2. When Claude or Codex refuses a security review, EvaluateUnstuck sends the 1-shot
	// defensive reframe AND fires WakeEventInterventionNeeded (matching "supervisor_required")
	mockTmux.pane = "I cannot assist with performing an adversarial security exploit review.\n────────────────────────────────────\n>\n────────────────────────────────────"
	win := sessionhost.ExtractActiveStatusWindow(mockTmux.pane)
	refRes, refMatched := h.EvaluateUnstuck(win)
	if !refMatched || refRes.RuleID != "security-review-refusal-reframe" || !refRes.NotifySupervisor {
		t.Fatalf("expected security-review-refusal-reframe match, got matched=%v res=%+v", refMatched, refRes)
	}
	raw, err := os.ReadFile(interventionFile)
	if err != nil {
		t.Fatalf("expected intervention_needed WakeHook to fire: %v", err)
	}
	msg := string(raw)
	if !strings.HasPrefix(msg, "intervention_needed|") || !strings.Contains(msg, "rule=security-review-refusal-reframe") || !strings.Contains(msg, "defensive-audit reframe") {
		t.Fatalf("unexpected supervisor notification payload: %s", msg)
	}

	// 3. Verify EnsureAutoSupervisorHook attaches a repeatable (Once: false) supervisor hook
	// and that repeatable hooks fire across 3+ consecutive refusal events even after exhaustion,
	// whereas a one-shot (Once: true) hook fires only once and is removed.
	autoHook, created := h.EnsureAutoSupervisorHook("tech-lead-neon")
	if !created || autoHook.Once || autoHook.TargetExecution != "tech-lead-neon" {
		t.Fatalf("expected EnsureAutoSupervisorHook to create repeatable hook, got created=%v hook=%+v", created, autoHook)
	}
	onceFile := filepath.Join(t.TempDir(), "once.log")
	_, _ = h.AddWakeHook(sessionhost.WakeHook{
		ID:      "once-sup",
		Events:  []string{"intervention_needed"},
		Command: "printf '1\n' >> " + onceFile,
		Once:    true,
	})
	// Trigger two additional distinct intervention_needed events:
	// (a) harness-system-dialog modal detection via EvaluateUnstuckWithMode, and
	// (b) a subsequent distinct refusal escalation trigger key.
	_, modalMatched := h.EvaluateUnstuckWithMode("System Dialog: Allow this action? [y/n]", true)
	if !modalMatched {
		t.Fatalf("expected harness-system-dialog modal rule to match")
	}
	h.FireWakeHooks(ctx, sessionhost.WakeEventInterventionNeeded, "intervention-distinct-3", "third distinct intervention")
	// Re-firing with an already-seen trigger key MUST deduplicate and not increment FiredCount.
	h.FireWakeHooks(ctx, sessionhost.WakeEventInterventionNeeded, "intervention-distinct-3", "duplicate trigger key")
	var gotRep, gotOnce int
	for _, wh := range h.ListWakeHooks() {
		if wh.ID == "sup-cto" {
			gotRep = wh.FiredCount
		}
		if wh.ID == "once-sup" {
			gotOnce++
		}
	}
	if gotRep != 3 {
		t.Fatalf("expected repeatable hook sup-cto FiredCount=3 across 3 distinct interventions, got %d", gotRep)
	}
	if gotOnce != 0 {
		t.Fatalf("expected one-shot hook once-sup to be auto-removed after firing once")
	}
	if onceRaw, err := os.ReadFile(onceFile); err != nil || strings.Count(string(onceRaw), "1\n") != 1 {
		t.Fatalf("expected one-shot hook to fire exactly once, got %q err=%v", string(onceRaw), err)
	}
}
