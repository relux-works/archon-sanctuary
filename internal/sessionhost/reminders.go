package sessionhost

import (
	"context"
	"errors"
	"fmt"
	"slices"
	"strings"
	"time"
)

// InteractiveQueueItem holds a message waiting for the interactive tmux input
// box to be completely empty and the agent to be idle (not generating).
type InteractiveQueueItem struct {
	ID        string `json:"id"`
	Source    string `json:"source"`
	Prompt    string `json:"prompt"`
	CreatedAt string `json:"created_at"`
}

// Reminder defines a self-scheduled or operator-scheduled periodic, one-shot,
// or trigger-based reminder for a supervised agent session.
type Reminder struct {
	ID           string `json:"id"`
	Prompt       string `json:"prompt"`
	EverySeconds int64  `json:"every_seconds,omitempty"`
	AfterSeconds int64  `json:"after_seconds,omitempty"`
	TriggerEvent string `json:"trigger_event,omitempty"`
	NextFireAt   string `json:"next_fire_at,omitempty"`
	LastFiredAt  string `json:"last_fired_at,omitempty"`
	FiredCount   int    `json:"fired_count"`
	Once         bool   `json:"once,omitempty"`
	Enabled      bool   `json:"enabled"`
}

// IsTmuxInputReady inspects a captured tmux pane from Antigravity (agy), Claude Code,
// or Codex TUI and returns true ONLY when:
//  1. The agent is not currently generating/running a turn ("esc to cancel" / "esc to interrupt").
//  2. The interactive prompt line (">" or "❯") is present and has ZERO user-typed text.
func IsTmuxInputReady(pane string) (bool, string) {
	if strings.TrimSpace(pane) == "" {
		return false, "empty_pane"
	}
	lines := strings.Split(strings.ReplaceAll(pane, "\r\n", "\n"), "\n")
	start := 0
	if len(lines) > 30 {
		start = len(lines) - 30
	}
	tail := lines[start:]

	// 1. Check modal menu indicators first (before "esc to cancel" which also appears in modal footers
	// like "Enter to confirm · Esc to cancel" or "Enter to select · ↑/↓ to navigate · Esc to cancel").
	for _, raw := range tail {
		trimmed := strings.TrimSpace(raw)
		lower := strings.ToLower(trimmed)
		if strings.Contains(lower, "enter to confirm") ||
			strings.Contains(lower, "enter to select") ||
			strings.Contains(lower, "↑/↓ to navigate") ||
			strings.Contains(lower, "enter continue · esc skip") ||
			strings.Contains(lower, "safeguards flagged this session") ||
			strings.Contains(lower, "☐ model switch") {
			return false, "modal_menu"
		}
	}

	// 2. Check footer/status indicators that show the agent is mid-turn or already has a queued user message.
	for _, raw := range tail {
		trimmed := strings.TrimSpace(raw)
		lower := strings.ToLower(trimmed)
		if strings.Contains(lower, "esc to cancel") ||
			strings.Contains(lower, "esc to interrupt") ||
			strings.Contains(lower, "ctrl+c to interrupt") ||
			strings.Contains(lower, "running command...") ||
			strings.Contains(lower, "● running (") ||
			strings.Contains(lower, "(alt+m to send immediately)") ||
			strings.ContainsAny(trimmed, "⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏⣾⣽⣻⢿⡿⣟⣯⣷") {
			return false, "agent_generating"
		}
	}

	// 3. Locate the last prompt line starting with ">", "❯", or "›" (Codex TUI).
	promptIdx := -1
	isCodexPrompt := false
	for i := len(tail) - 1; i >= 0; i-- {
		trimmed := strings.TrimSpace(tail[i])
		if strings.HasPrefix(trimmed, ">") || strings.HasPrefix(trimmed, "❯") {
			promptIdx = i
			break
		}
		if strings.HasPrefix(trimmed, "›") {
			promptIdx = i
			isCodexPrompt = true
			break
		}
	}
	if promptIdx == -1 {
		return false, "no_prompt_found"
	}

	promptLine := strings.TrimSpace(tail[promptIdx])
	afterPrompt := ""
	if strings.HasPrefix(promptLine, ">") {
		afterPrompt = strings.TrimSpace(strings.TrimPrefix(promptLine, ">"))
	} else if strings.HasPrefix(promptLine, "❯") {
		afterPrompt = strings.TrimSpace(strings.TrimPrefix(promptLine, "❯"))
		if isClaudePlaceholder(afterPrompt) {
			afterPrompt = ""
		}
	} else if strings.HasPrefix(promptLine, "›") {
		afterPrompt = strings.TrimSpace(strings.TrimPrefix(promptLine, "›"))
		if isCodexPlaceholder(afterPrompt) {
			afterPrompt = ""
		}
	}
	if isModalCursorOption(afterPrompt) {
		return false, "modal_menu"
	}
	if afterPrompt != "" {
		return false, "user_typing"
	}

	// 4. Check if there are multi-line continuation lines inside the input box
	// before the bottom horizontal border ("───") or Codex footer status lines.
	for i := promptIdx + 1; i < len(tail); i++ {
		t := strings.TrimSpace(tail[i])
		if strings.HasPrefix(t, "───") || strings.HasPrefix(t, "---") {
			break
		}
		if isCodexPrompt && (t == "" || isCodexFooterLine(t)) {
			break
		}
		if t != "" {
			return false, "user_typing_multiline"
		}
	}
	return true, "input_empty"
}

func isClaudePlaceholder(s string) bool {
	trimmed := strings.TrimSpace(s)
	return strings.HasPrefix(trimmed, "Try \"") && strings.HasSuffix(trimmed, "\"")
}

func isModalCursorOption(afterPrompt string) bool {
	s := strings.TrimSpace(afterPrompt)
	if s == "No, exit" || s == "Yes, I trust this folder" {
		return true
	}
	return strings.HasPrefix(s, "1. ") || strings.HasPrefix(s, "2. ") || strings.HasPrefix(s, "3. ") || strings.HasPrefix(s, "4. ")
}

func isCodexPlaceholder(s string) bool {
	switch strings.ToLower(strings.TrimSpace(s)) {
	case "", "ask codex to do anything", "explain this codebase", "summarize recent commits", "find and fix a bug":
		return true
	}
	return strings.HasPrefix(strings.ToLower(strings.TrimSpace(s)), "write tests for ")
}

func isCodexFooterLine(s string) bool {
	return strings.Contains(s, "· Ready ·") ||
		strings.Contains(s, "· Starting ·") ||
		strings.Contains(s, "for shortcuts") ||
		strings.Contains(s, "← for agents") ||
		strings.Contains(s, "Context ") && strings.Contains(s, "% left")
}

func stripRightSidebar(line string) string {
	if idx := strings.Index(line, "   │"); idx >= 0 {
		return strings.TrimSpace(line[:idx])
	}
	return strings.TrimSpace(line)
}

// ExtractActiveStatusWindow returns the last non-empty status/response lines immediately
// above the interactive input box border ("───" or "›") so EvaluateUnstuck detects
// live errors and model refusals across Antigravity (agy), Claude Code (⏺), and Codex (•)
// without triggering on historical markdown code blocks in scrollback.
func ExtractActiveStatusWindow(pane string) string {
	lines := strings.Split(strings.ReplaceAll(pane, "\r\n", "\n"), "\n")
	promptIdx := -1
	for i := len(lines) - 1; i >= 0; i-- {
		t := stripRightSidebar(lines[i])
		if strings.HasPrefix(t, ">") || strings.HasPrefix(t, "❯") || strings.HasPrefix(t, "›") {
			promptIdx = i
			break
		}
	}
	if promptIdx <= 0 {
		return ""
	}
	cutoff := promptIdx
	if cutoff > 0 {
		prev := stripRightSidebar(lines[cutoff-1])
		if strings.HasPrefix(prev, "───") || strings.HasPrefix(prev, "---") {
			cutoff--
		}
	}
	var window []string
	for i := cutoff - 1; i >= 0 && len(window) < 6; i-- {
		t := stripRightSidebar(lines[i])
		if t == "" {
			continue
		}
		// Normalize Claude "⏺ " and Codex "• " top-level response prefixes before markdown filtering
		cleaned := strings.TrimSpace(strings.TrimPrefix(strings.TrimPrefix(t, "⏺"), "•"))
		// Skip markdown bullet/numbered/quote lines or backtick code references from agent chat prose
		if strings.HasPrefix(cleaned, "- ") || strings.HasPrefix(cleaned, "* ") || strings.HasPrefix(cleaned, "1.") || strings.HasPrefix(cleaned, "2.") || strings.HasPrefix(cleaned, "3.") || strings.HasPrefix(cleaned, "|") || strings.HasPrefix(cleaned, "#") || strings.HasPrefix(cleaned, ">") || strings.Contains(cleaned, "`") {
			continue
		}
		window = append([]string{t}, window...)
	}
	return strings.Join(window, "\n")
}

// ExtractModalTailWindow returns the last 16 non-empty lines of a tmux pane when
// the standard input prompt (`>` / `❯` / `›`) is absent or replaced by an interactive
// harness system modal/dialog (e.g., Codex model-switch/update, Claude safeguard/trust menu).
func ExtractModalTailWindow(pane string) string {
	lines := strings.Split(strings.ReplaceAll(pane, "\r\n", "\n"), "\n")
	var window []string
	for i := len(lines) - 1; i >= 0 && len(window) < 16; i-- {
		t := strings.TrimSpace(lines[i])
		if t == "" {
			continue
		}
		window = append([]string{t}, window...)
	}
	return strings.Join(window, "\n")
}


// EnqueueInteractive appends a prompt to the session's PendingInteractive queue
// and immediately attempts to flush if the tmux input box is ready.
func (h *Host) EnqueueInteractive(ctx context.Context, source, prompt string) (bool, error) {
	prompt = strings.TrimSpace(prompt)
	if prompt == "" {
		return false, errors.New("empty_prompt")
	}
	h.mu.Lock()
	if h.ctx.Err() != nil || h.err != nil {
		h.mu.Unlock()
		return false, errors.New("host_unavailable")
	}
	for _, existing := range h.state.PendingInteractive {
		if existing.Prompt == prompt {
			h.mu.Unlock()
			return h.FlushInteractiveQueue(ctx)
		}
	}
	item := InteractiveQueueItem{
		ID:        fmt.Sprintf("iq-%d", time.Now().UnixNano()),
		Source:    source,
		Prompt:    prompt,
		CreatedAt: time.Now().UTC().Format(time.RFC3339),
	}
	next := cloneState(h.state)
	next.PendingInteractive = append(slices.Clone(next.PendingInteractive), item)
	if err := h.persistLocked(next); err != nil {
		h.mu.Unlock()
		return false, err
	}
	h.mu.Unlock()
	return h.FlushInteractiveQueue(ctx)
}

// FlushInteractiveQueue checks if the managed interactive tmux session is idle
// and its input prompt is completely empty. If so, it coalesces all queued items
// and sends them cleanly via SendKeys. If the user is typing or the agent is
// generating, items remain queued for the next tick.
func (h *Host) FlushInteractiveQueue(ctx context.Context) (bool, error) {
	h.mu.Lock()
	if h.ctx.Err() != nil || h.err != nil {
		h.mu.Unlock()
		return false, errors.New("host_unavailable")
	}
	if len(h.state.PendingInteractive) == 0 || h.state.Mode != ModeInteractive || h.state.TmuxSession == "" || h.state.Frozen {
		h.mu.Unlock()
		return false, nil
	}
	tmuxSess := h.state.TmuxSession
	items := slices.Clone(h.state.PendingInteractive)
	h.mu.Unlock()

	cctx, cancel := context.WithTimeout(ctx, 1500*time.Millisecond)
	defer cancel()
	pane, err := h.tmuxDriver().CapturePane(cctx, tmuxSess)
	if err != nil {
		return false, err
	}
	if strings.TrimSpace(pane) != "" {
		ready, _ := IsTmuxInputReady(pane)
		if !ready {
			return false, nil
		}
	}

	var parts []string
	for _, it := range items {
		parts = append(parts, it.Prompt)
	}
	combined := strings.Join(parts, "\n\n")
	if err := h.tmuxDriver().SendKeys(cctx, tmuxSess, combined+"\n"); err != nil {
		return false, err
	}

	h.mu.Lock()
	defer h.mu.Unlock()
	if h.ctx.Err() == nil && h.err == nil {
		next := cloneState(h.state)
		if len(next.PendingInteractive) >= len(items) {
			next.PendingInteractive = slices.Clone(next.PendingInteractive[len(items):])
		} else {
			next.PendingInteractive = nil
		}
		_ = h.persistLocked(next)
	}
	return true, nil
}

const (
	ReminderAddOp    ControlOperation = "reminder.add"
	ReminderRemoveOp ControlOperation = "reminder.remove"
	ReminderClearOp  ControlOperation = "reminder.clear"
	ReminderListOp   ControlOperation = "reminder.list"
)

func (h *Host) AddReminder(rem Reminder, now time.Time) ([]Reminder, error) {
	rem.ID = strings.TrimSpace(rem.ID)
	rem.Prompt = strings.TrimSpace(rem.Prompt)
	if rem.ID == "" || rem.Prompt == "" {
		return nil, errors.New("invalid_reminder")
	}
	if rem.EverySeconds <= 0 && rem.AfterSeconds <= 0 && strings.TrimSpace(rem.TriggerEvent) == "" {
		return nil, errors.New("invalid_reminder_schedule")
	}
	rem.Enabled = true
	if rem.EverySeconds > 0 && rem.NextFireAt == "" {
		rem.NextFireAt = now.UTC().Add(time.Duration(rem.EverySeconds) * time.Second).Format(time.RFC3339)
	} else if rem.AfterSeconds > 0 && rem.NextFireAt == "" {
		rem.NextFireAt = now.UTC().Add(time.Duration(rem.AfterSeconds) * time.Second).Format(time.RFC3339)
		rem.Once = true
	}

	h.mu.Lock()
	defer h.mu.Unlock()
	if h.ctx.Err() != nil || h.err != nil {
		return nil, errors.New("host_unavailable")
	}
	if h.state.Features != nil && !h.state.Features.Reminders {
		return nil, ErrAccessLocked
	}
	next := cloneState(h.state)
	replaced := false
	for i := range next.Reminders {
		if next.Reminders[i].ID == rem.ID {
			next.Reminders[i] = rem
			replaced = true
			break
		}
	}
	if !replaced {
		next.Reminders = append(slices.Clone(next.Reminders), rem)
	}
	if err := h.persistLocked(next); err != nil {
		return nil, err
	}
	return slices.Clone(h.state.Reminders), nil
}

func (h *Host) RemoveReminder(id string) ([]Reminder, error) {
	id = strings.TrimSpace(id)
	if id == "" {
		return nil, errors.New("invalid_reminder_id")
	}
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.ctx.Err() != nil || h.err != nil {
		return nil, errors.New("host_unavailable")
	}
	if h.state.Features != nil && !h.state.Features.Reminders {
		return nil, ErrAccessLocked
	}
	next := cloneState(h.state)
	var filtered []Reminder
	for _, r := range next.Reminders {
		if r.ID != id {
			filtered = append(filtered, r)
		}
	}
	next.Reminders = filtered
	if err := h.persistLocked(next); err != nil {
		return nil, err
	}
	return slices.Clone(h.state.Reminders), nil
}

func (h *Host) ClearReminders() error {
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.ctx.Err() != nil || h.err != nil {
		return errors.New("host_unavailable")
	}
	next := cloneState(h.state)
	next.Reminders = nil
	return h.persistLocked(next)
}

func (h *Host) ListReminders() []Reminder {
	h.mu.Lock()
	defer h.mu.Unlock()
	return slices.Clone(h.state.Reminders)
}

// StepReminders evaluates due time-based and event-triggered reminders and
// delivers them via the input-safe interactive queue (in interactive tmux mode)
// or via enqueueNotice (in headless mode).
func (h *Host) StepReminders(ctx context.Context, now time.Time, triggerEvent string) int {
	h.mu.Lock()
	if h.ctx.Err() != nil || h.err != nil || len(h.state.Reminders) == 0 || h.state.Frozen {
		h.mu.Unlock()
		return 0
	}
	mode := h.state.Mode
	tmuxSess := h.state.TmuxSession
	next := cloneState(h.state)
	var fired []Reminder
	var kept []Reminder
	for _, r := range next.Reminders {
		if !r.Enabled {
			kept = append(kept, r)
			continue
		}
		due := false
		if triggerEvent != "" && r.TriggerEvent == triggerEvent {
			due = true
		} else if r.NextFireAt != "" {
			if t, err := time.Parse(time.RFC3339, r.NextFireAt); err == nil && !now.Before(t) {
				due = true
			}
		}
		if !due {
			kept = append(kept, r)
			continue
		}
		r.FiredCount++
		r.LastFiredAt = now.UTC().Format(time.RFC3339)
		fired = append(fired, r)
		if !r.Once && r.EverySeconds > 0 {
			r.NextFireAt = now.UTC().Add(time.Duration(r.EverySeconds) * time.Second).Format(time.RFC3339)
			kept = append(kept, r)
		}
	}
	if len(fired) == 0 {
		h.mu.Unlock()
		return 0
	}
	next.Reminders = kept
	_ = h.persistLocked(next)
	h.mu.Unlock()

	for _, r := range fired {
		if mode == ModeInteractive && tmuxSess != "" {
			_, _ = h.EnqueueInteractive(ctx, "reminder:"+r.ID, r.Prompt)
		} else {
			noticeID := fmt.Sprintf("rem-%s-%d-%d", r.ID, r.FiredCount, now.UnixNano())
			_, _ = h.enqueueNotice(Notice{ID: noticeID, Reference: noticeID, Prompt: r.Prompt}, true)
		}
	}
	return len(fired)
}
