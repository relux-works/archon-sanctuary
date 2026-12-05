package sessionhost_test

import (
	"context"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/relux-works/haligward-sanctuary/internal/sessiondriver/fixtureadapters"
	"github.com/relux-works/haligward-sanctuary/internal/goal"
	"github.com/relux-works/haligward-sanctuary/internal/sessionhost"
)

// Claim: home resolution follows env overrides, then existing directories, and
// a missing haligward home never hides an existing archon home.
func TestHaligwardDefaultHomeDirPrecedence(t *testing.T) {
	home := t.TempDir()
	t.Setenv("HOME", home)
	t.Setenv("HALIGWARD_SANCTUARY_HOME", "/x/haligward")
	t.Setenv("ARCHON_SANCTUARY_HOME", "/x/archon")
	t.Setenv("CURATOR_SESSION_HOST_HOME", "/x/curator")
	expect := func(want string) {
		t.Helper()
		if got := sessionhost.DefaultHomeDir(); got != want {
			t.Fatalf("DefaultHomeDir() = %q, want %q", got, want)
		}
	}
	expect("/x/haligward")
	t.Setenv("HALIGWARD_SANCTUARY_HOME", "  ")
	expect("/x/archon")
	t.Setenv("ARCHON_SANCTUARY_HOME", "")
	expect("/x/curator")
	t.Setenv("CURATOR_SESSION_HOST_HOME", "")

	fresh := filepath.Join(home, ".haligward", "sanctuary")
	archon := filepath.Join(home, ".archon", "sanctuary")
	curator := filepath.Join(home, ".curator", "session-host")
	expect(fresh)
	if _, err := os.Stat(fresh); !os.IsNotExist(err) {
		t.Fatalf("resolution must not create the home, stat err=%v", err)
	}
	if err := os.MkdirAll(curator, 0700); err != nil {
		t.Fatal(err)
	}
	expect(curator)
	if err := os.MkdirAll(archon, 0700); err != nil {
		t.Fatal(err)
	}
	expect(archon)
	if err := os.MkdirAll(fresh, 0700); err != nil {
		t.Fatal(err)
	}
	expect(fresh)
}

// Claim: FirstEnv returns the first non-blank value, trimmed, and "" if none.
func TestHaligwardFirstEnvPrecedence(t *testing.T) {
	keys := []string{sessionhost.ExecutionEnv, sessionhost.ArchonExecutionEnv, sessionhost.LegacyExecutionEnv}
	for _, key := range keys {
		t.Setenv(key, "")
	}
	if got := sessionhost.FirstEnv(keys...); got != "" {
		t.Fatalf("expected empty, got %q", got)
	}
	t.Setenv("CURATOR_SESSION_EXECUTION", "curator")
	if got := sessionhost.FirstEnv(keys...); got != "curator" {
		t.Fatalf("got %q", got)
	}
	t.Setenv("ARCHON_SESSION_EXECUTION", " archon ")
	if got := sessionhost.FirstEnv(keys...); got != "archon" {
		t.Fatalf("got %q", got)
	}
	t.Setenv("HALIGWARD_SESSION_EXECUTION", "haligward")
	if got := sessionhost.FirstEnv(keys...); got != "haligward" {
		t.Fatalf("got %q", got)
	}
}

// Claim: the rendered guide carries the new brand and commands, and no old
// command name.
func TestHaligwardGuideBranding(t *testing.T) {
	guide := sessionhost.RenderGuide(sessionhost.State{Execution: "demo", AccessMode: sessionhost.AccessLocal})
	for _, want := range []string{
		"# Haligward Sanctuary Session Host Operating Guide",
		"haligward-sanctuary wait --execution demo",
		"haligward-sanctuary goal set",
		"HALIGWARD_SESSION_SELF_TOKEN",
	} {
		if !strings.Contains(guide, want) {
			t.Fatalf("RenderGuide missing %q:\n%s", want, guide)
		}
	}
	for _, stale := range []string{"archon-sanctuary", "Archon Sanctuary"} {
		if strings.Contains(guide, stale) {
			t.Fatalf("RenderGuide still contains %q:\n%s", stale, guide)
		}
	}
}

// Claim: selection.env and wake hook commands expose identical values under the
// HALIGWARD and ARCHON prefixes.
func TestHaligwardSelectionAndWakeHookCompatVars(t *testing.T) {
	cfg, _ := setup(t, fixtureadapters.JSON{}, false)
	h := openHost(t, cfg)
	if _, err := h.SwitchModel(sessionhost.ModelSwitchControl{Vendor: "v1", Model: "m1", Reasoning: "low"}); err != nil {
		t.Fatalf("SwitchModel: %v", err)
	}
	selection, err := os.ReadFile(filepath.Join(cfg.StateDir, "selection.env"))
	if err != nil {
		t.Fatal(err)
	}
	for _, prefix := range []string{"HALIGWARD", "ARCHON"} {
		for _, want := range []string{`_VENDOR="v1"`, `_MODEL="m1"`, `_REASONING="low"`} {
			if !strings.Contains(string(selection), prefix+want+"\n") {
				t.Fatalf("selection.env missing %s%s: %q", prefix, want, selection)
			}
		}
	}

	marker := filepath.Join(t.TempDir(), "wake")
	var format, args []string
	for _, prefix := range []string{"HALIGWARD_WAKE_", "ARCHON_WAKE_"} {
		for _, name := range []string{"EXECUTION", "EPOCH", "EVENT", "GOAL_STATUS", "STEP", "MESSAGE"} {
			format = append(format, "%s\\0")
			args = append(args, `"$`+prefix+name+`"`)
		}
	}
	if _, err := h.AddWakeHook(sessionhost.WakeHook{
		ID:      "compat",
		Events:  []string{sessionhost.WakeEventQuiescent},
		Command: "printf '" + strings.Join(format, "") + "' " + strings.Join(args, " ") + " > '" + marker + "'",
	}); err != nil {
		t.Fatalf("AddWakeHook: %v", err)
	}
	// Startup quiescence is suppressed, so run one background work cycle first.
	h.AddBackgroundTask(1)
	if _, err := h.SetGoal(goal.Spec{Objective: "compat", GraceMs: 10}); err != nil {
		t.Fatalf("SetGoal: %v", err)
	}
	h.AddBackgroundTask(-1)
	time.Sleep(25 * time.Millisecond)
	if _, _, err := h.StepGoal(context.Background()); err != nil {
		t.Fatalf("StepGoal: %v", err)
	}
	raw, err := os.ReadFile(marker)
	if err != nil {
		t.Fatal(err)
	}
	values := strings.Split(strings.TrimSuffix(string(raw), "\x00"), "\x00")
	if len(values) != 12 {
		t.Fatalf("expected 12 wake values, got %q", values)
	}
	for i := range 6 {
		if values[i] == "" || values[i] != values[i+6] {
			t.Fatalf("wake var %d differs or is empty: %q", i, values)
		}
	}
	if values[0] != cfg.Execution || values[2] != sessionhost.WakeEventQuiescent {
		t.Fatalf("unexpected execution/event: %q", values)
	}
}
