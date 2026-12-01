//go:build darwin || linux

package sessionhost_test

import (
	"bytes"
	"errors"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/relux-works/haligward-sanctuary/internal/sessionhost"
)

type recordingWriter struct {
	mu     sync.Mutex
	writes [][]byte
	failAt int
	err    error
}

func (w *recordingWriter) Write(p []byte) (int, error) {
	w.mu.Lock()
	defer w.mu.Unlock()
	if w.failAt > 0 && len(w.writes)+1 >= w.failAt {
		return 0, w.err
	}
	w.writes = append(w.writes, bytes.Clone(p))
	return len(p), nil
}

func (w *recordingWriter) Snapshot() [][]byte {
	w.mu.Lock()
	defer w.mu.Unlock()
	out := make([][]byte, len(w.writes))
	copy(out, w.writes)
	return out
}

func (w *recordingWriter) Joined() string {
	w.mu.Lock()
	defer w.mu.Unlock()
	var b strings.Builder
	for _, chunk := range w.writes {
		b.Write(chunk)
	}
	return b.String()
}

func TestOutputCoalescerIdleKeystrokeAndBurstBatching(t *testing.T) {
	dst := &recordingWriter{}
	c := sessionhost.NewOutputCoalescer(dst, sessionhost.OutputCoalescerConfig{
		FrameWindow:   25 * time.Millisecond,
		IdleThreshold: 30 * time.Millisecond,
		SyncHoldMax:   60 * time.Millisecond,
	})

	// 1. Idle leading-edge write flushes immediately (0ms interactive typing latency).
	if err := c.Write([]byte("a")); err != nil {
		t.Fatal(err)
	}
	if writes := dst.Snapshot(); len(writes) != 1 || string(writes[0]) != "a" {
		t.Fatalf("expected immediate idle flush of 'a', got %q", writes)
	}

	// 2. Rapid burst of 40 spinner micro-writes within FrameWindow coalesces into 1 extra write.
	var want strings.Builder
	want.WriteString("a")
	for i := 0; i < 40; i++ {
		tok := "\rspinner-" + string(rune('0'+(i%10)))
		want.WriteString(tok)
		if err := c.Write([]byte(tok)); err != nil {
			t.Fatal(err)
		}
	}
	// Before FrameWindow elapses, none of the burst should have spammed stdout yet.
	if n := len(dst.Snapshot()); n != 1 {
		t.Fatalf("expected burst to buffer during FrameWindow, got %d writes", n)
	}

	time.Sleep(45 * time.Millisecond)
	writes := dst.Snapshot()
	if len(writes) != 2 {
		t.Fatalf("expected 40 burst writes to coalesce into 1 frame write (total 2), got %d", len(writes))
	}
	if err := c.Close(); err != nil {
		t.Fatal(err)
	}
	if got := dst.Joined(); got != want.String() {
		t.Fatalf("byte stream mismatch: got len=%d want len=%d", len(got), want.Len())
	}
}

func TestOutputCoalescerPreservesAtomicDEC2026AcrossSplitChunks(t *testing.T) {
	dst := &recordingWriter{}
	c := sessionhost.NewOutputCoalescer(dst, sessionhost.OutputCoalescerConfig{
		FrameWindow:   15 * time.Millisecond,
		IdleThreshold: 15 * time.Millisecond,
		SyncHoldMax:   80 * time.Millisecond,
	})

	// Split both the BSU (\x1b[?2026h) and ESU (\x1b[?2026l) across arbitrary chunk boundaries.
	parts := []string{
		"\x1b[?20",
		"26h",
		"\x1b[2J\x1b[H",
		"line 1\r\nline 2\r\n",
		"\x1b[?20",
		"26l",
	}
	for i, part := range parts[:len(parts)-1] {
		if err := c.Write([]byte(part)); err != nil {
			t.Fatalf("Write(%d) err = %v", i, err)
		}
		if len(dst.Snapshot()) != 0 {
			t.Fatalf("DEC 2026 frame flushed prematurely at part %d: %q", i, dst.Snapshot())
		}
	}
	// Final piece closes \x1b[?2026l -> entire synchronized frame flushes atomically in 1 Write.
	if err := c.Write([]byte(parts[len(parts)-1])); err != nil {
		t.Fatal(err)
	}
	writes := dst.Snapshot()
	want := strings.Join(parts, "")
	if len(writes) != 1 || string(writes[0]) != want {
		t.Fatalf("expected single atomic DEC 2026 write %q, got %d writes: %q", want, len(writes), writes)
	}
	if err := c.Close(); err != nil {
		t.Fatal(err)
	}
}

func TestOutputCoalescerUnclosedDEC2026HitsSafetyCeilingAndPropagatesErrors(t *testing.T) {
	dst := &recordingWriter{}
	c := sessionhost.NewOutputCoalescer(dst, sessionhost.OutputCoalescerConfig{
		FrameWindow:   10 * time.Millisecond,
		IdleThreshold: 10 * time.Millisecond,
		SyncHoldMax:   30 * time.Millisecond,
	})

	// Unclosed BSU must not hang forever; SyncHoldMax releases it cleanly.
	if err := c.Write([]byte("\x1b[?2026hstuck-frame")); err != nil {
		t.Fatal(err)
	}
	if len(dst.Snapshot()) != 0 {
		t.Fatalf("expected unclosed DEC 2026 frame to hold briefly")
	}
	time.Sleep(55 * time.Millisecond)
	if writes := dst.Snapshot(); len(writes) != 1 || string(writes[0]) != "\x1b[?2026hstuck-frame" {
		t.Fatalf("expected SyncHoldMax safety flush, got %q", writes)
	}
	if err := c.Close(); err != nil {
		t.Fatal(err)
	}

	// Negative check: writer error surfaces cleanly on Write/Close.
	boom := errors.New("broken pipe")
	failing := &recordingWriter{failAt: 1, err: boom}
	fc := sessionhost.NewOutputCoalescer(failing, sessionhost.OutputCoalescerConfig{})
	if err := fc.Write([]byte("hello")); !errors.Is(err, boom) {
		t.Fatalf("expected write error %v, got %v", boom, err)
	}
	if err := fc.Close(); !errors.Is(err, boom) {
		t.Fatalf("expected Close to return sticky error %v, got %v", boom, err)
	}
}

func TestOutputCoalescerWrapSyncBurstAndBoundedCadence(t *testing.T) {
	dst := &recordingWriter{}
	c := sessionhost.NewOutputCoalescer(dst, sessionhost.OutputCoalescerConfig{
		FrameWindow:   20 * time.Millisecond,
		IdleThreshold: 20 * time.Millisecond,
		SyncHoldMax:   60 * time.Millisecond,
		WrapSyncBurst: true,
	})

	// 1. Single idle keystroke echo: immediate 0ms flush and NOT wrapped in DEC 2026.
	if err := c.Write([]byte("x")); err != nil {
		t.Fatal(err)
	}
	if writes := dst.Snapshot(); len(writes) != 1 || string(writes[0]) != "x" {
		t.Fatalf("expected unwrapped immediate keystroke echo 'x', got %q", writes)
	}

	// 2. Multi-chunk unframed burst (~100 writes over 50ms) stays bounded to <= 4 flushes
	// and wraps coalesced multi-chunk redraws in CSI ? 2026 h ... CSI ? 2026 l.
	for i := 0; i < 60; i++ {
		if err := c.Write([]byte("\r[spinner-frame-redraw-line-0123456789]")); err != nil {
			t.Fatal(err)
		}
		if i == 29 {
			time.Sleep(25 * time.Millisecond)
		}
	}
	time.Sleep(35 * time.Millisecond)
	if err := c.Close(); err != nil {
		t.Fatal(err)
	}

	writes := dst.Snapshot()
	if len(writes) < 2 || len(writes) > 5 {
		t.Fatalf("expected bounded burst cadence (2..5 writes for 60 chunks), got %d writes", len(writes))
	}
	wrappedCount := 0
	for _, w := range writes[1:] {
		s := string(w)
		if strings.HasPrefix(s, "\x1b[?2026h") && strings.HasSuffix(s, "\x1b[?2026l") {
			wrappedCount++
		}
	}
	if wrappedCount == 0 {
		t.Fatalf("expected multi-chunk unframed bursts to be wrapped in DEC 2026, got %q", writes[1:])
	}

	// 3. App-emitted DEC 2026 must NOT be double-wrapped even with WrapSyncBurst=true.
	dst2 := &recordingWriter{}
	c2 := sessionhost.NewOutputCoalescer(dst2, sessionhost.OutputCoalescerConfig{
		FrameWindow:   15 * time.Millisecond,
		IdleThreshold: 15 * time.Millisecond,
		WrapSyncBurst: true,
	})
	_ = c2.Write([]byte("\x1b[?2026h" + strings.Repeat("A", 80)))
	_ = c2.Write([]byte(strings.Repeat("B", 80) + "\x1b[?2026l"))
	_ = c2.Close()
	w2 := dst2.Snapshot()
	if len(w2) != 1 || strings.Count(string(w2[0]), "\x1b[?2026h") != 1 || strings.Count(string(w2[0]), "\x1b[?2026l") != 1 {
		t.Fatalf("expected single DEC 2026 pair without double-wrapping, got %q", w2)
	}
}
