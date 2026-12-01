//go:build darwin || linux

package sessionhost

import (
	"io"
	"strconv"
	"strings"
	"sync"
	"time"
)

const (
	defaultCoalesceFrameWindow   = 16 * time.Millisecond // 60Hz HiDPI frame cadence during bursts
	defaultCoalesceIdleThreshold = 16 * time.Millisecond
	defaultCoalesceSyncHoldMax   = 48 * time.Millisecond
	defaultCoalesceMaxBatchBytes = 64 << 10
	defaultCoalesceMaxSyncBytes  = 256 << 10
	minSyncBurstWrapBytes        = 64
)

var (
	dec2026Begin = []byte("\x1b[?2026h")
	dec2026End   = []byte("\x1b[?2026l")
)

// OutputCoalescerConfig tunes client-side PTY output coalescing to prevent
// uncoalesced micro-write storms against terminal Metal/WindowServer renderers
// while preserving 0ms leading-edge latency for interactive typing and atomic
// DEC 2026 (\x1b[?2026h ... \x1b[?2026l) synchronized-output framing.
type OutputCoalescerConfig struct {
	FrameWindow   time.Duration
	IdleThreshold time.Duration
	SyncHoldMax   time.Duration
	MaxBatchBytes int
	MaxSyncBytes  int
	// WrapSyncBurst wraps multi-chunk unframed burst flushes (>= 64 bytes,
	// not already carrying DEC 2026) in CSI ? 2026 h ... CSI ? 2026 l so
	// DEC-2026-capable terminals commit the whole coalesced batch atomically.
	// Enable only for TTY writers so non-TTY/pipe output stays byte-exact.
	WrapSyncBurst bool
}

func (c OutputCoalescerConfig) normalized() OutputCoalescerConfig {
	if c.FrameWindow <= 0 {
		c.FrameWindow = defaultCoalesceFrameWindow
	}
	if c.IdleThreshold <= 0 {
		c.IdleThreshold = defaultCoalesceIdleThreshold
	}
	if c.SyncHoldMax <= 0 {
		c.SyncHoldMax = defaultCoalesceSyncHoldMax
	}
	if c.MaxBatchBytes <= 0 {
		c.MaxBatchBytes = defaultCoalesceMaxBatchBytes
	}
	if c.MaxSyncBytes <= 0 {
		c.MaxSyncBytes = defaultCoalesceMaxSyncBytes
	}
	return c
}

// dec2026Scanner incrementally tracks terminal escape-sequence boundaries and
// DEC private mode 2026 (Synchronized Output: CSI ? 2026 h / l) across
// arbitrary chunk boundaries.
type dec2026Scanner struct {
	state      escState
	inPrivCSI  bool
	csiParams  []byte
	inSync     bool
	syncClosed bool
}

func (s *dec2026Scanner) Feed(data []byte) {
	s.syncClosed = false
	for _, b := range data {
		prev := s.state
		if prev == escCSI && s.inPrivCSI {
			if (b >= '0' && b <= '9') || b == ';' {
				if len(s.csiParams) < 64 {
					s.csiParams = append(s.csiParams, b)
				}
				continue
			}
			if b == 'h' || b == 'l' {
				if csiParamsContainMode(s.csiParams, 2026) {
					if b == 'h' {
						s.inSync = true
					} else {
						s.inSync = false
						s.syncClosed = true
					}
				}
			}
			s.inPrivCSI = false
			s.csiParams = s.csiParams[:0]
			s.state = prev.next(b)
			continue
		}
		if prev == escCSI && len(s.csiParams) == 0 && b == '?' {
			s.inPrivCSI = true
			continue
		}
		next := prev.next(b)
		if next != escCSI {
			s.inPrivCSI = false
			s.csiParams = s.csiParams[:0]
		}
		s.state = next
	}
}

func csiParamsContainMode(raw []byte, mode int) bool {
	if len(raw) == 0 {
		return false
	}
	for _, part := range strings.Split(string(raw), ";") {
		if part == "" {
			continue
		}
		if n, err := strconv.Atoi(part); err == nil && n == mode {
			return true
		}
	}
	return false
}

// OutputCoalescer batches bursty terminal output into bounded display frames
// and holds open DEC 2026 synchronized updates until their matching ESU
// (\x1b[?2026l) arrives (bounded by SyncHoldMax / MaxSyncBytes).
type OutputCoalescer struct {
	w   io.Writer
	cfg OutputCoalescerConfig

	writeMu sync.Mutex // lock order: always writeMu -> mu

	mu            sync.Mutex
	buf           []byte
	batchChunks   int
	batchSawSync  bool
	scanner       dec2026Scanner
	lastFlush     time.Time
	syncSince     time.Time
	timer         *time.Timer
	timerDeadline time.Time
	timerGen      uint64
	closed        bool
	writeErr      error
}

// NewOutputCoalescer wraps w with bounded frame coalescing and DEC 2026 framing.
func NewOutputCoalescer(w io.Writer, cfg OutputCoalescerConfig) *OutputCoalescer {
	return &OutputCoalescer{
		w:   w,
		cfg: cfg.normalized(),
	}
}

// Write ingests p and either flushes immediately (idle leading-edge or
// completed boundary / size cap) or schedules a bounded frame flush.
func (c *OutputCoalescer) Write(p []byte) error {
	if len(p) == 0 || c.w == nil {
		return nil
	}

	now := time.Now()
	c.mu.Lock()
	if c.writeErr != nil {
		err := c.writeErr
		c.mu.Unlock()
		return err
	}
	if c.closed {
		c.mu.Unlock()
		return io.ErrClosedPipe
	}

	wasInSync := c.scanner.inSync
	c.buf = append(c.buf, p...)
	c.batchChunks++
	c.scanner.Feed(p)
	if wasInSync || c.scanner.inSync || c.scanner.syncClosed {
		c.batchSawSync = true
	}
	if !wasInSync && c.scanner.inSync {
		c.syncSince = now
	} else if !c.scanner.inSync {
		c.syncSince = time.Time{}
	}

	flushNow := false
	var delay time.Duration

	switch {
	case c.scanner.inSync:
		// Inside DEC 2026 BSU..ESU: hold for atomic write up to MaxSyncBytes / SyncHoldMax.
		if len(c.buf) >= c.cfg.MaxSyncBytes || (!c.syncSince.IsZero() && now.Sub(c.syncSince) >= c.cfg.SyncHoldMax) {
			flushNow = true
		} else {
			rem := c.cfg.SyncHoldMax
			if !c.syncSince.IsZero() {
				if elapsed := now.Sub(c.syncSince); elapsed < rem {
					rem -= elapsed
				} else {
					rem = time.Millisecond
				}
			}
			delay = rem
		}
	case c.scanner.state != escGround:
		// Mid-escape sequence split across frames: hold briefly until complete or FrameWindow.
		if len(c.buf) >= c.cfg.MaxBatchBytes {
			flushNow = true
		} else {
			delay = c.cfg.FrameWindow
		}
	case len(c.buf) >= c.cfg.MaxBatchBytes:
		flushNow = true
	case c.lastFlush.IsZero() || now.Sub(c.lastFlush) >= c.cfg.IdleThreshold:
		// Idle leading-edge: 0ms latency for interactive keystrokes and first completed DEC 2026 frame.
		flushNow = true
	case c.scanner.syncClosed && now.Sub(c.lastFlush) >= c.cfg.FrameWindow:
		flushNow = true
	default:
		// Active burst: coalesce into a single write at the FrameWindow boundary.
		elapsed := now.Sub(c.lastFlush)
		if elapsed >= c.cfg.FrameWindow {
			flushNow = true
		} else {
			delay = c.cfg.FrameWindow - elapsed
		}
	}

	if flushNow {
		c.stopTimerLocked()
		c.mu.Unlock()
		return c.flush()
	}

	c.armTimerLocked(now, delay)
	c.mu.Unlock()
	return nil
}

// Flush immediately writes any buffered bytes synchronously.
func (c *OutputCoalescer) Flush() error {
	return c.flush()
}

// Close stops pending timers, flushes all remaining buffered output, and
// returns any write error observed.
func (c *OutputCoalescer) Close() error {
	c.mu.Lock()
	c.closed = true
	c.stopTimerLocked()
	c.mu.Unlock()
	return c.flush()
}

func (c *OutputCoalescer) stopTimerLocked() {
	c.timerGen++
	c.timerDeadline = time.Time{}
	if c.timer != nil {
		c.timer.Stop()
		c.timer = nil
	}
}

func (c *OutputCoalescer) armTimerLocked(now time.Time, d time.Duration) {
	if d <= 0 {
		d = time.Millisecond
	}
	wantDeadline := now.Add(d)
	// Reuse the existing timer during steady bursts unless no timer is active
	// or we transitioned to a significantly tighter/wider deadline (e.g. entering
	// or exiting a DEC 2026 synchronized block).
	if c.timer != nil && !c.timerDeadline.IsZero() {
		diff := wantDeadline.Sub(c.timerDeadline)
		if diff >= -2*time.Millisecond && diff <= 2*time.Millisecond {
			return
		}
	}
	c.timerGen++
	gen := c.timerGen
	c.timerDeadline = wantDeadline
	if c.timer != nil {
		c.timer.Stop()
	}
	c.timer = time.AfterFunc(d, func() {
		c.flushFromTimer(gen)
	})
}

func (c *OutputCoalescer) takeBatchLocked() []byte {
	data := c.buf
	wrap := c.cfg.WrapSyncBurst &&
		c.batchChunks > 1 &&
		!c.batchSawSync &&
		!c.scanner.inSync &&
		c.scanner.state == escGround &&
		len(data) >= minSyncBurstWrapBytes
	c.buf = nil
	c.batchChunks = 0
	c.batchSawSync = false
	c.lastFlush = time.Now()
	if !wrap {
		return data
	}
	framed := make([]byte, 0, len(dec2026Begin)+len(data)+len(dec2026End))
	framed = append(framed, dec2026Begin...)
	framed = append(framed, data...)
	framed = append(framed, dec2026End...)
	return framed
}

func (c *OutputCoalescer) flushFromTimer(gen uint64) {
	c.writeMu.Lock()
	defer c.writeMu.Unlock()

	c.mu.Lock()
	if c.closed || gen != c.timerGen || len(c.buf) == 0 {
		c.mu.Unlock()
		return
	}
	data := c.takeBatchLocked()
	c.timer = nil
	c.timerDeadline = time.Time{}
	if c.scanner.inSync {
		// Safety ceiling elapsed: reset syncSince so subsequent chunks don't spin.
		c.syncSince = time.Time{}
	}
	c.mu.Unlock()

	if _, err := c.w.Write(data); err != nil {
		c.mu.Lock()
		if c.writeErr == nil {
			c.writeErr = err
		}
		c.mu.Unlock()
	}
}

func (c *OutputCoalescer) flush() error {
	c.writeMu.Lock()
	defer c.writeMu.Unlock()

	c.mu.Lock()
	if c.writeErr != nil {
		err := c.writeErr
		c.buf = nil
		c.batchChunks = 0
		c.batchSawSync = false
		c.mu.Unlock()
		return err
	}
	if len(c.buf) == 0 {
		c.mu.Unlock()
		return nil
	}
	data := c.takeBatchLocked()
	c.stopTimerLocked()
	c.mu.Unlock()

	if c.w == nil {
		return nil
	}
	if _, err := c.w.Write(data); err != nil {
		c.mu.Lock()
		if c.writeErr == nil {
			c.writeErr = err
		}
		c.mu.Unlock()
		return err
	}
	return nil
}
