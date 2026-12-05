package sessionhost

import (
	"context"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"slices"
	"strings"
	"time"
)

const (
	ModeHeadless    = "headless"
	ModeInteractive = "interactive"

	AccessLocked = "locked"
	AccessLocal  = "local"
	AccessRemote = "remote"
)

type UnstuckEvent struct {
	RuleID    string `json:"rule_id"`
	Action    string `json:"action"`
	Payload   string `json:"payload"`
	Attempt   int    `json:"attempt"`
	Timestamp string `json:"timestamp"`
}

// TmuxDriver abstracts detached tmux session management for interactive mode
// and live headless <-> interactive mode switching.
type TmuxDriver interface {
	StartSession(ctx context.Context, sessionName, workDir string, command []string) error
	StopSession(ctx context.Context, sessionName string) error
	HasSession(ctx context.Context, sessionName string) bool
	CapturePane(ctx context.Context, sessionName string) (string, error)
	SendKeys(ctx context.Context, sessionName, payload string) error
}

// TmuxMessagePaster delivers arbitrary text message payloads atomically via
// tmux named buffers (load-buffer via stdin + paste-buffer -d -p) rather than
// char-by-char send-keys -l.
type TmuxMessagePaster interface {
	PasteMessage(ctx context.Context, sessionName, bufferID, payload string) error
}

func deliverTmuxMessage(ctx context.Context, drv TmuxDriver, sessionName, bufferID, payload string) error {
	if paster, ok := drv.(TmuxMessagePaster); ok {
		return paster.PasteMessage(ctx, sessionName, bufferID, payload)
	}
	return drv.SendKeys(ctx, sessionName, payload+"\n")
}

type OSTmuxDriver struct {
	SocketName string
}

func (d OSTmuxDriver) args(base ...string) []string {
	if d.SocketName != "" {
		return append([]string{"-L", d.SocketName}, base...)
	}
	return base
}

func (d OSTmuxDriver) StartSession(ctx context.Context, sessionName, workDir string, command []string) error {
	if sessionName == "" {
		return errors.New("invalid_tmux_session")
	}
	if _, err := exec.LookPath("tmux"); err != nil {
		return nil // Graceful no-op fallback when tmux binary is absent in minimal CI containers
	}
	args := d.args("new-session", "-d", "-s", sessionName)
	if workDir != "" {
		args = append(args, "-c", workDir)
	}
	if len(command) > 0 {
		args = append(args, command...)
	}
	cmd := exec.CommandContext(ctx, "tmux", args...)
	return cmd.Run()
}

func (d OSTmuxDriver) StopSession(ctx context.Context, sessionName string) error {
	if sessionName == "" {
		return nil
	}
	if _, err := exec.LookPath("tmux"); err != nil {
		return nil
	}
	cmd := exec.CommandContext(ctx, "tmux", d.args("kill-session", "-t", sessionName)...)
	_ = cmd.Run()
	return nil
}

func (d OSTmuxDriver) HasSession(ctx context.Context, sessionName string) bool {
	if sessionName == "" {
		return false
	}
	if _, err := exec.LookPath("tmux"); err != nil {
		return false
	}
	cmd := exec.CommandContext(ctx, "tmux", d.args("has-session", "-t", sessionName)...)
	return cmd.Run() == nil
}

func (d OSTmuxDriver) CapturePane(ctx context.Context, sessionName string) (string, error) {
	if _, err := exec.LookPath("tmux"); err != nil {
		return "", nil
	}
	out, err := exec.CommandContext(ctx, "tmux", d.args("capture-pane", "-p", "-t", sessionName)...).Output()
	return string(out), err
}

func sanitizeTmuxBufferID(id string) string {
	var b strings.Builder
	for i := 0; i < len(id) && b.Len() < 48; i++ {
		c := id[i]
		if (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9') || c == '.' || c == '_' || c == '-' {
			b.WriteByte(c)
		} else {
			b.WriteByte('-')
		}
	}
	if b.Len() == 0 {
		return fmt.Sprintf("%d", time.Now().UnixNano())
	}
	return b.String()
}

func hasControlKeyToken(s string) bool {
	if !strings.Contains(s, "<") || !strings.Contains(s, ">") {
		return false
	}
	lower := strings.ToLower(s)
	for _, tok := range []string{"<down>", "<up>", "<enter>", "<esc>", "<escape>", "<c-c>", "<ctrl-c>", "<c-u>", "<ctrl-u>"} {
		if strings.Contains(lower, tok) {
			return true
		}
	}
	return false
}

// PasteMessage delivers an arbitrary message payload atomically via stdin into a
// named tmux buffer (`tmux load-buffer -b sanctuary-<id> -`) and pastes it with
// bracketed paste + auto-delete (`tmux paste-buffer -d -p -b sanctuary-<id> -t <session>`),
// then settles, presses Enter, and verifies submission via CapturePane.
func (d OSTmuxDriver) PasteMessage(ctx context.Context, sessionName, bufferID, payload string) error {
	if _, err := exec.LookPath("tmux"); err != nil {
		return nil
	}
	trimmed := strings.TrimSuffix(payload, "\n")
	if trimmed != "" {
		bufName := "sanctuary-" + sanitizeTmuxBufferID(bufferID)
		loadCmd := exec.CommandContext(ctx, "tmux", d.args("load-buffer", "-b", bufName, "-")...)
		loadCmd.Stdin = strings.NewReader(trimmed)
		if err := loadCmd.Run(); err != nil {
			return err
		}
		if err := exec.CommandContext(ctx, "tmux", d.args("paste-buffer", "-d", "-p", "-b", bufName, "-t", sessionName)...).Run(); err != nil {
			_ = exec.CommandContext(ctx, "tmux", d.args("delete-buffer", "-b", bufName)...).Run()
			return err
		}
		// Allow interactive TUIs (Antigravity, Claude Code, Codex) to ingest the
		// bracketed paste cleanly before submitting with Enter.
		settle := 150*time.Millisecond + time.Duration(len(trimmed)/40)*time.Millisecond
		if settle > 450*time.Millisecond {
			settle = 450 * time.Millisecond
		}
		select {
		case <-ctx.Done():
			return ctx.Err()
		case <-time.After(settle):
		}
	}
	if err := exec.CommandContext(ctx, "tmux", d.args("send-keys", "-t", sessionName, "Enter")...).Run(); err != nil {
		return err
	}
	if probe := submitProbeSnippet(trimmed); probe != "" {
		for attempt := 0; attempt < 2; attempt++ {
			select {
			case <-ctx.Done():
				return nil
			case <-time.After(250 * time.Millisecond):
			}
			pane, err := d.CapturePane(ctx, sessionName)
			if err != nil || !promptStillHoldsSnippet(pane, probe) {
				break
			}
			if err := exec.CommandContext(ctx, "tmux", d.args("send-keys", "-t", sessionName, "Enter")...).Run(); err != nil {
				return err
			}
		}
	}
	return nil
}

// SendKeys dispatches modal/control keystrokes (e.g. "2\n", "y\n", "<Down>\n",
// "2<C-c>", "<Esc>"). Any multi-character text payload without control tokens
// is routed automatically to PasteMessage so char-by-char `send-keys -l` is
// never used for message payloads.
func (d OSTmuxDriver) SendKeys(ctx context.Context, sessionName, payload string) error {
	if _, err := exec.LookPath("tmux"); err != nil {
		return nil
	}
	sendEnter := strings.HasSuffix(payload, "\n")
	trimmed := strings.TrimSuffix(payload, "\n")
	if hasControlKeyToken(trimmed) {
		remaining := trimmed
		sentSpecial := false
		for len(remaining) > 0 {
			openIdx := strings.IndexByte(remaining, '<')
			closeIdx := -1
			if openIdx >= 0 {
				if rel := strings.IndexByte(remaining[openIdx:], '>'); rel > 0 {
					closeIdx = openIdx + rel
				}
			}
			if openIdx < 0 || closeIdx < 0 {
				if err := exec.CommandContext(ctx, "tmux", d.args("send-keys", "-t", sessionName, "-l", "--", remaining)...).Run(); err != nil {
					return err
				}
				break
			}
			if openIdx > 0 {
				lit := remaining[:openIdx]
				if err := exec.CommandContext(ctx, "tmux", d.args("send-keys", "-t", sessionName, "-l", "--", lit)...).Run(); err != nil {
					return err
				}
			}
			tok := remaining[openIdx+1 : closeIdx]
			remaining = remaining[closeIdx+1:]
			tmuxKey := ""
			switch strings.ToLower(tok) {
			case "down":
				tmuxKey = "Down"
			case "up":
				tmuxKey = "Up"
			case "enter":
				tmuxKey = "Enter"
			case "esc", "escape":
				tmuxKey = "Escape"
			case "c-c", "ctrl-c":
				time.Sleep(250 * time.Millisecond)
				tmuxKey = "C-c"
			case "c-u", "ctrl-u":
				time.Sleep(150 * time.Millisecond)
				tmuxKey = "C-u"
			}
			if tmuxKey != "" {
				sentSpecial = true
				if err := exec.CommandContext(ctx, "tmux", d.args("send-keys", "-t", sessionName, tmuxKey)...).Run(); err != nil {
					return err
				}
			}
		}
		if sendEnter {
			return exec.CommandContext(ctx, "tmux", d.args("send-keys", "-t", sessionName, "Enter")...).Run()
		}
		if sentSpecial {
			return nil
		}
	}
	if len([]rune(trimmed)) > 1 {
		return d.PasteMessage(ctx, sessionName, "", payload)
	}
	if trimmed != "" {
		if err := exec.CommandContext(ctx, "tmux", d.args("send-keys", "-t", sessionName, "-l", "--", trimmed)...).Run(); err != nil {
			return err
		}
	}
	if sendEnter || trimmed == "" {
		return exec.CommandContext(ctx, "tmux", d.args("send-keys", "-t", sessionName, "Enter")...).Run()
	}
	return nil
}

func submitProbeSnippet(trimmed string) string {
	s := strings.TrimSpace(trimmed)
	if len(s) < 12 {
		return ""
	}
	if len(s) > 28 {
		s = s[len(s)-28:]
	}
	return strings.TrimSpace(s)
}

func promptStillHoldsSnippet(pane, snippet string) bool {
	if snippet == "" || strings.TrimSpace(pane) == "" {
		return false
	}
	lines := strings.Split(strings.ReplaceAll(pane, "\r\n", "\n"), "\n")
	start := len(lines) - 30
	if start < 0 {
		start = 0
	}
	tail := lines[start:]
	promptIdx := -1
	for i := len(tail) - 1; i >= 0; i-- {
		t := strings.TrimSpace(tail[i])
		if strings.HasPrefix(t, ">") || strings.HasPrefix(t, "❯") || strings.HasPrefix(t, "›") {
			promptIdx = i
			break
		}
	}
	if promptIdx < 0 {
		return false
	}
	for _, line := range tail[promptIdx:] {
		if strings.Contains(line, snippet) {
			return true
		}
	}
	return false
}

// BuildResumeCommand constructs the CLI invocation to resume an existing NativeSession ID.
func BuildResumeCommand(harness, nativeSession string) []string {
	h := strings.ToLower(strings.TrimSpace(harness))
	switch {
	case h == "codex":
		return []string{"codex", "resume", nativeSession}
	case strings.HasPrefix(h, "claude"):
		return []string{"claude", "--resume", nativeSession}
	case h == "agy":
		return []string{"agy", "--resume", nativeSession}
	case h == "kimi":
		return []string{"kimi", "--resume", nativeSession}
	default:
		return []string{h, "--resume", nativeSession}
	}
}

// AttachTmuxInteractive attaches the current terminal stdio to the managed tmux session.
func AttachTmuxInteractive(sessionName string) error {
	if sessionName == "" {
		return errors.New("invalid_tmux_session")
	}
	cmd := exec.Command("tmux", "attach-session", "-t", sessionName)
	cmd.Stdin = os.Stdin
	cmd.Stdout = os.Stdout
	cmd.Stderr = os.Stderr
	return cmd.Run()
}

func (h *Host) resolveNativeSessionLocked() string {
	if h.state.NativeSession != "" {
		return h.state.NativeSession
	}
	if h.state.Protocol != nil && h.state.Protocol.View.NativeSession != "" {
		return h.state.Protocol.View.NativeSession
	}
	for i := len(h.state.Records) - 1; i >= 0; i-- {
		if h.state.Records[i].NativeSession != "" {
			return h.state.Records[i].NativeSession
		}
	}
	return fmt.Sprintf("sess-%s", h.state.Execution)
}

// SwitchMode transitions a live session between "headless" and "interactive"
// on the fly while preserving NativeSession (--resume <session_id>) and incrementing Epoch.
func (h *Host) SwitchMode(ctx context.Context, targetMode string) (State, error) {
	return h.SwitchModeWithBackend(ctx, targetMode, "")
}

// SwitchModeWithBackend transitions a live session between "headless" and
// "interactive", optionally overriding the InteractiveBackend ("tmux" | "native").
func (h *Host) SwitchModeWithBackend(ctx context.Context, targetMode, backendOverride string) (State, error) {
	if targetMode != ModeHeadless && targetMode != ModeInteractive {
		return State{}, errors.New("unsupported_execution_mode")
	}
	if ctx == nil || ctx.Err() != nil {
		return State{}, errors.New("context_invalid")
	}
	var resolvedBackend string
	if strings.TrimSpace(backendOverride) != "" {
		var err error
		resolvedBackend, err = ValidInteractiveBackend(backendOverride)
		if err != nil {
			return State{}, err
		}
	}
	h.mu.Lock()
	if h.ctx.Err() != nil || h.err != nil {
		h.mu.Unlock()
		return State{}, errors.New("host_unavailable")
	}
	if h.state.StopRequested || h.state.SecurityStopped {
		h.mu.Unlock()
		return State{}, errors.New("session_stopped")
	}
	if h.state.AccessMode == AccessLocked || (h.state.Features != nil && !h.state.Features.LiveModeSwitch) {
		h.mu.Unlock()
		return State{}, ErrAccessLocked
	}
	if resolvedBackend == "" {
		resolvedBackend = h.effectiveInteractiveBackendLocked()
	}
	backend := h.backendForNameLocked(resolvedBackend)
	nativeSess := h.resolveNativeSessionLocked()
	sessID := h.interactiveSessionIDForLocked(resolvedBackend)
	workDir := h.cfg.Workspace
	adapter := h.state.Adapter
	h.mu.Unlock()

	callCtx, cancel := context.WithTimeout(ctx, h.cfg.IOTimeout)
	defer cancel()

	var nativePID int
	if targetMode == ModeInteractive {
		resumeCmd := BuildResumeCommand(adapter, nativeSess)
		if err := backend.Start(callCtx, InteractiveStartSpec{
			SessionID:       sessID,
			WorkDir:         workDir,
			Command:         resumeCmd,
			ScrollbackLines: h.effectiveScrollbackLines(),
		}); err != nil {
			if resolvedBackend == BackendNative {
				return State{}, errors.New("native_start_failed")
			}
			return State{}, errors.New("tmux_start_failed")
		}
		if resolvedBackend == BackendNative {
			nativePID = backend.ProcessPID(callCtx, sessID)
		}
	} else {
		if err := backend.Stop(callCtx, sessID); err != nil {
			if resolvedBackend == BackendNative {
				return State{}, errors.New("native_stop_failed")
			}
			return State{}, errors.New("tmux_stop_failed")
		}
	}

	h.mu.Lock()
	defer h.mu.Unlock()
	next := cloneState(h.state)
	next.Epoch++
	next.Mode = targetMode
	next.NativeSession = nativeSess
	if resolvedBackend != "" {
		next.InteractiveBackend = resolvedBackend
		h.backend = backend
	}
	if targetMode == ModeInteractive {
		if resolvedBackend == BackendTmux {
			next.TmuxSession = sessID
		}
		if nativePID > 0 {
			h.runnerPID = nativePID
			next.RunnerPID = nativePID
			next.RunnerStartedAt = processStartedAtToken(nativePID)
		}
	}
	if err := h.persistLocked(next); err != nil {
		return State{}, err
	}
	pub := debugPublicState(cloneState(h.state), time.Now())
	pub.InteractiveBackend = h.effectiveInteractiveBackendLocked()
	return pub, nil
}

// StartInteractive launches an interactive workload directly on the active
// InteractiveBackend (e.g. `native` PTY multiplexer on `haligward-sanctuary start --mode interactive`).
func (h *Host) StartInteractive(ctx context.Context, spec InteractiveStartSpec) (int, error) {
	if ctx == nil || ctx.Err() != nil {
		return 0, errors.New("context_invalid")
	}
	h.mu.Lock()
	if h.ctx.Err() != nil || h.err != nil {
		h.mu.Unlock()
		return 0, errors.New("host_unavailable")
	}
	backendName := h.effectiveInteractiveBackendLocked()
	backend := h.interactiveBackendLocked()
	if spec.SessionID == "" {
		spec.SessionID = h.interactiveSessionIDForLocked(backendName)
	}
	if spec.WorkDir == "" {
		spec.WorkDir = h.cfg.Workspace
	}
	if spec.ScrollbackLines == 0 {
		spec.ScrollbackLines = h.effectiveScrollbackLinesLocked()
	}
	h.mu.Unlock()

	if err := backend.Start(ctx, spec); err != nil {
		return 0, err
	}
	pid := backend.ProcessPID(ctx, spec.SessionID)
	if pid > 0 {
		h.SetRunnerPID(pid)
	}
	return pid, nil
}

func (h *Host) tmuxDriver() TmuxDriver {
	if h.cfg.Tmux != nil {
		return h.cfg.Tmux
	}
	return OSTmuxDriver{}
}

func (h *Host) effectiveInteractiveBackendLocked() string {
	// Preserve legacy tmux callers that explicitly supply a TmuxSession or
	// TmuxDriver without specifying InteractiveBackend.
	if strings.TrimSpace(h.state.InteractiveBackend) == "" && strings.TrimSpace(h.cfg.InteractiveBackend) == "" && (h.cfg.Tmux != nil || strings.TrimSpace(h.cfg.TmuxSession) != "") {
		return BackendTmux
	}
	featBackend := ""
	if h.state.Features != nil {
		featBackend = h.state.Features.InteractiveBackend
	}
	name, err := ResolveInteractiveBackend(h.state.InteractiveBackend, h.cfg.InteractiveBackend, featBackend)
	if err != nil {
		return BackendNative
	}
	return name
}

func (h *Host) EffectiveInteractiveBackend() string {
	h.mu.Lock()
	defer h.mu.Unlock()
	return h.effectiveInteractiveBackendLocked()
}

func (h *Host) effectiveScrollbackLinesLocked() int {
	featLines := 0
	if h.state.Features != nil {
		featLines = h.state.Features.InteractiveScrollbackLines
	}
	n, err := ResolveInteractiveScrollbackLines(h.state.InteractiveScrollbackLines, h.cfg.InteractiveScrollbackLines, featLines)
	if err != nil {
		return DefaultInteractiveScrollbackLines
	}
	return n
}

func (h *Host) effectiveScrollbackLines() int {
	h.mu.Lock()
	defer h.mu.Unlock()
	return h.effectiveScrollbackLinesLocked()
}

func (h *Host) interactiveSessionIDForLocked(backendName string) string {
	if backendName == BackendTmux {
		if h.state.TmuxSession != "" {
			return h.state.TmuxSession
		}
		return "curator-" + h.state.Execution
	}
	if h.state.TmuxSession != "" {
		return h.state.TmuxSession
	}
	return "sanctuary-" + h.state.Execution
}

func (h *Host) InteractiveSessionID() string {
	h.mu.Lock()
	defer h.mu.Unlock()
	return h.interactiveSessionIDForLocked(h.effectiveInteractiveBackendLocked())
}

func (h *Host) isInteractiveActiveLocked() bool {
	if h.state.Mode != ModeInteractive {
		return false
	}
	if h.effectiveInteractiveBackendLocked() == BackendNative {
		return true
	}
	return h.state.TmuxSession != ""
}

func (h *Host) backendForNameLocked(name string) InteractiveBackend {
	if h.backend != nil && h.backend.Name() == name {
		return h.backend
	}
	if h.cfg.Backend != nil && h.cfg.Backend.Name() == name {
		return h.cfg.Backend
	}
	if name == BackendNative {
		return newNativeInteractiveBackend()
	}
	return NewTmuxBackend(h.tmuxDriver())
}

func (h *Host) interactiveBackendLocked() InteractiveBackend {
	if h.backend != nil {
		return h.backend
	}
	name := h.effectiveInteractiveBackendLocked()
	h.backend = h.backendForNameLocked(name)
	return h.backend
}

func (h *Host) InteractiveBackend() InteractiveBackend {
	h.mu.Lock()
	defer h.mu.Unlock()
	return h.interactiveBackendLocked()
}

var newNativeInteractiveBackend = func() InteractiveBackend {
	return NewTmuxBackend(nil)
}

func (h *Host) recordUnstuckLocked(next *State, ev UnstuckEvent) {
	next.UnstuckEvents = append(slices.Clone(next.UnstuckEvents), ev)
	if len(next.UnstuckEvents) > 16 {
		next.UnstuckEvents = next.UnstuckEvents[len(next.UnstuckEvents)-16:]
	}
}
