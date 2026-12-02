package sessionhost_test

import (
	"context"
	"strings"
	"testing"
	"time"

	"github.com/relux-works/haligward-sanctuary/internal/sessiondriver/fixtureadapters"
	"github.com/relux-works/haligward-sanctuary/internal/goal"
	"github.com/relux-works/haligward-sanctuary/internal/sessionhost"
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
● Running (cd /workspace/haligward-sanctuary && go test -race)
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

func TestReminderCoalescingLatestWinsInteractiveAndHeadless(t *testing.T) {
	// (a) Interactive mode (busy/typing pane): repeated firings of same reminder ID
	// coalesce to the SINGLE LATEST copy in PendingInteractive (latest wins).
	mockTmux := &stubInteractiveTmux{
		pane: "────────────────────\n> typing draft\n────────────────────\n",
	}
	cfg, _ := setup(t, fixtureadapters.JSON{}, false)
	cfg.Mode = sessionhost.ModeInteractive
	cfg.TmuxSession = "coalesce-interactive"
	cfg.Tmux = mockTmux
	h := openHost(t, cfg)

	ctx := context.Background()
	_, _ = h.EnqueueInteractive(ctx, "reminder:watch-48h", "check v1")
	_, _ = h.EnqueueInteractive(ctx, "wakehook:other", "unrelated wake")
	_, _ = h.EnqueueInteractive(ctx, "reminder:watch-48h", "check v2 (latest)")

	pending := h.Snapshot().PendingInteractive
	if len(pending) != 2 {
		t.Fatalf("expected 2 pending interactive items (1 coalesced reminder + 1 wake), got %d: %+v", len(pending), pending)
	}
	foundLatest := false
	for _, it := range pending {
		if it.Source == "reminder:watch-48h" {
			if it.Prompt != "check v2 (latest)" {
				t.Fatalf("expected latest prompt 'check v2 (latest)', got %q", it.Prompt)
			}
			foundLatest = true
		}
	}
	if !foundLatest {
		t.Fatalf("missing coalesced reminder:watch-48h in %+v", pending)
	}

	// (b) Headless mode (fenced/busy): repeated firings of same reminder ID
	// coalesce to the SINGLE LATEST queued record in state.Records.
	busy1 := &observedFixture{}
	busy1.input.Store(sessionhost.InputBusy)
	hcfg, _ := setup(t, busy1, false)
	hcfg.Mode = sessionhost.ModeHeadless
	hh := openHost(t, hcfg)
	t0 := time.Date(2026, 12, 1, 10, 0, 0, 0, time.UTC)
	_, err := hh.AddReminder(sessionhost.Reminder{
		ID:           "headless-rsi",
		Prompt:       "audit run v1",
		EverySeconds: 60,
	}, t0)
	if err != nil {
		t.Fatalf("AddReminder: %v", err)
	}
	if fired := hh.StepReminders(ctx, t0.Add(60*time.Second), ""); fired != 1 {
		t.Fatalf("expected 1 fired at +60s, got %d", fired)
	}
	// Update prompt for the same reminder ID and fire two more intervals while blocked.
	_, err = hh.AddReminder(sessionhost.Reminder{
		ID:           "headless-rsi",
		Prompt:       "audit run v2 (latest)",
		EverySeconds: 60,
	}, t0.Add(60*time.Second))
	if err != nil {
		t.Fatalf("AddReminder update: %v", err)
	}
	if fired := hh.StepReminders(ctx, t0.Add(120*time.Second), ""); fired != 1 {
		t.Fatalf("expected 1 fired at +120s, got %d", fired)
	}
	if fired := hh.StepReminders(ctx, t0.Add(180*time.Second), ""); fired != 1 {
		t.Fatalf("expected 1 fired at +180s, got %d", fired)
	}

	queuedRem := 0
	lastPrompt := ""
	for _, rec := range hh.Snapshot().Records {
		if rec.State == "queued" && strings.HasPrefix(rec.Notice.ID, "rem-headless-rsi-") {
			queuedRem++
			lastPrompt = rec.Notice.Prompt
		}
	}
	if queuedRem != 1 || lastPrompt != "audit run v2 (latest)" {
		t.Fatalf("headless coalescing failed: queuedRem=%d lastPrompt=%q records=%+v", queuedRem, lastPrompt, hh.Snapshot().Records)
	}
}

func TestCrashRevivePreservesGoalRemindersWakeHooksAndFiresMissedOnce(t *testing.T) {
	busy := &observedFixture{}
	busy.input.Store(sessionhost.InputBusy)
	cfg, _ := setup(t, busy, false)
	cfg.Mode = sessionhost.ModeHeadless
	h1 := openHost(t, cfg)

	t0 := time.Date(2026, 12, 1, 0, 0, 0, 0, time.UTC)
	if _, err := h1.SetGoal(goal.Spec{
		ID: "goal-crash-test",
		Steps: []goal.GoalStep{
			{ID: "s1", Objective: "step one"},
			{ID: "s2", Objective: "step two"},
		},
	}); err != nil {
		t.Fatalf("SetGoal: %v", err)
	}
	if _, err := h1.AdvanceGoal(context.Background()); err != nil {
		t.Fatalf("AdvanceGoal: %v", err)
	}
	if _, err := h1.AddReminder(sessionhost.Reminder{
		ID:           "missed-periodic",
		Prompt:       "periodic check",
		EverySeconds: 3600,
	}, t0); err != nil {
		t.Fatalf("AddReminder: %v", err)
	}
	if _, err := h1.AddWakeHook(sessionhost.WakeHook{
		ID:              "sup-keep",
		Events:          []string{sessionhost.WakeEventQuiescent},
		TargetExecution: "cto",
	}); err != nil {
		t.Fatalf("AddWakeHook: %v", err)
	}

	// Simulate hard stop / reboot by closing host and re-opening from persisted state.json.
	if err := h1.Close(); err != nil {
		t.Fatalf("h1.Close: %v", err)
	}

	h2 := openHost(t, cfg)
	st := h2.Snapshot()
	if st.Goal == nil || st.Goal.Spec.ID != "goal-crash-test" || st.Goal.CurrentIndex != 1 || len(st.Goal.Steps) != 2 {
		t.Fatalf("GoalChain lost or corrupted across revive: %+v", st.Goal)
	}
	if len(st.WakeHooks) != 1 || st.WakeHooks[0].ID != "sup-keep" {
		t.Fatalf("WakeHooks lost across revive: %+v", st.WakeHooks)
	}
	if len(st.Reminders) != 1 || st.Reminders[0].ID != "missed-periodic" {
		t.Fatalf("Reminders lost across revive: %+v", st.Reminders)
	}

	// Revived 5 intervals (+5h) later: fires ONCE and reschedules NextFireAt to +6h.
	reviveAt := t0.Add(5 * time.Hour)
	if fired := h2.StepReminders(context.Background(), reviveAt, ""); fired != 1 {
		t.Fatalf("expected missed reminder to fire once on revive, got %d", fired)
	}
	// Immediate second tick after revive MUST NOT fire again.
	if fired := h2.StepReminders(context.Background(), reviveAt.Add(10*time.Second), ""); fired != 0 {
		t.Fatalf("expected 0 fired on immediate follow-up tick, got %d", fired)
	}
	queued := 0
	for _, rec := range h2.Snapshot().Records {
		if rec.State == "queued" && strings.HasPrefix(rec.Notice.ID, "rem-missed-periodic-") {
			queued++
		}
	}
	if queued != 1 {
		t.Fatalf("expected exactly 1 queued reminder after 5 missed intervals, got %d", queued)
	}
}
