package unstuck_test

import (
	"os"
	"path/filepath"
	"testing"
	"time"

	"github.com/relux-works/curator-session-host/internal/unstuck"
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
	if err != nil || len(rules) != 4 {
		t.Fatalf("expected 4 merged rules (3 builtin + 1 custom), got %d err=%v", len(rules), err)
	}
}
