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

func (d OSTmuxDriver) SendKeys(ctx context.Context, sessionName, payload string) error {
	if _, err := exec.LookPath("tmux"); err != nil {
		return nil
	}
	sendEnter := strings.HasSuffix(payload, "\n")
	trimmed := strings.TrimSuffix(payload, "\n")
	if strings.Contains(trimmed, "<") && strings.Contains(trimmed, ">") {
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
	if trimmed != "" {
		if err := exec.CommandContext(ctx, "tmux", d.args("send-keys", "-t", sessionName, "-l", "--", trimmed)...).Run(); err != nil {
			return err
		}
		if sendEnter && len(trimmed) > 8 {
			time.Sleep(60 * time.Millisecond)
		}
	}
	if sendEnter || trimmed == "" {
		return exec.CommandContext(ctx, "tmux", d.args("send-keys", "-t", sessionName, "Enter")...).Run()
	}
	return nil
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

// SwitchMode transitions a live session between "headless" and "interactive" (tmux)
// on the fly while preserving NativeSession (--resume <session_id>) and incrementing Epoch.
func (h *Host) SwitchMode(ctx context.Context, targetMode string) (State, error) {
	if targetMode != ModeHeadless && targetMode != ModeInteractive {
		return State{}, errors.New("unsupported_execution_mode")
	}
	if ctx == nil || ctx.Err() != nil {
		return State{}, errors.New("context_invalid")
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
	currentMode := h.state.Mode
	if currentMode == "" {
		currentMode = ModeHeadless
	}
	nativeSess := h.resolveNativeSessionLocked()
	tmuxName := h.state.TmuxSession
	if tmuxName == "" {
		tmuxName = "curator-" + h.state.Execution
	}
	tmuxDrv := h.tmuxDriver()
	workDir := h.cfg.Workspace
	adapter := h.state.Adapter
	h.mu.Unlock()

	callCtx, cancel := context.WithTimeout(ctx, h.cfg.IOTimeout)
	defer cancel()

	if targetMode == ModeInteractive {
		resumeCmd := BuildResumeCommand(adapter, nativeSess)
		if err := tmuxDrv.StartSession(callCtx, tmuxName, workDir, resumeCmd); err != nil {
			return State{}, errors.New("tmux_start_failed")
		}
	} else {
		if err := tmuxDrv.StopSession(callCtx, tmuxName); err != nil {
			return State{}, errors.New("tmux_stop_failed")
		}
	}

	h.mu.Lock()
	defer h.mu.Unlock()
	next := cloneState(h.state)
	next.Epoch++
	next.Mode = targetMode
	next.NativeSession = nativeSess
	if targetMode == ModeInteractive {
		next.TmuxSession = tmuxName
	}
	if err := h.persistLocked(next); err != nil {
		return State{}, err
	}
	return debugPublicState(cloneState(h.state), time.Now()), nil
}

func (h *Host) tmuxDriver() TmuxDriver {
	if h.cfg.Tmux != nil {
		return h.cfg.Tmux
	}
	return OSTmuxDriver{}
}

func (h *Host) recordUnstuckLocked(next *State, ev UnstuckEvent) {
	next.UnstuckEvents = append(slices.Clone(next.UnstuckEvents), ev)
	if len(next.UnstuckEvents) > 16 {
		next.UnstuckEvents = next.UnstuckEvents[len(next.UnstuckEvents)-16:]
	}
}
