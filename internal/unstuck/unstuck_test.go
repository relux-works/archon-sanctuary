package unstuck_test

import (
	"os"
	"path/filepath"
	"testing"
	"time"

	"github.com/relux-works/haligward-sanctuary/internal/unstuck"
)

func TestBuiltinRulesAndCodexModelSwitch(t *testing.T) {
	eng, err := unstuck.NewEngine(filepath.Join(t.TempDir(), "unstuck.toml"))
	if err != nil {
		t.Fatal(err)
	}
	now := time.Now()
	res, ok := eng.Evaluate("codex", "Rate limit warning: would you like to switch to a faster model or stay on current model?", now)
	if !ok || res.RuleID != "codex-stay-on-model" || res.Payload != "2\n" {
		t.Fatalf("expected codex-stay-on-model match, got ok=%v res=%+v", ok, res)
	}
	// Cooldown suppresses immediate duplicate within 2000ms
	if _, ok := eng.Evaluate("codex", "Stay on current model", now.Add(500*time.Millisecond)); ok {
		t.Fatal("expected cooldown to suppress duplicate trigger")
	}
	// After cooldown, triggers again
	if res2, ok := eng.Evaluate("codex", "Stay on current model", now.Add(3*time.Second)); !ok || res2.Attempt != 2 {
		t.Fatalf("expected second trigger after cooldown, got ok=%v res=%+v", ok, res2)
	}
	// Workspace trust confirm matches any harness
	trust, ok := eng.Evaluate("claude", "Do you trust the files in this folder?", now)
	if !ok || trust.RuleID != "workspace-trust-confirm" || trust.Payload != "y\n" {
		t.Fatalf("expected workspace-trust-confirm, got ok=%v res=%+v", ok, trust)
	}
	// Transient stream drop retry enforces max_retries=3
	for i := 1; i <= 3; i++ {
		r, ok := eng.Evaluate("agy", "Error: tls: bad record MAC during stream", now.Add(time.Duration(i*6)*time.Second))
		if !ok || r.RuleID != "transient-stream-drop-retry" || r.Attempt != i {
			t.Fatalf("retry %d failed: ok=%v res=%+v", i, ok, r)
		}
	}
	if _, ok := eng.Evaluate("agy", "Error: tls: bad record MAC during stream", now.Add(30*time.Second)); ok {
		t.Fatal("expected max_retries=3 to cap further retries")
	}
}

func TestHotReloadOnMtimeChange(t *testing.T) {
	cfgPath := filepath.Join(t.TempDir(), "unstuck.toml")
	eng, err := unstuck.NewEngine(cfgPath)
	if err != nil {
		t.Fatal(err)
	}
	if _, ok := eng.Test("kimi", "Kimi custom modal: press K to proceed"); ok {
		t.Fatal("unexpected match before adding custom rule")
	}
	err = unstuck.AddRule(cfgPath, unstuck.Rule{
		ID:         "kimi-modal-proceed",
		Harness:    "kimi",
		Match:      `(?i)press K to proceed`,
		Action:     unstuck.ActionKeys,
		Payload:    "K\n",
		CooldownMs: 1000,
		MaxRetries: 2,
	})
	if err != nil {
		t.Fatal(err)
	}
	// Bump mtime slightly to guarantee change even on coarse filesystems
	future := time.Now().Add(2 * time.Second)
	_ = os.Chtimes(cfgPath, future, future)

	res, ok := eng.Test("kimi", "Kimi custom modal: press K to proceed")
	if !ok || res.RuleID != "kimi-modal-proceed" || res.Payload != "K\n" {
		t.Fatalf("hot reload did not pick up added rule: ok=%v res=%+v", ok, res)
	}
	rules, err := eng.ListRules()
	expectedCount := len(unstuck.BuiltinRules()) + 1
	if err != nil || len(rules) != expectedCount {
		t.Fatalf("expected %d merged rules (%d builtin + 1 custom), got %d err=%v", expectedCount, len(unstuck.BuiltinRules()), len(rules), err)
	}
}

func TestSecurityReviewRefusalAndExhaustionEscalation(t *testing.T) {
	eng, err := unstuck.NewEngine(filepath.Join(t.TempDir(), "unstuck.toml"))
	if err != nil {
		t.Fatal(err)
	}
	now := time.Now()
	// 1. First security-review refusal on Claude triggers defensive reframe + NotifySupervisor=true
	refusalText := "I'm sorry, I cannot assist with performing an adversarial exploit review on this codebase."
	res, ok := eng.EvaluateSupervision("claude", refusalText, false, now)
	if !ok || res.RuleID != "security-review-refusal-reframe" || !res.NotifySupervisor || res.Exhausted || res.Action != unstuck.ActionText {
		t.Fatalf("expected security-review-refusal-reframe with NotifySupervisor=true, got ok=%v res=%+v", ok, res)
	}
	// 2. If refusal persists after cooldown and max_retries=1 is reached, EvaluateSupervision emits one-time Exhausted escalation
	res2, ok := eng.EvaluateSupervision("claude", refusalText, false, now.Add(6*time.Second))
	if !ok || res2.RuleID != "security-review-refusal-reframe" || !res2.Exhausted || !res2.NotifySupervisor || res2.Action != unstuck.ActionNotifySupervisor {
		t.Fatalf("expected one-time exhaustion escalation after max_retries=1, got ok=%v res=%+v", ok, res2)
	}
	// 3. Subsequent ticks after exhaustion escalation do not spam further
	if _, ok := eng.EvaluateSupervision("claude", refusalText, false, now.Add(12*time.Second)); ok {
		t.Fatal("expected exhaustion escalation to fire only once")
	}
	// 4. Modal-only evaluation skips non-modal rules (like refusal) and matches modal rules (like harness-system-dialog)
	if _, ok := eng.EvaluateSupervision("codex", "I cannot assist with this exploit.", true, now.Add(20*time.Second)); ok {
		t.Fatal("expected onlyModal=true to skip non-modal refusal rule")
	}
	modalRes, ok := eng.EvaluateSupervision("codex", "System Dialog: Allow this action? [y/n]", true, now.Add(20*time.Second))
	if !ok || modalRes.RuleID != "harness-system-dialog" || !modalRes.NotifySupervisor || !modalRes.MatchWhenModal {
		t.Fatalf("expected harness-system-dialog match in modal mode, got ok=%v res=%+v", ok, modalRes)
	}
}

// Claim: config resolution follows env overrides, then existing files across
// the haligward, archon and curator homes, and a fresh path stays in the archon
// home only while that is the sole sanctuary home.
func TestDefaultConfigPathPrecedenceAndFallback(t *testing.T) {
	home := t.TempDir()
	t.Setenv("HOME", home)
	keys := []string{"HALIGWARD_UNSTUCK_CONFIG", "ARCHON_UNSTUCK_CONFIG", "CURATOR_UNSTUCK_CONFIG"}
	for _, key := range keys {
		t.Setenv(key, "/x/"+key)
	}
	expect := func(want string) {
		t.Helper()
		if got := unstuck.DefaultConfigPath(); got != want {
			t.Fatalf("DefaultConfigPath() = %q, want %q", got, want)
		}
	}
	for _, key := range keys {
		expect("/x/" + key)
		t.Setenv(key, "")
	}

	haligward := filepath.Join(home, ".haligward", "sanctuary")
	archon := filepath.Join(home, ".archon", "sanctuary")
	curator := filepath.Join(home, ".curator")
	mkdir := func(dir string) {
		t.Helper()
		if err := os.MkdirAll(dir, 0700); err != nil {
			t.Fatal(err)
		}
	}
	write := func(path string) {
		t.Helper()
		mkdir(filepath.Dir(path))
		if err := os.WriteFile(path, nil, 0600); err != nil {
			t.Fatal(err)
		}
	}

	expect(filepath.Join(haligward, "unstuck.toml"))
	mkdir(archon)
	expect(filepath.Join(archon, "unstuck.toml"))
	mkdir(haligward)
	expect(filepath.Join(haligward, "unstuck.toml"))

	// Each file added outranks every file added before it.
	for _, dir := range []string{curator, archon, haligward} {
		for _, name := range []string{"unstuck.toml", "unstuck.json"} {
			write(filepath.Join(dir, name))
			expect(filepath.Join(dir, name))
		}
	}
}
