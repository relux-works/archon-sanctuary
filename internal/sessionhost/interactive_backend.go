package sessionhost

import (
	"bytes"
	"context"
	"errors"
	"strconv"
	"strings"
)

const (
	BackendTmux   = "tmux"
	BackendNative = "native"

	DefaultInteractiveScrollbackLines = 50000
	MinInteractiveScrollbackLines     = 100
	MaxInteractiveScrollbackLines     = 500000

	minScrollbackRingBytes = 64 << 10 // 64 KiB
	maxScrollbackRingBytes = 16 << 20 // 16 MiB
	scrollbackBytesPerLine = 320

	ScrollModeNative      = "native"
	ScrollModePassthrough = "passthrough"

	DefaultInteractiveDetachKey = "ctrl-] d"
)

// ValidInteractiveBackend validates and normalizes an interactive backend name.
// Empty defaults to "native"; any unrecognized value fails closed.
func ValidInteractiveBackend(v string) (string, error) {
	switch strings.ToLower(strings.TrimSpace(v)) {
	case "", BackendNative:
		return BackendNative, nil
	case BackendTmux:
		return BackendTmux, nil
	default:
		return "", errors.New("unsupported_interactive_backend")
	}
}

// ResolveInteractiveBackend resolves the effective interactive backend using
// strict precedence: explicit override > persisted session state > global config > "native".
func ResolveInteractiveBackend(override, sessionState, globalFeature string) (string, error) {
	for _, candidate := range []string{override, sessionState, globalFeature} {
		if strings.TrimSpace(candidate) != "" {
			return ValidInteractiveBackend(candidate)
		}
	}
	return BackendNative, nil
}

// ValidInteractiveScrollbackLines validates a scrollback line limit.
// Zero defaults to 50000 lines; negative or out-of-range values fail closed.
func ValidInteractiveScrollbackLines(n int) (int, error) {
	if n == 0 {
		return DefaultInteractiveScrollbackLines, nil
	}
	if n < MinInteractiveScrollbackLines || n > MaxInteractiveScrollbackLines {
		return 0, errors.New("unsupported_interactive_scrollback_lines")
	}
	return n, nil
}

// ResolveInteractiveScrollbackLines resolves the effective scrollback line count
// using strict precedence: explicit override > persisted session state > global config > 50000.
func ResolveInteractiveScrollbackLines(override, sessionState, globalFeature int) (int, error) {
	for _, candidate := range []int{override, sessionState, globalFeature} {
		if candidate != 0 {
			return ValidInteractiveScrollbackLines(candidate)
		}
	}
	return DefaultInteractiveScrollbackLines, nil
}

// ScrollbackRingBytes maps a scrollback line count to a bounded byte capacity
// between 64 KiB and 16 MiB (~15.26 MiB for the default 50,000 lines).
func ScrollbackRingBytes(lines int) int {
	n, err := ValidInteractiveScrollbackLines(lines)
	if err != nil {
		n = DefaultInteractiveScrollbackLines
	}
	capBytes := n * scrollbackBytesPerLine
	if capBytes < minScrollbackRingBytes {
		return minScrollbackRingBytes
	}
	if capBytes > maxScrollbackRingBytes {
		return maxScrollbackRingBytes
	}
	return capBytes
}

// ValidInteractiveScrollMode validates and normalizes the native attach scroll
// mode: "native" (default — preserves outer terminal scrollback and trackpad
// scroll while Up/Down arrows stay prompt history) or "passthrough" (raw app
// alternate-screen & mouse events).
func ValidInteractiveScrollMode(v string) (string, error) {
	switch strings.ToLower(strings.TrimSpace(v)) {
	case "", ScrollModeNative:
		return ScrollModeNative, nil
	case ScrollModePassthrough:
		return ScrollModePassthrough, nil
	default:
		return "", errors.New("unsupported_interactive_scroll_mode")
	}
}

// ResolveInteractiveScrollMode resolves the effective scroll mode using strict
// precedence: explicit override > persisted session state > global config > "native".
func ResolveInteractiveScrollMode(override, sessionState, globalFeature string) (string, error) {
	for _, candidate := range []string{override, sessionState, globalFeature} {
		if strings.TrimSpace(candidate) != "" {
			return ValidInteractiveScrollMode(candidate)
		}
	}
	return ScrollModeNative, nil
}

// DetachChord describes a parsed two-key detach chord (e.g. "ctrl-] d" or "ctrl-p ctrl-q").
type DetachChord struct {
	Prefix     byte
	Second     byte
	Enabled    bool
	Normalized string
}

func parseCtrlToken(tok string) (byte, string, bool) {
	t := strings.ToLower(strings.TrimSpace(tok))
	if !strings.HasPrefix(t, "ctrl-") || len(t) != 6 {
		return 0, "", false
	}
	ch := t[5]
	switch {
	case ch >= 'a' && ch <= 'z':
		return ch - 'a' + 1, "ctrl-" + string(ch), true
	case ch == '[':
		return 0x1b, "ctrl-[", true
	case ch == '\\':
		return 0x1c, `ctrl-\`, true
	case ch == ']':
		return 0x1d, "ctrl-]", true
	case ch == '^':
		return 0x1e, "ctrl-^", true
	case ch == '_':
		return 0x1f, "ctrl-_", true
	default:
		return 0, "", false
	}
}

// ParseDetachChord parses a detach key specification such as "ctrl-] d",
// "ctrl-b d", "ctrl-a x", "ctrl-p ctrl-q", single-prefix shorthand ("ctrl-]",
// "ctrl-b", "ctrl-a", "ctrl-\"), or "none"/"off". Unrecognized specs fail closed.
func ParseDetachChord(spec string) (DetachChord, error) {
	trimmed := strings.TrimSpace(spec)
	if trimmed == "" {
		return DetachChord{Prefix: 0x1d, Second: 'd', Enabled: true, Normalized: DefaultInteractiveDetachKey}, nil
	}
	lower := strings.ToLower(trimmed)
	if lower == "none" || lower == "off" {
		return DetachChord{Enabled: false, Normalized: "none"}, nil
	}
	parts := strings.Fields(lower)
	if len(parts) < 1 || len(parts) > 2 {
		return DetachChord{}, errors.New("invalid_detach_key")
	}
	prefix, normPrefix, ok := parseCtrlToken(parts[0])
	if !ok {
		return DetachChord{}, errors.New("invalid_detach_key")
	}
	if len(parts) == 1 {
		return DetachChord{Prefix: prefix, Second: 'd', Enabled: true, Normalized: normPrefix + " d"}, nil
	}
	if sec, normSec, ok := parseCtrlToken(parts[1]); ok {
		return DetachChord{Prefix: prefix, Second: sec, Enabled: true, Normalized: normPrefix + " " + normSec}, nil
	}
	if len(parts[1]) == 1 && parts[1][0] >= 0x21 && parts[1][0] <= 0x7e {
		return DetachChord{Prefix: prefix, Second: parts[1][0], Enabled: true, Normalized: normPrefix + " " + parts[1]}, nil
	}
	return DetachChord{}, errors.New("invalid_detach_key")
}

// ValidInteractiveDetachKey validates and normalizes a detach key chord string.
func ValidInteractiveDetachKey(v string) (string, error) {
	chord, err := ParseDetachChord(v)
	if err != nil {
		return "", err
	}
	return chord.Normalized, nil
}

// ResolveInteractiveDetachKey resolves the effective detach chord using strict
// precedence: explicit override > persisted session state > global config > "ctrl-] d".
func ResolveInteractiveDetachKey(override, sessionState, globalFeature string) (string, error) {
	for _, candidate := range []string{override, sessionState, globalFeature} {
		if strings.TrimSpace(candidate) != "" {
			return ValidInteractiveDetachKey(candidate)
		}
	}
	return DefaultInteractiveDetachKey, nil
}

// ScrollModeFilter filters DEC private mode set/reset escape sequences
// (CSI ? Pm h / l) when scroll mode is "native", stripping alternate-screen
// (?47, ?1047, ?1049) and mouse-tracking/alternate-scroll (?1000, ?1002, ?1003,
// ?1005, ?1006, ?1007, ?1015, ?1016) modes while preserving all other modes
// (e.g. ?25 cursor visibility, ?2004 bracketed paste). In "passthrough" mode,
// bytes pass through unmodified. Not safe for concurrent use.
type ScrollModeFilter struct {
	mode    string
	pending []byte
}

func NewScrollModeFilter(mode string) *ScrollModeFilter {
	norm, err := ValidInteractiveScrollMode(mode)
	if err != nil {
		norm = ScrollModeNative
	}
	return &ScrollModeFilter{mode: norm}
}

func isBlockedNativeScrollModeParam(mode int) bool {
	switch mode {
	case 47, 1047, 1049, // alternate screen buffers (disable native scrollback)
		1000, 1002, 1003, 1005, 1006, 1007, 1015, 1016: // mouse / wheel tracking & alt-scroll
		return true
	default:
		return false
	}
}

func (f *ScrollModeFilter) Filter(in []byte) []byte {
	if f == nil || f.mode == ScrollModePassthrough || len(in) == 0 {
		return in
	}
	out := make([]byte, 0, len(in)+len(f.pending))
	i := 0
	for i < len(in) {
		if len(f.pending) == 0 {
			escIdx := bytes.IndexByte(in[i:], 0x1b)
			if escIdx < 0 {
				out = append(out, in[i:]...)
				break
			}
			out = append(out, in[i:i+escIdx]...)
			f.pending = append(f.pending, 0x1b)
			i += escIdx + 1
			continue
		}
		b := in[i]
		i++
		switch len(f.pending) {
		case 1:
			if b == '[' {
				f.pending = append(f.pending, b)
			} else {
				out = append(out, f.pending...)
				f.pending = f.pending[:0]
				if b == 0x1b {
					f.pending = append(f.pending, b)
				} else {
					out = append(out, b)
				}
			}
		case 2:
			if b == '?' {
				f.pending = append(f.pending, b)
			} else {
				out = append(out, f.pending...)
				f.pending = f.pending[:0]
				if b == 0x1b {
					f.pending = append(f.pending, b)
				} else {
					out = append(out, b)
				}
			}
		default:
			if ((b >= '0' && b <= '9') || b == ';') && len(f.pending) < 64 {
				f.pending = append(f.pending, b)
				continue
			}
			if (b == 'h' || b == 'l') && len(f.pending) > 3 {
				params := strings.Split(string(f.pending[3:]), ";")
				kept := make([]string, 0, len(params))
				blockedAny := false
				for _, p := range params {
					if p == "" {
						continue
					}
					n, err := strconv.Atoi(p)
					if err == nil && isBlockedNativeScrollModeParam(n) {
						blockedAny = true
						continue
					}
					kept = append(kept, p)
				}
				if !blockedAny {
					out = append(out, f.pending...)
					out = append(out, b)
				} else if len(kept) > 0 {
					out = append(out, '\x1b', '[', '?')
					out = append(out, strings.Join(kept, ";")...)
					out = append(out, b)
				}
				f.pending = f.pending[:0]
				continue
			}
			out = append(out, f.pending...)
			f.pending = f.pending[:0]
			if b == 0x1b {
				f.pending = append(f.pending, b)
			} else {
				out = append(out, b)
			}
		}
	}
	return out
}

func (f *ScrollModeFilter) Flush() []byte {
	if f == nil || len(f.pending) == 0 {
		return nil
	}
	out := bytes.Clone(f.pending)
	f.pending = f.pending[:0]
	return out
}

// InteractiveStartSpec describes an interactive terminal workload launched
// through an InteractiveBackend without coupling to any specific multiplexer.
type InteractiveStartSpec struct {
	SessionID       string
	WorkDir         string
	Command         []string
	Env             []string
	Rows            uint16
	Cols            uint16
	ScrollbackLines int
}

// InteractiveBackend decouples interactive terminal lifecycle, screen capture,
// Tier 2 message delivery, and window sizing from any specific multiplexer
// implementation (`tmux` vs Sanctuary-owned `native` PTY).
type InteractiveBackend interface {
	Name() string
	Start(ctx context.Context, spec InteractiveStartSpec) error
	Stop(ctx context.Context, sessionID string) error
	IsAlive(ctx context.Context, sessionID string) bool
	ProcessPID(ctx context.Context, sessionID string) int
	CaptureScreen(ctx context.Context, sessionID string) (string, error)
	PasteMessage(ctx context.Context, sessionID, bufferID, payload string) error
	SendKeys(ctx context.Context, sessionID, payload string) error
	Resize(ctx context.Context, sessionID string, rows, cols uint16) error
}

// InteractiveAttachHandle represents one live bidirectional attach client
// connected to a StreamAttachableBackend's PTY stream.
type InteractiveAttachHandle interface {
	ReplaySnapshot() []byte
	Output() <-chan []byte
	WriteInput(data []byte) error
	Resize(rows, cols uint16) error
	Close() error
}

// StreamAttachableBackend is implemented by interactive backends (such as
// `native`) that stream raw bidirectional PTY bytes over host.sock or TLS 1.3.
type StreamAttachableBackend interface {
	InteractiveBackend
	AttachStream(sessionID string, rows, cols uint16) (InteractiveAttachHandle, error)
}
