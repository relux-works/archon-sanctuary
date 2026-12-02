package sessionhost_test

import (
	"bufio"
	"context"
	"net"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/relux-works/haligward-sanctuary/internal/sessiondriver/fixtureadapters"
	"github.com/relux-works/haligward-sanctuary/internal/localipc"
	"github.com/relux-works/haligward-sanctuary/internal/sessionhost"
)

type pasteTrackingTmux struct {
	mu       sync.Mutex
	pane     string
	captures int
	sentKeys []string
	pasted   []string
	bufIDs   []string
}

func (m *pasteTrackingTmux) StartSession(_ context.Context, _, _ string, _ []string) error { return nil }
func (m *pasteTrackingTmux) StopSession(_ context.Context, _ string) error                 { return nil }
func (m *pasteTrackingTmux) HasSession(_ context.Context, _ string) bool                   { return true }
func (m *pasteTrackingTmux) CapturePane(_ context.Context, _ string) (string, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	m.captures++
	return m.pane, nil
}
func (m *pasteTrackingTmux) SendKeys(_ context.Context, _, payload string) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	m.sentKeys = append(m.sentKeys, payload)
	return nil
}
func (m *pasteTrackingTmux) PasteMessage(_ context.Context, _, bufID, payload string) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	m.bufIDs = append(m.bufIDs, bufID)
	m.pasted = append(m.pasted, payload)
	return nil
}
func (m *pasteTrackingTmux) counts() (captures, keys, pastes int) {
	m.mu.Lock()
	defer m.mu.Unlock()
	return m.captures, len(m.sentKeys), len(m.pasted)
}

func startTestHostServer(t *testing.T, host *sessionhost.Host) (string, context.CancelFunc) {
	t.Helper()
	dir, err := os.MkdirTemp("/tmp", "sh-sock-")
	if err != nil {
		t.Fatalf("mkdirtemp: %v", err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(dir) })
	sock := filepath.Join(dir, "host.sock")
	ln, err := localipc.Listen(sock)
	if err != nil {
		t.Fatalf("listen host.sock: %v", err)
	}
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan struct{})
	go func() {
		defer close(done)
		_ = sessionhost.ServeListener(ctx, ln, host, 2*time.Second)
	}()
	t.Cleanup(func() {
		cancel()
		_ = ln.Close()
		<-done
	})
	return sock, cancel
}

func TestSpec005_V1_Tier1WaitZeroTmuxAndAtomicAck(t *testing.T) {
	mockTmux := &pasteTrackingTmux{pane: "────\n>\n────\n"}
	cfg, _ := setup(t, fixtureadapters.JSON{}, false)
	cfg.Mode = sessionhost.ModeInteractive
	cfg.TmuxSession = "cto-test"
	cfg.Tmux = mockTmux
	h := openHost(t, cfg)
	sock, _ := startTestHostServer(t, h)

	waitDone := make(chan sessionhost.Response, 1)
	waitErr := make(chan error, 1)
	go func() {
		resp, err := sessionhost.Wait(context.Background(), sock, cfg.Execution, 5*time.Second)
		if err != nil {
			waitErr <- err
			return
		}
		waitDone <- resp
	}()

	deadline := time.Now().Add(2 * time.Second)
	for h.WaitSubscriberCount() < 1 && time.Now().Before(deadline) {
		time.Sleep(5 * time.Millisecond)
	}
	if got := h.Snapshot().WaitSubscribers; got != 1 {
		t.Fatalf("expected 1 live wait subscriber in snapshot, got %d", got)
	}

	cctx, ccancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer ccancel()
	st := h.Snapshot()
	enqResp, err := sessionhost.Call(cctx, sock, sessionhost.Request{
		Op:        "enqueue",
		Execution: st.Execution,
		Epoch:     st.Epoch,
		Notice:    sessionhost.Notice{ID: "w1", Prompt: "WakeHook: worker-1 finished step 1"},
	})
	if err != nil || enqResp.Code != "ok" {
		t.Fatalf("enqueue over host.sock failed: resp=%+v err=%v", enqResp, err)
	}
	// Explicitly call FlushInteractiveQueue while wait subscriber is live -> MUST NOT touch tmux!
	_, _ = h.FlushInteractiveQueue(cctx)

	select {
	case err := <-waitErr:
		t.Fatalf("wait failed: %v", err)
	case resp := <-waitDone:
		if resp.Code != "ok" || resp.WaitDelivery == nil || len(resp.WaitDelivery.Items) != 1 {
			t.Fatalf("unexpected wait delivery: %+v", resp)
		}
		if !strings.Contains(resp.WaitDelivery.Combined, "worker-1 finished step 1") {
			t.Fatalf("unexpected wait payload: %q", resp.WaitDelivery.Combined)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("wait did not wake on enqueued notice")
	}

	if got := len(h.Snapshot().PendingInteractive); got != 0 {
		t.Fatalf("expected PendingInteractive atomically dequeued after ACK, got %d", got)
	}
	captures, keys, pastes := mockTmux.counts()
	if captures != 0 || keys != 0 || pastes != 0 {
		t.Fatalf("expected ZERO tmux invocations while wait subscriber connected, got captures=%d keys=%d pastes=%d", captures, keys, pastes)
	}
	guide := sessionhost.RenderGuide(h.Snapshot())
	if !strings.Contains(guide, "haligward-sanctuary wait") || !strings.Contains(guide, "--urgent") || !strings.Contains(guide, "--interrupt") {
		t.Fatalf("expected RenderGuide to document wait/--urgent/--interrupt, got:\n%s", guide)
	}
}

func TestSpec005_V2_Tier1UnackedDisconnectFallsBackToTier2(t *testing.T) {
	mockTmux := &pasteTrackingTmux{pane: "────\n>\n────\n"}
	cfg, _ := setup(t, fixtureadapters.JSON{}, false)
	cfg.Mode = sessionhost.ModeInteractive
	cfg.TmuxSession = "cto-fallback"
	cfg.Tmux = mockTmux
	h := openHost(t, cfg)
	sock, _ := startTestHostServer(t, h)

	// Connect raw Unix socket, receive WaitDelivery, and disconnect WITHOUT sending WaitAck!
	conn, err := net.DialUnix("unix", nil, &net.UnixAddr{Name: sock, Net: "unix"})
	if err != nil {
		t.Fatalf("dial host.sock: %v", err)
	}
	if err := localipc.Write(conn, sessionhost.Request{Op: sessionhost.WaitOp, Execution: cfg.Execution, WaitTimeoutMs: 5000}); err != nil {
		t.Fatalf("write wait req: %v", err)
	}
	deadline := time.Now().Add(2 * time.Second)
	for h.WaitSubscriberCount() < 1 && time.Now().Before(deadline) {
		time.Sleep(5 * time.Millisecond)
	}

	if _, err := h.EnqueueInteractive(context.Background(), "wake:lead", "preserve-on-disconnect"); err != nil {
		t.Fatalf("EnqueueInteractive: %v", err)
	}
	reader := bufio.NewReaderSize(conn, localipc.MaxFrame)
	var deliveryResp sessionhost.Response
	if err := localipc.Read(reader, &deliveryResp); err != nil {
		t.Fatalf("read wait delivery: %v", err)
	}
	if deliveryResp.Code != "ok" || deliveryResp.WaitDelivery == nil || len(deliveryResp.WaitDelivery.Items) != 1 {
		t.Fatalf("unexpected delivery frame: %+v", deliveryResp)
	}
	// Disconnect abruptly WITHOUT sending WaitAck!
	_ = conn.Close()

	deadline = time.Now().Add(2 * time.Second)
	for h.WaitSubscriberCount() != 0 && time.Now().Before(deadline) {
		time.Sleep(5 * time.Millisecond)
	}
	if got := h.WaitSubscriberCount(); got != 0 {
		t.Fatalf("expected wait subscriber count to drop to 0 after disconnect, got %d", got)
	}
	if got := len(h.Snapshot().PendingInteractive); got != 1 {
		t.Fatalf("expected unacked item retained in PendingInteractive, got %d", got)
	}
	if _, keys, pastes := mockTmux.counts(); keys != 0 || pastes != 0 {
		t.Fatalf("expected no tmux delivery before Tier 2 fallback")
	}

	// Now Tier 2 fallback flushes via PasteMessage!
	flushed, err := h.FlushInteractiveQueue(context.Background())
	if err != nil || !flushed {
		t.Fatalf("expected Tier 2 flush after disconnect: flushed=%v err=%v", flushed, err)
	}
	_, keys, pastes := mockTmux.counts()
	if pastes != 1 || keys != 0 {
		t.Fatalf("expected 1 atomic PasteMessage and 0 SendKeys on Tier 2 fallback, got pastes=%d keys=%d", pastes, keys)
	}
	if got := len(h.Snapshot().PendingInteractive); got != 0 {
		t.Fatalf("expected queue empty after Tier 2 paste, got %d", got)
	}
}

func TestSpec005_V3_Tier1WaitTimeoutAndNoRpcStarvation(t *testing.T) {
	cfg, _ := setup(t, fixtureadapters.JSON{}, false)
	cfg.Mode = sessionhost.ModeInteractive
	cfg.TmuxSession = "cto-timeout"
	cfg.Tmux = &pasteTrackingTmux{pane: "────\n>\n────\n"}
	h := openHost(t, cfg)
	sock, _ := startTestHostServer(t, h)

	const numWaiters = 10 // concurrent wait subscribers MUST NOT starve short RPCs
	var wg sync.WaitGroup
	results := make([]sessionhost.Response, numWaiters)
	errs := make([]error, numWaiters)
	for i := range numWaiters {
		wg.Add(1)
		go func(idx int) {
			defer wg.Done()
			results[idx], errs[idx] = sessionhost.Wait(context.Background(), sock, cfg.Execution, 600*time.Millisecond)
		}(i)
	}

	deadline := time.Now().Add(2 * time.Second)
	for h.WaitSubscriberCount() < numWaiters && time.Now().Before(deadline) {
		time.Sleep(5 * time.Millisecond)
	}
	if got := h.WaitSubscriberCount(); got != numWaiters {
		t.Fatalf("expected %d concurrent wait subscribers, got %d", numWaiters, got)
	}

	// Short RPC `status` MUST NOT be starved while 10 wait connections are open!
	sctx, scancel := context.WithTimeout(context.Background(), time.Second)
	defer scancel()
	stResp, err := sessionhost.Call(sctx, sock, sessionhost.Request{Op: "status"})
	if err != nil || stResp.Code != "ok" {
		t.Fatalf("status RPC starved while waiters active: resp=%+v err=%v", stResp, err)
	}

	wg.Wait()
	for i := range numWaiters {
		if errs[i] != nil || results[i].Code != "timeout" {
			t.Fatalf("waiter %d expected timeout, got resp=%+v err=%v", i, results[i], errs[i])
		}
	}
}

func TestSpec005_V4_Tier2DraftGuardAndAtomicPaste(t *testing.T) {
	// Verify draft guard across all 3 harness prompt symbols + right sidebar + multiline
	draftCases := []struct {
		name  string
		pane  string
		ready bool
	}{
		{"agy_draft", "────\n> unfinished human message\n────\n", false},
		{"claude_draft_with_sidebar", "────\n❯ draft in progress   │sidebar\n────\n", false},
		{"claude_empty_with_sidebar", "────\n❯   │sidebar\n────\n", true},
		{"codex_draft", "› fix auth bug\n  Ready · Context 90% left\n", false},
		{"codex_placeholder", "› Ask Codex to do anything\n  Ready · Context 90% left\n", true},
		{"multiline_draft", "────\n>\nsecond line typed\n────\n", false},
		{"empty_agy", "────\n> \n────\n", true},
	}
	for _, tc := range draftCases {
		ready, reason := sessionhost.IsTmuxInputReady(tc.pane)
		if ready != tc.ready {
			t.Fatalf("case %s: got ready=%v (reason=%q), want %v", tc.name, ready, reason, tc.ready)
		}
	}

	// Verify Tier 2 defers on draft, then pastes atomically via PasteMessage when empty
	mockTmux := &pasteTrackingTmux{pane: "────\n> user typing draft\n────\n"}
	cfg, _ := setup(t, fixtureadapters.JSON{}, false)
	cfg.Mode = sessionhost.ModeInteractive
	cfg.TmuxSession = "bare-tui"
	cfg.Tmux = mockTmux
	h := openHost(t, cfg)

	flushed, err := h.EnqueueInteractive(context.Background(), "wake", "atomic payload with <angle> brackets")
	if err != nil || flushed {
		t.Fatalf("expected defer while draft present: flushed=%v err=%v", flushed, err)
	}
	mockTmux.mu.Lock()
	mockTmux.pane = "────\n>\n────\n"
	mockTmux.mu.Unlock()

	flushed, err = h.FlushInteractiveQueue(context.Background())
	if err != nil || !flushed {
		t.Fatalf("expected atomic flush when empty: flushed=%v err=%v", flushed, err)
	}
	_, keys, pastes := mockTmux.counts()
	if pastes != 1 || keys != 0 {
		t.Fatalf("expected PasteMessage=1 SendKeys=0, got pastes=%d keys=%d", pastes, keys)
	}
}

func TestSpec005_V5_UrgentPriorityPreemptsBacklog(t *testing.T) {
	// 1. Interactive queue urgent ordering + promotion + immediate wait wakeup
	mockTmux := &pasteTrackingTmux{pane: "────\n> human typing\n────\n"}
	cfg, _ := setup(t, fixtureadapters.JSON{}, false)
	cfg.Mode = sessionhost.ModeInteractive
	cfg.TmuxSession = "prio-tui"
	cfg.Tmux = mockTmux
	h := openHost(t, cfg)
	ctx := context.Background()

	_, _ = h.EnqueueInteractiveWithPriority(ctx, "s", "normal-1", false)
	_, _ = h.EnqueueInteractiveWithPriority(ctx, "s", "normal-2", false)
	_, _ = h.EnqueueInteractiveWithPriority(ctx, "s", "urgent-1", true)
	_, _ = h.EnqueueInteractiveWithPriority(ctx, "s", "urgent-2", true)
	// Promoting normal-2 to urgent moves it right after existing urgent items
	_, _ = h.EnqueueInteractiveWithPriority(ctx, "s", "normal-2", true)

	got := h.Snapshot().PendingInteractive
	want := []string{"urgent-1", "urgent-2", "normal-2", "normal-1"}
	if len(got) != len(want) {
		t.Fatalf("expected %d queued items, got %d", len(want), len(got))
	}
	for i, w := range want {
		if got[i].Prompt != w {
			t.Fatalf("interactive priority order[%d]: got %q want %q", i, got[i].Prompt, w)
		}
	}

	// 2. Headless queue urgent ordering preserves monotonic Sequence 1..N and runner writes
	hCfg, _ := setup(t, fixtureadapters.JSON{}, false)
	hh := openHost(t, hCfg)
	if err := hh.Fence(false); err != nil {
		t.Fatal(err)
	}
	if _, err := hh.Enqueue(sessionhost.Notice{ID: "n1", Reference: "norm-1"}); err != nil {
		t.Fatal(err)
	}
	if _, err := hh.Enqueue(sessionhost.Notice{ID: "n2", Reference: "norm-2"}); err != nil {
		t.Fatal(err)
	}
	if _, err := hh.Enqueue(sessionhost.Notice{ID: "u1", Reference: "urg-1", Urgent: true}); err != nil {
		t.Fatal(err)
	}
	recs := hh.Snapshot().Records
	if len(recs) != 3 || recs[0].Notice.ID != "u1" || recs[0].Sequence != 1 || recs[1].Notice.ID != "n1" || recs[1].Sequence != 2 || recs[2].Notice.ID != "n2" || recs[2].Sequence != 3 {
		t.Fatalf("unexpected headless urgent queue order/sequences: %+v", recs)
	}
	if err := hh.Fence(true); err != nil {
		t.Fatal(err)
	}
	await(t, hh, "n2", "applied")
	if st := hh.Snapshot(); st.Fence != "open" {
		t.Fatalf("expected fence open after urgent+normal headless delivery, got %q", st.Fence)
	}
}
