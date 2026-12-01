//go:build darwin || linux

package sessionhost

import (
	"bytes"
	"context"
	"errors"
	"os"
	"os/exec"
	"strings"
	"sync"
	"syscall"
	"time"
)

func init() {
	newNativeInteractiveBackend = func() InteractiveBackend {
		return NewNativeBackend()
	}
}

// NativeBackend is a Sanctuary-owned PTY multiplexer implementing
// InteractiveBackend and StreamAttachableBackend with zero tmux dependency.
type NativeBackend struct {
	mu       sync.Mutex
	sessions map[string]*nativePTYSession
}

func NewNativeBackend() *NativeBackend {
	return &NativeBackend{
		sessions: make(map[string]*nativePTYSession),
	}
}

func (b *NativeBackend) Name() string { return BackendNative }

type nativeAttachClient struct {
	id     uint64
	sess   *nativePTYSession
	replay []byte
	out    chan []byte
	once   sync.Once
}

func (c *nativeAttachClient) ReplaySnapshot() []byte { return c.replay }
func (c *nativeAttachClient) Output() <-chan []byte  { return c.out }

func (c *nativeAttachClient) WriteInput(data []byte) error {
	return c.sess.writeAll(data)
}

func (c *nativeAttachClient) Resize(rows, cols uint16) error {
	return c.sess.resize(rows, cols)
}

func (c *nativeAttachClient) Close() error {
	c.once.Do(func() {
		c.sess.unregisterClient(c.id)
	})
	return nil
}

type nativePTYSession struct {
	id      string
	master  *os.File
	cmd     *exec.Cmd
	pid     int
	screen  *VTScreen
	replay  *RingBuffer
	writeMu sync.Mutex

	mu          sync.Mutex
	exited      bool
	masterClose sync.Once
	done        chan struct{}
	nextClient  uint64
	clients     map[uint64]*nativeAttachClient
}

func (b *NativeBackend) Start(_ context.Context, spec InteractiveStartSpec) error {
	if strings.TrimSpace(spec.SessionID) == "" {
		return errors.New("invalid_native_session")
	}
	if len(spec.Command) == 0 || strings.TrimSpace(spec.Command[0]) == "" {
		return errors.New("empty_command")
	}
	rows, cols := spec.Rows, spec.Cols
	if rows == 0 {
		rows = 24
	}
	if cols == 0 {
		cols = 80
	}

	scrollLines, serr := ValidInteractiveScrollbackLines(spec.ScrollbackLines)
	if serr != nil {
		return serr
	}

	b.mu.Lock()
	if existing, ok := b.sessions[spec.SessionID]; ok && existing.isAlive() {
		b.mu.Unlock()
		return nil
	}
	b.mu.Unlock()

	master, cmd, err := StartPTYCommand(spec.WorkDir, spec.Command, spec.Env, rows, cols)
	if err != nil {
		return err
	}
	sess := &nativePTYSession{
		id:      spec.SessionID,
		master:  master,
		cmd:     cmd,
		pid:     cmd.Process.Pid,
		screen:  NewVTScreen(int(rows), int(cols)),
		replay:  NewBoundedRingBuffer(ScrollbackRingBytes(scrollLines), scrollLines),
		done:    make(chan struct{}),
		clients: make(map[uint64]*nativeAttachClient),
	}

	b.mu.Lock()
	b.sessions[spec.SessionID] = sess
	b.mu.Unlock()

	go sess.readLoop()
	go sess.waitLoop()
	return nil
}

func (s *nativePTYSession) isAlive() bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return !s.exited
}

func (s *nativePTYSession) closeMaster() {
	s.masterClose.Do(func() {
		_ = s.master.Close()
	})
}

func (s *nativePTYSession) readLoop() {
	buf := make([]byte, 32<<10)
	for {
		n, err := s.master.Read(buf)
		if n > 0 {
			chunk := bytes.Clone(buf[:n])
			s.screen.Write(chunk)
			s.replay.Write(chunk)
			s.broadcast(chunk)
		}
		if err != nil {
			return
		}
	}
}

func (s *nativePTYSession) waitLoop() {
	_ = s.cmd.Wait()
	s.closeMaster()
	s.mu.Lock()
	s.exited = true
	clients := make([]*nativeAttachClient, 0, len(s.clients))
	for id, cl := range s.clients {
		clients = append(clients, cl)
		delete(s.clients, id)
	}
	s.mu.Unlock()
	for _, cl := range clients {
		close(cl.out)
	}
	close(s.done)
}

func (s *nativePTYSession) broadcast(chunk []byte) {
	s.mu.Lock()
	defer s.mu.Unlock()
	for _, cl := range s.clients {
		select {
		case cl.out <- chunk:
		default:
			// Drop oldest unread chunk on a stalled attach client so the PTY
			// never backpressures or stalls the supervised agent.
			select {
			case <-cl.out:
			default:
			}
			select {
			case cl.out <- chunk:
			default:
			}
		}
	}
}

func (s *nativePTYSession) unregisterClient(id uint64) {
	s.mu.Lock()
	if cl, ok := s.clients[id]; ok {
		delete(s.clients, id)
		close(cl.out)
	}
	s.mu.Unlock()
}

func (s *nativePTYSession) writeAll(data []byte) error {
	if len(data) == 0 {
		return nil
	}
	if !s.isAlive() {
		return errors.New("native_session_exited")
	}
	s.writeMu.Lock()
	defer s.writeMu.Unlock()
	remaining := data
	for len(remaining) > 0 {
		n, err := s.master.Write(remaining)
		if err != nil {
			return err
		}
		remaining = remaining[n:]
	}
	return nil
}

func (s *nativePTYSession) resize(rows, cols uint16) error {
	if rows == 0 || cols == 0 {
		return nil
	}
	if !s.isAlive() {
		return errors.New("native_session_exited")
	}
	if err := SetWinSize(s.master.Fd(), rows, cols); err != nil {
		return err
	}
	s.screen.Resize(int(rows), int(cols))
	if s.pid > 1 {
		_ = syscall.Kill(-s.pid, syscall.SIGWINCH)
	}
	return nil
}

func (b *NativeBackend) Stop(ctx context.Context, sessionID string) error {
	b.mu.Lock()
	sess, ok := b.sessions[sessionID]
	if ok {
		delete(b.sessions, sessionID)
	}
	b.mu.Unlock()
	if !ok {
		return nil
	}
	if sess.pid > 1 {
		_ = syscall.Kill(-sess.pid, syscall.SIGTERM)
	}
	timer := time.NewTimer(500 * time.Millisecond)
	defer timer.Stop()
	select {
	case <-sess.done:
	case <-timer.C:
		if sess.pid > 1 {
			_ = syscall.Kill(-sess.pid, syscall.SIGKILL)
		}
		sess.closeMaster()
		select {
		case <-sess.done:
		case <-time.After(500 * time.Millisecond):
		case <-ctx.Done():
		}
	case <-ctx.Done():
		if sess.pid > 1 {
			_ = syscall.Kill(-sess.pid, syscall.SIGKILL)
		}
		sess.closeMaster()
	}
	return nil
}

func (b *NativeBackend) Close() error {
	b.mu.Lock()
	ids := make([]string, 0, len(b.sessions))
	for id := range b.sessions {
		ids = append(ids, id)
	}
	b.mu.Unlock()
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	for _, id := range ids {
		_ = b.Stop(ctx, id)
	}
	return nil
}

func (b *NativeBackend) get(sessionID string) *nativePTYSession {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.sessions[sessionID]
}

func (b *NativeBackend) IsAlive(_ context.Context, sessionID string) bool {
	sess := b.get(sessionID)
	return sess != nil && sess.isAlive()
}

func (b *NativeBackend) ProcessPID(_ context.Context, sessionID string) int {
	sess := b.get(sessionID)
	if sess == nil || !sess.isAlive() {
		return 0
	}
	return sess.pid
}

func (b *NativeBackend) CaptureScreen(_ context.Context, sessionID string) (string, error) {
	sess := b.get(sessionID)
	if sess == nil {
		return "", nil
	}
	return sess.screen.PlainText(), nil
}

func (b *NativeBackend) Resize(_ context.Context, sessionID string, rows, cols uint16) error {
	sess := b.get(sessionID)
	if sess == nil {
		return errors.New("native_session_not_found")
	}
	return sess.resize(rows, cols)
}

// PasteMessage writes an atomic bracketed paste sequence directly to the PTY
// master fd (\x1b[200~...\x1b[201~), settles, presses Enter (\r), and verifies
// submission against the virtual screen (zero tmux subprocesses).
func (b *NativeBackend) PasteMessage(ctx context.Context, sessionID, _ string, payload string) error {
	sess := b.get(sessionID)
	if sess == nil || !sess.isAlive() {
		return errors.New("native_session_not_found")
	}
	trimmed := strings.TrimSuffix(payload, "\n")
	if trimmed != "" {
		var framed bytes.Buffer
		framed.Grow(len(trimmed) + 12)
		framed.WriteString("\x1b[200~")
		framed.WriteString(trimmed)
		framed.WriteString("\x1b[201~")
		if err := sess.writeAll(framed.Bytes()); err != nil {
			return err
		}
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
	if err := sess.writeAll([]byte{'\r'}); err != nil {
		return err
	}
	if probe := submitProbeSnippet(trimmed); probe != "" {
		for attempt := 0; attempt < 2; attempt++ {
			select {
			case <-ctx.Done():
				return nil
			case <-time.After(250 * time.Millisecond):
			}
			screen := sess.screen.PlainText()
			if !promptStillHoldsSnippet(screen, probe) {
				break
			}
			if err := sess.writeAll([]byte{'\r'}); err != nil {
				return err
			}
		}
	}
	return nil
}

// SendKeys writes control/modal key sequences directly to the PTY master fd.
// Multi-character text payloads without control tokens route to PasteMessage.
func (b *NativeBackend) SendKeys(ctx context.Context, sessionID, payload string) error {
	sess := b.get(sessionID)
	if sess == nil || !sess.isAlive() {
		return errors.New("native_session_not_found")
	}
	sendEnter := strings.HasSuffix(payload, "\n")
	trimmed := strings.TrimSuffix(payload, "\n")
	if hasControlKeyToken(trimmed) {
		remaining := trimmed
		for len(remaining) > 0 {
			openIdx := strings.IndexByte(remaining, '<')
			closeIdx := -1
			if openIdx >= 0 {
				if rel := strings.IndexByte(remaining[openIdx:], '>'); rel > 0 {
					closeIdx = openIdx + rel
				}
			}
			if openIdx < 0 || closeIdx < 0 {
				if err := sess.writeAll([]byte(remaining)); err != nil {
					return err
				}
				break
			}
			if openIdx > 0 {
				if err := sess.writeAll([]byte(remaining[:openIdx])); err != nil {
					return err
				}
			}
			tok := remaining[openIdx+1 : closeIdx]
			remaining = remaining[closeIdx+1:]
			var seq []byte
			switch strings.ToLower(tok) {
			case "down":
				seq = []byte("\x1b[B")
			case "up":
				seq = []byte("\x1b[A")
			case "enter":
				seq = []byte{'\r'}
			case "esc", "escape":
				seq = []byte{0x1b}
			case "c-c", "ctrl-c":
				time.Sleep(150 * time.Millisecond)
				seq = []byte{0x03}
			case "c-u", "ctrl-u":
				time.Sleep(100 * time.Millisecond)
				seq = []byte{0x15}
			}
			if len(seq) > 0 {
				if err := sess.writeAll(seq); err != nil {
					return err
				}
			}
		}
		if sendEnter {
			return sess.writeAll([]byte{'\r'})
		}
		return nil
	}
	if len([]rune(trimmed)) > 1 {
		return b.PasteMessage(ctx, sessionID, "", payload)
	}
	if trimmed != "" {
		if err := sess.writeAll([]byte(trimmed)); err != nil {
			return err
		}
	}
	if sendEnter || trimmed == "" {
		return sess.writeAll([]byte{'\r'})
	}
	return nil
}

// AttachStream registers a live bidirectional PTY attach handle, capturing a
// consistent replay snapshot before subscribing to live chunks and triggering
// SIGWINCH resize refresh so TUIs redraw cleanly in the outer primary screen.
func (b *NativeBackend) AttachStream(sessionID string, rows, cols uint16) (InteractiveAttachHandle, error) {
	sess := b.get(sessionID)
	if sess == nil || !sess.isAlive() {
		return nil, errors.New("native_session_not_found")
	}
	sess.mu.Lock()
	if sess.exited {
		sess.mu.Unlock()
		return nil, errors.New("native_session_exited")
	}
	sess.nextClient++
	id := sess.nextClient
	replay := sess.replay.Bytes()
	cl := &nativeAttachClient{
		id:     id,
		sess:   sess,
		replay: replay,
		out:    make(chan []byte, 256),
	}
	sess.clients[id] = cl
	sess.mu.Unlock()

	if rows > 0 && cols > 0 {
		_ = sess.resize(rows, cols)
	} else if sess.pid > 1 {
		_ = syscall.Kill(-sess.pid, syscall.SIGWINCH)
	}
	return cl, nil
}
