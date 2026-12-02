package sessionhost_test

import (
	"context"
	"crypto/ed25519"
	"crypto/rand"
	"net"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/relux-works/haligward-sanctuary/internal/sessiondriver/fixtureadapters"
	"github.com/relux-works/haligward-sanctuary/internal/goal"
	"github.com/relux-works/haligward-sanctuary/internal/sessionhost"
)

type fakeTmux struct {
	startedCmd []string
	stopped    bool
	sentKeys   []string
}

func (f *fakeTmux) StartSession(_ context.Context, _, _ string, cmd []string) error {
	f.startedCmd = append([]string(nil), cmd...)
	return nil
}
func (f *fakeTmux) StopSession(_ context.Context, _ string) error {
	f.stopped = true
	return nil
}
func (f *fakeTmux) HasSession(_ context.Context, _ string) bool        { return len(f.startedCmd) > 0 && !f.stopped }
func (f *fakeTmux) CapturePane(_ context.Context, _ string) (string, error) { return "", nil }
func (f *fakeTmux) SendKeys(_ context.Context, _, k string) error {
	f.sentKeys = append(f.sentKeys, k)
	return nil
}

func TestRealMultiLinePromptSubmissionAndSwitchMode(t *testing.T) {
	cfg, _ := setup(t, fixtureadapters.JSON{}, false)
	mockTmux := &fakeTmux{}
	cfg.Tmux = mockTmux
	h := openHost(t, cfg)

	longPrompt := "Please implement the hot-reloadable Auto-Unstuck engine:\n1. Support ~/.curator/unstuck.toml\n2. Support Quiescence-Aware GoalChains\n" + strings.Repeat("detail ", 30)
	rec, err := h.Enqueue(sessionhost.Notice{
		ID:     "prompt-1",
		Prompt: longPrompt,
	})
	if err != nil || rec.Notice.Prompt != longPrompt {
		t.Fatalf("multi-line arbitrary prompt rejected: rec=%+v err=%v", rec, err)
	}
	await(t, h, "prompt-1", "applied")

	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	stInteractive, err := h.SwitchMode(ctx, sessionhost.ModeInteractive)
	if err != nil || stInteractive.Mode != sessionhost.ModeInteractive || stInteractive.NativeSession == "" {
		t.Fatalf("SwitchMode to interactive failed: st=%+v err=%v", stInteractive, err)
	}
	if len(mockTmux.startedCmd) < 2 || mockTmux.startedCmd[len(mockTmux.startedCmd)-1] != stInteractive.NativeSession {
		t.Fatalf("expected tmux resume command with NativeSession %q, got %v", stInteractive.NativeSession, mockTmux.startedCmd)
	}

	// Auto-Unstuck in interactive mode sends keys to tmux and records event
	res, matched := h.EvaluateUnstuck("Do you trust the files in this folder?")
	if !matched || res.RuleID != "workspace-trust-confirm" || len(mockTmux.sentKeys) != 1 {
		t.Fatalf("expected workspace-trust-confirm unstuck action in tmux, got matched=%v res=%+v keys=%v", matched, res, mockTmux.sentKeys)
	}

	stHeadless, err := h.SwitchMode(ctx, sessionhost.ModeHeadless)
	if err != nil || stHeadless.Mode != sessionhost.ModeHeadless || stHeadless.NativeSession != stInteractive.NativeSession || !mockTmux.stopped {
		t.Fatalf("SwitchMode back to headless failed: st=%+v err=%v", stHeadless, err)
	}
}

func TestLockedAccessModeAndSelfTokenGoals(t *testing.T) {
	cfg, _ := setup(t, fixtureadapters.JSON{}, false)
	cfg.AccessMode = sessionhost.AccessLocked
	h := openHost(t, cfg)

	// External prompt, mode switch, and external goal mutation MUST be refused in locked mode
	if _, err := h.Enqueue(sessionhost.Notice{ID: "ext-1", Prompt: "intrude"}); err != sessionhost.ErrAccessLocked {
		t.Fatalf("expected ErrAccessLocked on external Enqueue, got %v", err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), time.Second)
	defer cancel()
	if _, err := h.SwitchMode(ctx, sessionhost.ModeInteractive); err != sessionhost.ErrAccessLocked {
		t.Fatalf("expected ErrAccessLocked on SwitchMode, got %v", err)
	}
	if _, err := h.SetGoalWithAuth(goal.Spec{Objective: "external goal"}, false); err != sessionhost.ErrAccessLocked {
		t.Fatalf("expected ErrAccessLocked on external SetGoal, got %v", err)
	}

	// Agent inside session using valid SelfToken CAN create and advance its own GoalChain!
	if !h.VerifySelfToken(h.SelfToken()) {
		t.Fatal("expected SelfToken verification to succeed")
	}
	st, err := h.SetGoalWithAuth(goal.Spec{
		Steps: []goal.GoalStep{
			{ID: "s1", Objective: "Self step 1"},
			{ID: "s2", Objective: "Self step 2"},
		},
	}, true)
	if err != nil || len(st.Steps) != 2 || st.CurrentIndex != 0 {
		t.Fatalf("self-goal creation failed in locked mode: st=%+v err=%v", st, err)
	}
	st, err = h.AdvanceGoalWithAuth(ctx, true)
	if err != nil || st.CurrentIndex != 1 {
		t.Fatalf("self-goal advance failed in locked mode: st=%+v err=%v", st, err)
	}

	// Immutable locked mode: reopening with AccessLocal must fail with locked_access_immutable
	h.Close()
	unlockedCfg := cfg
	unlockedCfg.AccessMode = sessionhost.AccessLocal
	if other, err := sessionhost.Open(unlockedCfg); err == nil || err.Error() != "locked_access_immutable" {
		if other != nil {
			other.Close()
		}
		t.Fatalf("expected locked_access_immutable on reopen, got %v", err)
	}
}

func TestRemoteTLS13AuthorizedKeysAndRegistry(t *testing.T) {
	homeDir := t.TempDir()
	paths := sessionhost.ResolveSessionPaths(homeDir, "remote-exec", "", "", "")
	if err := os.MkdirAll(paths.SessionDir, 0700); err != nil {
		t.Fatal(err)
	}
	cfg, _ := setup(t, fixtureadapters.JSON{}, false)
	cfg.StateDir = paths.StateDir
	cfg.AccessMode = sessionhost.AccessRemote
	h := openHost(t, cfg)

	pub, priv, err := ed25519.GenerateKey(rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	authPath := filepath.Join(homeDir, "authorized_keys")
	authLine := sessionhost.FormatOpenSSHEd25519AuthorizedKey(pub, "cto@relux.works") + "\n"
	if err := os.WriteFile(authPath, []byte(authLine), 0600); err != nil {
		t.Fatal(err)
	}

	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	go func() {
		_ = sessionhost.ServeTLS(ctx, ln, h, authPath, 2*time.Second)
	}()

	// Authorized Ed25519 key succeeds over TLS 1.3
	cctx, ccancel := context.WithTimeout(ctx, 2*time.Second)
	defer ccancel()
	resp, err := sessionhost.CallTLS(cctx, ln.Addr().String(), priv, sessionhost.Request{Op: "status"})
	if err != nil || resp.Code != "ok" || resp.State.AccessMode != sessionhost.AccessRemote {
		t.Fatalf("authorized TLS 1.3 call failed: resp=%+v err=%v", resp, err)
	}

	// Unauthorized Ed25519 key is rejected by TLS 1.3 VerifyPeerCertificate
	_, wrongPriv, _ := ed25519.GenerateKey(rand.Reader)
	if _, err := sessionhost.CallTLS(cctx, ln.Addr().String(), wrongPriv, sessionhost.Request{Op: "status"}); err == nil {
		t.Fatal("unauthorized Ed25519 client key was accepted over TLS 1.3")
	}

	// Verify ListSessions discovers the session from <home>/sessions/<id>/state.json
	list, err := sessionhost.ListSessions(homeDir)
	if err != nil || len(list) != 1 || list[0].Execution != cfg.Execution {
		t.Fatalf("ListSessions unexpected result: %+v err=%v", list, err)
	}

	// Verify context-aware RenderGuide for enabled vs disabled AgentSelfGoals
	guideEnabled := sessionhost.RenderGuide(h.Snapshot())
	if !strings.Contains(guideEnabled, "Agent Self-Goals (`ENABLED`)") || !strings.Contains(guideEnabled, "goal set --step") {
		t.Fatalf("expected enabled self-goal instructions in guide:\n%s", guideEnabled)
	}
	disabledState := h.Snapshot()
	disabledFeat := sessionhost.DefaultFeaturesForAccess(sessionhost.AccessLocal)
	disabledFeat.AgentSelfGoals = false
	disabledState.Features = &disabledFeat
	guideDisabled := sessionhost.RenderGuide(disabledState)
	if !strings.Contains(guideDisabled, "Agent Self-Goals (`DISABLED`)") {
		t.Fatalf("expected disabled self-goal directive in guide:\n%s", guideDisabled)
	}
}
