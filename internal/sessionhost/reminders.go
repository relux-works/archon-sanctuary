package sessionhost

import (
	"context"
	"errors"
	"fmt"
	"slices"
	"strings"
	"time"
)

// InteractiveQueueItem holds a message waiting for delivery via a live Tier 1
// `wait` subscriber or the Tier 2 Empty-Input Draft Guard + tmux paste-buffer.
type InteractiveQueueItem struct {
	ID        string `json:"id"`
	Source    string `json:"source"`
	Prompt    string `json:"prompt"`
	CreatedAt string `json:"created_at"`
	Urgent    bool   `json:"urgent,omitempty"`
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

// IsInputReady inspects a captured interactive screen (from either the `native`
// PTY virtual screen tracker or `tmux` capture-pane) from Antigravity (agy),
// Claude Code, or Codex TUI and returns true ONLY when:
//  1. No modal dialog is open.
//  2. The agent is not currently generating/running a turn.
//  3. The interactive prompt line (">" / "❯" / "›") is present and has ZERO user-typed draft text.
func IsInputReady(screen string) (bool, string) {
	return IsTmuxInputReady(screen)
}

// IsTmuxInputReady inspects a captured tmux/PTY pane from Antigravity (agy), Claude Code,
// or Codex TUI and returns true ONLY when:
//  1. The agent is not currently generating/running a turn ("esc to cancel" / "esc to interrupt").
//  2. The interactive prompt line (">" or "❯" or "›") is present and has ZERO user-typed text.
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
		trimmed := stripRightSidebar(tail[i])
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

	promptLine := stripRightSidebar(tail[promptIdx])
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
		t := stripRightSidebar(tail[i])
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
// and immediately wakes live wait subscribers (Tier 1) or attempts Tier 2 flush.
func (h *Host) EnqueueInteractive(ctx context.Context, source, prompt string) (bool, error) {
	return h.EnqueueInteractiveWithPriority(ctx, source, prompt, false)
}

// EnqueueInteractiveWithPriority enqueues a prompt into PendingInteractive.
// Urgent items are placed ahead of all normal items (FIFO among urgent items)
// and immediately wake live Tier 1 `wait` subscribers.
func (h *Host) EnqueueInteractiveWithPriority(ctx context.Context, source, prompt string, urgent bool) (bool, error) {
	prompt = strings.TrimSpace(prompt)
	if prompt == "" {
		return false, errors.New("empty_prompt")
	}
	h.mu.Lock()
	if h.ctx.Err() != nil || h.err != nil {
		h.mu.Unlock()
		return false, errors.New("host_unavailable")
	}
	isReminder := strings.HasPrefix(source, "reminder:")
	for idx, existing := range h.state.PendingInteractive {
		// Coalesce repeated reminder firings with the same reminder ID ("reminder:<id>")
		// using latest-wins semantics so a busy/fenced/frozen/dead session never
		// accumulates stale duplicate reminder prompts.
		if isReminder && existing.Source == source {
			next := cloneState(h.state)
			promotedUrgent := existing.Urgent || urgent
			updated := InteractiveQueueItem{
				ID:        fmt.Sprintf("iq-%d", time.Now().UnixNano()),
				Source:    source,
				Prompt:    prompt,
				CreatedAt: time.Now().UTC().Format(time.RFC3339),
				Urgent:    promotedUrgent,
			}
			if promotedUrgent && !existing.Urgent {
				q := append(slices.Clone(next.PendingInteractive[:idx]), next.PendingInteractive[idx+1:]...)
				insertAt := 0
				for insertAt < len(q) && q[insertAt].Urgent {
					insertAt++
				}
				next.PendingInteractive = slices.Insert(q, insertAt, updated)
			} else {
				next.PendingInteractive[idx] = updated
			}
			if err := h.persistLocked(next); err != nil {
				h.mu.Unlock()
				return false, err
			}
			h.mu.Unlock()
			h.notifyWaiters()
			return h.FlushInteractiveQueue(ctx)
		}
		if existing.Prompt == prompt {
			if urgent && !existing.Urgent {
				next := cloneState(h.state)
				promoted := next.PendingInteractive[idx]
				promoted.Urgent = true
				q := append(slices.Clone(next.PendingInteractive[:idx]), next.PendingInteractive[idx+1:]...)
				insertAt := 0
				for insertAt < len(q) && q[insertAt].Urgent {
					insertAt++
				}
				next.PendingInteractive = slices.Insert(q, insertAt, promoted)
				if err := h.persistLocked(next); err != nil {
					h.mu.Unlock()
					return false, err
				}
			}
			h.mu.Unlock()
			h.notifyWaiters()
			return h.FlushInteractiveQueue(ctx)
		}
	}
	item := InteractiveQueueItem{
		ID:        fmt.Sprintf("iq-%d", time.Now().UnixNano()),
		Source:    source,
		Prompt:    prompt,
		CreatedAt: time.Now().UTC().Format(time.RFC3339),
		Urgent:    urgent,
	}
	next := cloneState(h.state)
	q := slices.Clone(next.PendingInteractive)
	if urgent {
		insertAt := 0
		for insertAt < len(q) && q[insertAt].Urgent {
			insertAt++
		}
		q = slices.Insert(q, insertAt, item)
	} else {
		q = append(q, item)
	}
	next.PendingInteractive = q
	if err := h.persistLocked(next); err != nil {
		h.mu.Unlock()
		return false, err
	}
	h.mu.Unlock()
	h.notifyWaiters()
	return h.FlushInteractiveQueue(ctx)
}

// FlushInteractiveQueue delivers PendingInteractive items via Tier 1 out-of-band
// socket subscribers when >=1 live `wait` subscriber is connected (NEVER invoking
// any interactive backend), or falls back to Tier 2 (Empty-Input Draft Guard via
// CaptureScreen + atomic PasteMessage on `native` or `tmux`) when 0 subscribers are connected.
func (h *Host) FlushInteractiveQueue(ctx context.Context) (bool, error) {
	h.mu.Lock()
	if h.ctx.Err() != nil || h.err != nil {
		h.mu.Unlock()
		return false, errors.New("host_unavailable")
	}
	if len(h.state.PendingInteractive) == 0 || h.state.Frozen {
		h.mu.Unlock()
		return false, nil
	}
	if h.HasWaitSubscribers() {
		h.mu.Unlock()
		h.notifyWaiters()
		return false, nil
	}
	if !h.isInteractiveActiveLocked() {
		h.mu.Unlock()
		return false, nil
	}
	backendName := h.effectiveInteractiveBackendLocked()
	backend := h.interactiveBackendLocked()
	sessID := h.interactiveSessionIDForLocked(backendName)
	items := slices.Clone(h.state.PendingInteractive)
	h.mu.Unlock()

	cctx, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	screen, err := backend.CaptureScreen(cctx, sessID)
	if err != nil {
		return false, err
	}
	if strings.TrimSpace(screen) != "" {
		ready, _ := IsInputReady(screen)
		if !ready {
			return false, nil
		}
	}

	combined := coalesceInteractiveItems(items)
	if combined == "" {
		h.mu.Lock()
		defer h.mu.Unlock()
		if h.ctx.Err() == nil && h.err == nil {
			next := cloneState(h.state)
			next.PendingInteractive = removeInteractiveItemsByID(next.PendingInteractive, items)
			_ = h.persistLocked(next)
		}
		return false, nil
	}
	// Re-check Tier 1 before touching any terminal backend: if a wait subscriber
	// connected while CaptureScreen was running, hand off to Tier 1 without pasting.
	if h.HasWaitSubscribers() {
		h.notifyWaiters()
		return false, nil
	}
	if err := backend.PasteMessage(cctx, sessID, items[0].ID, combined); err != nil {
		return false, err
	}

	h.mu.Lock()
	defer h.mu.Unlock()
	if h.ctx.Err() == nil && h.err == nil {
		next := cloneState(h.state)
		next.PendingInteractive = removeInteractiveItemsByID(next.PendingInteractive, items)
		_ = h.persistLocked(next)
	}
	return true, nil
}

func removeInteractiveItemsByID(queue, delivered []InteractiveQueueItem) []InteractiveQueueItem {
	done := make(map[string]struct{}, len(delivered))
	for _, it := range delivered {
		done[it.ID] = struct{}{}
	}
	remaining := make([]InteractiveQueueItem, 0, len(queue))
	for _, it := range queue {
		if _, ok := done[it.ID]; !ok {
			remaining = append(remaining, it)
		}
	}
	if len(remaining) == 0 {
		return nil
	}
	return remaining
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
	interactiveActive := h.isInteractiveActiveLocked()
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
		if interactiveActive || h.HasWaitSubscribers() {
			_, _ = h.EnqueueInteractive(ctx, "reminder:"+r.ID, r.Prompt)
		} else {
			_, _ = h.enqueueCoalescedReminderNotice(r, now)
		}
	}
	return len(fired)
}

// enqueueCoalescedReminderNotice enqueues a headless reminder notice using
// latest-wins coalescing: if an unapplied queued record for the same reminder
// ID ("rem-<id>-*") is already waiting in state.Records, it is replaced in
// place with the latest notice (and any older queued duplicates are dropped)
// so a blocked, fenced, or crashed-and-revived agent receives only the single
// latest pending firing.
func (h *Host) enqueueCoalescedReminderNotice(r Reminder, now time.Time) (Record, error) {
	noticeID := fmt.Sprintf("rem-%s-%d-%d", r.ID, r.FiredCount, now.UnixNano())
	notice := Notice{ID: noticeID, Reference: noticeID, Prompt: r.Prompt}
	if !validNotice(notice) {
		return Record{}, errors.New("invalid_notice")
	}
	if h.driver == nil {
		data, err := h.cfg.Adapter.Encode(notice.toAdapter(), h.cfg.Selection)
		if err != nil || len(data) == 0 || len(data) > 32768 {
			return Record{}, errors.New("adapter_input_refused")
		}
	}
	prefix := "rem-" + r.ID + "-"

	h.mu.Lock()
	if h.ctx.Err() != nil || h.err != nil {
		h.mu.Unlock()
		return Record{}, errors.New("host_unavailable")
	}
	if h.state.StopRequested {
		h.mu.Unlock()
		return Record{}, errors.New("session_stopped")
	}
	if h.state.SecurityStopped {
		h.mu.Unlock()
		return Record{}, errors.New("security_stopped")
	}
	matchIdx := -1
	for i, rec := range h.state.Records {
		if rec.State == "queued" && strings.HasPrefix(rec.Notice.ID, prefix) {
			matchIdx = i
		}
	}
	if matchIdx < 0 {
		h.mu.Unlock()
		return h.enqueueNotice(notice, true)
	}
	digest := digestNoticeMode(notice, h.state.Selection, h.state.NoticeMode)
	next := cloneState(h.state)
	filtered := make([]Record, 0, len(next.Records))
	var updated Record
	for i, rec := range next.Records {
		if rec.State == "queued" && strings.HasPrefix(rec.Notice.ID, prefix) {
			if i == matchIdx {
				updated = Record{
					Notice:   notice,
					Digest:   digest,
					Sequence: uint64(len(filtered) + 1),
					State:    "queued",
				}
				filtered = append(filtered, updated)
			}
			continue
		}
		rec.Sequence = uint64(len(filtered) + 1)
		filtered = append(filtered, rec)
	}
	next.Records = filtered
	if err := h.persistLocked(next); err != nil {
		h.mu.Unlock()
		return Record{}, err
	}
	h.mu.Unlock()
	h.wake()
	return updated, nil
}
