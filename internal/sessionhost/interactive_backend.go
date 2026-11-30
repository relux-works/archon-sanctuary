package sessionhost

import (
	"context"
	"errors"
	"strings"
)

const (
	BackendTmux   = "tmux"
	BackendNative = "native"
)

// ValidInteractiveBackend validates and normalizes an interactive backend name.
// Empty defaults to "tmux"; any unrecognized value fails closed.
func ValidInteractiveBackend(v string) (string, error) {
	switch strings.ToLower(strings.TrimSpace(v)) {
	case "", BackendTmux:
		return BackendTmux, nil
	case BackendNative:
		return BackendNative, nil
	default:
		return "", errors.New("unsupported_interactive_backend")
	}
}

// ResolveInteractiveBackend resolves the effective interactive backend using
// strict precedence: explicit override > persisted session state > global config > "tmux".
func ResolveInteractiveBackend(override, sessionState, globalFeature string) (string, error) {
	for _, candidate := range []string{override, sessionState, globalFeature} {
		if strings.TrimSpace(candidate) != "" {
			return ValidInteractiveBackend(candidate)
		}
	}
	return BackendTmux, nil
}

// InteractiveStartSpec describes an interactive terminal workload launched
// through an InteractiveBackend without coupling to any specific multiplexer.
type InteractiveStartSpec struct {
	SessionID string
	WorkDir   string
	Command   []string
	Env       []string
	Rows      uint16
	Cols      uint16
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
