//go:build darwin || linux

package sessionhost

import (
	"bytes"
	"errors"
	"os"
	"os/exec"
	"strings"
	"sync"
	"syscall"
)

// WinSize is a terminal window size in character cells.
type WinSize struct {
	Rows uint16
	Cols uint16
}

// TermState is a snapshot of a terminal's original termios settings, as
// returned by MakeRaw and consumed by RestoreTerm.
type TermState struct {
	termios syscall.Termios
}

// StartPTYCommand starts command on a fresh pseudo-terminal as the leader of a
// new session with that terminal as its controlling terminal. A nil env
// inherits the current process environment; TERM and COLORTERM are defaulted
// when absent. The caller owns master and must Wait on cmd.
func StartPTYCommand(workDir string, command []string, env []string, rows, cols uint16) (master *os.File, cmd *exec.Cmd, err error) {
	if len(command) == 0 || command[0] == "" {
		return nil, nil, errors.New("empty_command")
	}
	master, slave, err := OpenPTY(rows, cols)
	if err != nil {
		return nil, nil, err
	}
	cmd = exec.Command(command[0], command[1:]...)
	cmd.Stdin = slave
	cmd.Stdout = slave
	cmd.Stderr = slave
	cmd.Dir = workDir
	cmd.Env = ptyEnv(env)
	// Ctty is a descriptor number in the child: 0 is the slave (stdin).
	cmd.SysProcAttr = &syscall.SysProcAttr{Setsid: true, Setctty: true, Ctty: 0}
	if err = cmd.Start(); err != nil {
		_ = slave.Close()
		_ = master.Close()
		return nil, nil, err
	}
	// The parent must not hold the slave, or the master never reports EOF.
	_ = slave.Close()
	return master, cmd, nil
}

func ptyEnv(env []string) []string {
	if env == nil {
		env = os.Environ()
	}
	out := append([]string(nil), env...)
	has := func(key string) bool {
		for _, kv := range out {
			if strings.HasPrefix(kv, key+"=") {
				return true
			}
		}
		return false
	}
	if !has("TERM") {
		out = append(out, "TERM=xterm-256color")
	}
	if !has("COLORTERM") {
		out = append(out, "COLORTERM=truecolor")
	}
	return out
}

const defaultRingCapacity = 256 << 10

// escState tracks just enough of the escape-sequence grammar to know whether a
// byte position lies inside a sequence.
type escState uint8

const (
	escGround    escState = iota
	escStart              // after ESC
	escInter              // after ESC and an intermediate byte
	escCSI                // inside CSI
	escOSC                // inside OSC; ends with BEL or ST
	escString             // inside DCS, SOS, PM or APC; ends with ST
	escStringEsc          // ESC seen inside OSC or a control string
)

func (s escState) next(b byte) escState {
	switch {
	case b == 0x18 || b == 0x1a: // CAN, SUB abort any sequence
		return escGround
	case s == escOSC || s == escString:
		if b == 0x1b {
			return escStringEsc
		}
		if b == 0x07 && s == escOSC {
			return escGround
		}
		return s
	case b == 0x1b:
		return escStart
	case s == escGround || b < 0x20 || b == 0x7f:
		return s // C0 controls inside a sequence do not end it
	case s == escStart || s == escStringEsc:
		switch {
		case b == '[':
			return escCSI
		case b == ']':
			return escOSC
		case b == 'P' || b == 'X' || b == '^' || b == '_':
			return escString
		case b >= 0x20 && b <= 0x2f:
			return escInter
		}
		return escGround
	case s == escInter:
		if b >= 0x30 {
			return escGround
		}
		return s
	default: // escCSI
		if b >= 0x40 {
			return escGround
		}
		return s
	}
}

// RingBuffer is a thread-safe bounded ring of raw terminal output.
type RingBuffer struct {
	mu    sync.Mutex
	buf   []byte
	start int
	size  int
	// state and lastDropped describe the discarded prefix of the stream.
	state       escState
	lastDropped byte
	dropped     bool
}

// NewRingBuffer returns a ring holding at most capacity bytes; a capacity of
// zero or less selects 256 KiB.
func NewRingBuffer(capacity int) *RingBuffer {
	if capacity <= 0 {
		capacity = defaultRingCapacity
	}
	return &RingBuffer{buf: make([]byte, capacity)}
}

// Write appends p, discarding the oldest bytes once the ring is full.
func (r *RingBuffer) Write(p []byte) {
	r.mu.Lock()
	defer r.mu.Unlock()
	for _, b := range p {
		if r.size < len(r.buf) {
			r.buf[(r.start+r.size)%len(r.buf)] = b
			r.size++
			continue
		}
		old := r.buf[r.start]
		r.state = r.state.next(old)
		r.lastDropped, r.dropped = old, true
		r.buf[r.start] = b
		r.start = (r.start + 1) % len(r.buf)
	}
}

// Bytes returns a copy of the retained bytes. Once data has been discarded the
// result starts after a newline that is outside any escape sequence, so replay
// never begins mid-line or mid-sequence; it is empty if there is no such point.
func (r *RingBuffer) Bytes() []byte {
	r.mu.Lock()
	defer r.mu.Unlock()
	out := make([]byte, 0, r.size)
	end := r.start + r.size
	if end <= len(r.buf) {
		out = append(out, r.buf[r.start:end]...)
	} else {
		out = append(out, r.buf[r.start:]...)
		out = append(out, r.buf[:end-len(r.buf)]...)
	}
	if !r.dropped || (r.lastDropped == '\n' && r.state == escGround) {
		return out
	}
	state := r.state
	for i, b := range out {
		state = state.next(b)
		if b == '\n' && state == escGround {
			return bytes.Clone(out[i+1:])
		}
	}
	return []byte{}
}

// ParseDetachKey maps a detach-key specification to its prefix byte.
func ParseDetachKey(spec string) (prefix byte, enabled bool, err error) {
	switch spec {
	case "", "ctrl-]":
		return 0x1d, true, nil
	case "ctrl-b":
		return 0x02, true, nil
	case "ctrl-a":
		return 0x01, true, nil
	case `ctrl-\`:
		return 0x1c, true, nil
	case "none", "off":
		return 0, false, nil
	}
	return 0, false, errors.New("invalid_detach_key")
}

// DetachFilter recognizes the "<prefix> d" detach chord in a keyboard stream.
// It is not safe for concurrent use.
type DetachFilter struct {
	prefix  byte
	enabled bool
	pending bool
}

// NewDetachFilter returns a filter for the given prefix byte.
func NewDetachFilter(prefix byte, enabled bool) *DetachFilter {
	return &DetachFilter{prefix: prefix, enabled: enabled}
}

// Feed returns the bytes to forward to the terminal. When detached is true,
// forward holds only what preceded the chord and the rest of in is discarded.
// A prefix at the end of in is held until the next call.
func (f *DetachFilter) Feed(in []byte) (forward []byte, detached bool) {
	if !f.enabled {
		return bytes.Clone(in), false
	}
	forward = make([]byte, 0, len(in)+1)
	for _, b := range in {
		switch {
		case f.pending:
			f.pending = false
			switch b {
			case 'd', 'D':
				return forward, true
			case f.prefix:
				forward = append(forward, f.prefix)
			default:
				forward = append(forward, f.prefix, b)
			}
		case b == f.prefix:
			f.pending = true
		default:
			forward = append(forward, b)
		}
	}
	return forward, false
}
