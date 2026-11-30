package sessionhost_test

import (
	"context"
	"strings"
	"testing"
	"time"

	"github.com/relux-works/archon-pantheon/pkg/sessiondriver/fixtureadapters"
	"github.com/relux-works/archon-sanctuary/internal/sessionhost"
)

type stubInteractiveTmux struct {
	pane string
	sent []string
}

func (s *stubInteractiveTmux) StartSession(_ context.Context, _, _ string, _ []string) error {
	return nil
}
func (s *stubInteractiveTmux) StopSession(_ context.Context, _ string) error { return nil }
func (s *stubInteractiveTmux) HasSession(_ context.Context, _ string) bool   { return true }
func (s *stubInteractiveTmux) CapturePane(_ context.Context, _ string) (string, error) {
	return s.pane, nil
}
func (s *stubInteractiveTmux) SendKeys(_ context.Context, _, payload string) error {
	s.sent = append(s.sent, payload)
	return nil
}

func TestInteractiveQueueDefersWhileUserTypingAndFlushesWhenEmpty(t *testing.T) {
	mockTmux := &stubInteractiveTmux{
		pane: "────────────────────\n> привет я печатаю текст\n────────────────────\nauto · Gemini · high",
	}
	cfg, _ := setup(t, fixtureadapters.JSON{}, false)
	cfg.Mode = sessionhost.ModeInteractive
	cfg.TmuxSession = "cto"
	cfg.Tmux = mockTmux
	h := openHost(t, cfg)

	ctx := context.Background()
	// 1. User is typing -> messages must queue without calling SendKeys!
	flushed, err := h.EnqueueInteractive(ctx, "wakehook:lead-1", "[WakeHook] voxloom-lead completed Step 1")
	if err != nil || flushed || len(mockTmux.sent) != 0 {
		t.Fatalf("expected queued (not flushed) while user typing: flushed=%v err=%v sent=%v", flushed, err, mockTmux.sent)
	}
	flushed, err = h.EnqueueInteractive(ctx, "reminder:rsi-12h", "[Reminder] Run 12h RSI tooling & profile audit")
	if err != nil || flushed || len(mockTmux.sent) != 0 {
		t.Fatalf("expected second message queued while user typing: flushed=%v err=%v sent=%v", flushed, err, mockTmux.sent)
	}
	if got := len(h.Snapshot().PendingInteractive); got != 2 {
		t.Fatalf("expected 2 pending interactive messages, got %d", got)
	}

	// 2. Agent is generating ("esc to cancel") -> still must NOT flush!
	mockTmux.pane = "────────────────────\n>\n────────────────────\nesc to cancel · auto · Gemini"
	flushed, err = h.FlushInteractiveQueue(ctx)
	if err != nil || flushed || len(mockTmux.sent) != 0 {
		t.Fatalf("expected no flush while agent generating: flushed=%v err=%v", flushed, err)
	}

	// 3. Input box becomes empty and agent is idle -> coalesced flush!
	mockTmux.pane = "────────────────────\n>\n────────────────────\nauto · Gemini · high"
	flushed, err = h.FlushInteractiveQueue(ctx)
	if err != nil || !flushed || len(mockTmux.sent) != 1 {
		t.Fatalf("expected flush when input empty: flushed=%v err=%v sent=%v", flushed, err, mockTmux.sent)
	}
	if !strings.Contains(mockTmux.sent[0], "voxloom-lead completed Step 1") || !strings.Contains(mockTmux.sent[0], "Run 12h RSI tooling") {
		t.Fatalf("expected coalesced messages in SendKeys, got %q", mockTmux.sent[0])
	}
	trimmedSent := strings.TrimSuffix(mockTmux.sent[0], "\n")
	if strings.Contains(trimmedSent, "\n") {
		t.Fatalf("expected single-line coalesced interactive payload (no embedded newlines), got %q", mockTmux.sent[0])
	}
	if got := len(h.Snapshot().PendingInteractive); got != 0 {
		t.Fatalf("expected empty PendingInteractive after flush, got %d", got)
	}
}

func TestPeriodicAndTriggeredReminders(t *testing.T) {
	mockTmux := &stubInteractiveTmux{
		pane: "────────────────────\n>\n────────────────────\nauto · Gemini · high",
	}
	cfg, _ := setup(t, fixtureadapters.JSON{}, false)
	cfg.Mode = sessionhost.ModeInteractive
	cfg.TmuxSession = "cto"
	cfg.Tmux = mockTmux
	h := openHost(t, cfg)

	t0 := time.Date(2026, 11, 27, 19, 0, 0, 0, time.UTC)
	_, err := h.AddReminder(sessionhost.Reminder{
		ID:           "cto-rsi-12h",
		Prompt:       "Perform 12h RSI review of tools and agent profiles",
		EverySeconds: 12 * 3600,
	}, t0)
	if err != nil {
		t.Fatalf("AddReminder: %v", err)
	}

	// Not due at +6h
	if fired := h.StepReminders(context.Background(), t0.Add(6*time.Hour), ""); fired != 0 {
		t.Fatalf("expected 0 fired at +6h, got %d", fired)
	}
	// Due at +12h -> fires and reschedules to +24h
	if fired := h.StepReminders(context.Background(), t0.Add(12*time.Hour), ""); fired != 1 {
		t.Fatalf("expected 1 fired at +12h, got %d", fired)
	}
	if len(mockTmux.sent) != 1 || !strings.Contains(mockTmux.sent[0], "Perform 12h RSI review") {
		t.Fatalf("unexpected sent reminders: %v", mockTmux.sent)
	}
	rems := h.ListReminders()
	if len(rems) != 1 || rems[0].FiredCount != 1 {
		t.Fatalf("expected periodic reminder retained with FiredCount=1, got %+v", rems)
	}
}

func TestInputReadyRejectsMidTurnSpinnersAndProseFalsePositives(t *testing.T) {
	// Exact regression from live screenshot: spinner + "Running command..." + queued "(alt+m to send immediately)"
	busyPane := `● Edited 1 file (guide.go)
● Running (cd /Users/alexis/src/relux-works/archon-sanctuary && go test -race)
⠇ 3/4 steps · Running command... 19s
▸ ну и как напоминалки добавят, можем поначалу раз в 6 часов rsi устраивать (alt+m to send immediately)
────────────────────────────────────────────────────
>
────────────────────────────────────────────────────`
	if ready, reason := sessionhost.IsTmuxInputReady(busyPane); ready || reason != "agent_generating" {
		t.Fatalf("expected agent_generating on busy spinner/queued pane, got ready=%v reason=%q", ready, reason)
	}

	// Markdown prose mentioning error string in backticks must be stripped by ExtractActiveStatusWindow
	prosePane := `- При сетевом дропе ` + "`There was a network issue connecting to the server`" + ` (` + "`tls: bad record MAC`" + `)
- Жду реактивного пробуждения от WakeHook.
────────────────────────────────────────────────────
>
────────────────────────────────────────────────────`
	if win := sessionhost.ExtractActiveStatusWindow(prosePane); strings.Contains(win, "There was a network issue") {
		t.Fatalf("expected markdown prose with backticks skipped by ExtractActiveStatusWindow, got %q", win)
	}

	// Real Antigravity error banner immediately above input box is preserved
	errPane := `✕ There was a network issue connecting to the server. Please check your connection and try again.
  Error ID: 9f8e7d6c-1234-5678-9abc-def012345678
────────────────────────────────────────────────────
>
────────────────────────────────────────────────────`
	win := sessionhost.ExtractActiveStatusWindow(errPane)
	if !strings.Contains(win, "There was a network issue connecting to the server") {
		t.Fatalf("expected real error banner preserved, got %q", win)
	}

	// Real Codex TUI pane with placeholder "› Ask Codex to do anything" and "• " refusal response
	codexPane := `• I'm sorry, I cannot assist with performing an adversarial security exploit review on this system.

  Worked for 12s • 22:45


› Ask Codex to do anything

  GPT-6.2-Sol xhigh · ~/src/test · Ready · Context 95% left · weekly 88% left
  ← for agents · ? for shortcuts`
	if ready, reason := sessionhost.IsTmuxInputReady(codexPane); !ready || reason != "input_empty" {
		t.Fatalf("expected Codex placeholder prompt to be input_empty, got ready=%v reason=%q", ready, reason)
	}
	codexWin := sessionhost.ExtractActiveStatusWindow(codexPane)
	if !strings.Contains(codexWin, "I cannot assist with performing an adversarial") {
		t.Fatalf("expected Codex refusal response extracted, got %q", codexWin)
	}

	// Real Claude Code TUI pane with right sidebar and "⏺ " refusal response
	claudePane := `⏺ I cannot assist with exploiting vulnerabilities or performing an adversarial attack.   │Run ` + "`git add`" + `
✻ Brewed for 9s · done 10:45 PM                                                           │staged files
──────────────────────────────────────────────────────────────────────────────────────────
❯ 
──────────────────────────────────────────────────────────────────────────────────────────
  5h - · 7d 0%`
	if ready, reason := sessionhost.IsTmuxInputReady(claudePane); !ready || reason != "input_empty" {
		t.Fatalf("expected Claude prompt to be input_empty, got ready=%v reason=%q", ready, reason)
	}
	claudeWin := sessionhost.ExtractActiveStatusWindow(claudePane)
	if !strings.Contains(claudeWin, "I cannot assist with exploiting vulnerabilities") {
		t.Fatalf("expected Claude refusal response extracted despite right sidebar backticks, got %q", claudeWin)
	}
}
