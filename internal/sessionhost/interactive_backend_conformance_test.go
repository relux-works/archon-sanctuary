//go:build darwin || linux

package sessionhost_test

import (
	"bytes"
	"context"
	"crypto/ed25519"
	"crypto/rand"
	"errors"
	"io"
	"net"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/relux-works/haligward-sanctuary/internal/sessiondriver/fixtureadapters"
	"github.com/relux-works/haligward-sanctuary/internal/sessionhost"
)

type syncBuffer struct {
	mu  sync.Mutex
	buf bytes.Buffer
}

func (b *syncBuffer) Write(p []byte) (int, error) {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.buf.Write(p)
}

func (b *syncBuffer) String() string {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.buf.String()
}

func TestSpec006_V1_FeatureTogglePersistenceAndPrecedence(t *testing.T) {
	home := t.TempDir()

	// Default is "native" (Phase C.2: native Sanctuary client is first-class default)
	cfg, err := sessionhost.LoadGlobalConfig(home)
	if err != nil {
		t.Fatalf("LoadGlobalConfig default: %v", err)
	}
	if cfg.Features.InteractiveBackend != sessionhost.BackendNative {
		t.Fatalf("expected default interactive_backend=native, got %q", cfg.Features.InteractiveBackend)
	}

	// Persist "tmux" via SetGlobalFeature and reload
	cfg, err = sessionhost.SetGlobalFeature(home, "interactive_backend", "tmux")
	if err != nil || cfg.Features.InteractiveBackend != sessionhost.BackendTmux {
		t.Fatalf("SetGlobalFeature tmux: cfg=%+v err=%v", cfg, err)
	}
	reloaded, err := sessionhost.LoadGlobalConfig(home)
	if err != nil || reloaded.Features.InteractiveBackend != sessionhost.BackendTmux {
		t.Fatalf("reloaded interactive_backend=%q err=%v", reloaded.Features.InteractiveBackend, err)
	}
	val, err := sessionhost.GetGlobalFeature(reloaded, "interactive_backend")
	if err != nil || val != sessionhost.BackendTmux {
		t.Fatalf("GetGlobalFeature = %v, %v", val, err)
	}

	// Fail closed on invalid backend values and unknown feature keys
	if _, err := sessionhost.SetGlobalFeature(home, "interactive_backend", "screen"); err == nil || err.Error() != "unsupported_interactive_backend" {
		t.Fatalf("expected unsupported_interactive_backend, got %v", err)
	}
	if _, err := sessionhost.SetGlobalFeature(home, "unknown_flag", "true"); err == nil || err.Error() != "unsupported_feature_key" {
		t.Fatalf("expected unsupported_feature_key, got %v", err)
	}

	// Precedence: CLI override > persisted session state > global config > default "native"
	cases := []struct {
		override, state, global, want string
	}{
		{"tmux", "native", "native", "tmux"},
		{"", "tmux", "native", "tmux"},
		{"", "", "tmux", "tmux"},
		{"", "", "", "native"},
	}
	for _, tc := range cases {
		got, err := sessionhost.ResolveInteractiveBackend(tc.override, tc.state, tc.global)
		if err != nil || got != tc.want {
			t.Fatalf("ResolveInteractiveBackend(%q,%q,%q) = %q,%v; want %q", tc.override, tc.state, tc.global, got, err, tc.want)
		}
	}
}

func TestSpec006_V2_TmuxBackendParityAndDraftGuard(t *testing.T) {
	mockTmux := &pasteTrackingTmux{pane: "────\n> human typing\n────\n"}
	tb := sessionhost.NewTmuxBackend(mockTmux)
	if tb.Name() != sessionhost.BackendTmux {
		t.Fatalf("expected backend name tmux, got %q", tb.Name())
	}

	cfg, _ := setup(t, fixtureadapters.JSON{}, false)
	cfg.Mode = sessionhost.ModeInteractive
	cfg.InteractiveBackend = sessionhost.BackendTmux
	cfg.TmuxSession = "compat-tmux"
	cfg.Tmux = mockTmux
	h := openHost(t, cfg)

	if st := h.Snapshot(); st.InteractiveBackend != sessionhost.BackendTmux {
		t.Fatalf("expected snapshot interactive_backend=tmux, got %q", st.InteractiveBackend)
	}
	flushed, err := h.EnqueueInteractive(context.Background(), "wake", "compat-message")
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
		t.Fatalf("expected PasteMessage=1 SendKeys=0 via TmuxBackend, got pastes=%d keys=%d", pastes, keys)
	}
}

func TestSpec006_V3_NativeBackendPTYLifecycleAndVTScreen(t *testing.T) {
	nb := sessionhost.NewNativeBackend()
	t.Cleanup(func() { _ = nb.Close() })
	if nb.Name() != sessionhost.BackendNative {
		t.Fatalf("expected backend name native, got %q", nb.Name())
	}

	ctx := context.Background()
	script := `printf '\033]0;busy title\007\033[32mHello Native PTY\033[0m\r\n────────────────────\r\n> \r\n────────────────────\r\n'; sleep 30`
	err := nb.Start(ctx, sessionhost.InteractiveStartSpec{
		SessionID: "native-life",
		WorkDir:   t.TempDir(),
		Command:   []string{"/bin/sh", "-c", script},
		Rows:      24,
		Cols:      80,
	})
	if err != nil {
		t.Fatalf("NativeBackend.Start: %v", err)
	}
	if !nb.IsAlive(ctx, "native-life") || nb.ProcessPID(ctx, "native-life") <= 0 {
		t.Fatalf("expected live native PTY with valid PID, alive=%v pid=%d", nb.IsAlive(ctx, "native-life"), nb.ProcessPID(ctx, "native-life"))
	}

	deadline := time.Now().Add(3 * time.Second)
	var screen string
	for time.Now().Before(deadline) {
		screen, _ = nb.CaptureScreen(ctx, "native-life")
		if strings.Contains(screen, "Hello Native PTY") && strings.Contains(screen, ">") {
			break
		}
		time.Sleep(20 * time.Millisecond)
	}
	if strings.ContainsRune(screen, '\x1b') || strings.Contains(screen, "busy title") {
		t.Fatalf("CaptureScreen leaked escape or OSC title: %q", screen)
	}
	if ready, reason := sessionhost.IsInputReady(screen); !ready {
		t.Fatalf("expected IsInputReady=true on empty native prompt, got ready=%v reason=%q screen=%q", ready, reason, screen)
	}

	if err := nb.Stop(ctx, "native-life"); err != nil {
		t.Fatalf("NativeBackend.Stop: %v", err)
	}
	if nb.IsAlive(ctx, "native-life") {
		t.Fatal("expected native PTY dead after Stop")
	}
}

func TestSpec006_V4_NativeBackendTier1WaitPriorityAndTier2BracketedPaste(t *testing.T) {
	dir := t.TempDir()
	rawLog := filepath.Join(dir, "raw_stdin.bin")
	tuiScript := filepath.Join(dir, "sim_tui.py")
	pyCode := `import os, sys, tty, termios
fd = sys.stdin.fileno()
old = termios.tcgetattr(fd)
tty.setraw(fd)
buf = bytearray()
logf = open(sys.argv[1], "ab", buffering=0)
def redraw():
    sys.stdout.write("\r\x1b[2K> " + buf.decode("utf-8", "replace"))
    sys.stdout.flush()
sys.stdout.write("────────────────────\r\n")
redraw()
try:
    while True:
        b = os.read(fd, 1)
        if not b:
            break
        logf.write(b)
        if b == b"\x15": # Ctrl-U clear line
            buf.clear()
            redraw()
        elif b in (b"\r", b"\n"):
            line = buf.decode("utf-8", "replace")
            buf.clear()
            sys.stdout.write(f"\r\nSUBMITTED:{line}\r\n")
            redraw()
        elif b == b"\x03":
            break
        else:
            buf.extend(b)
            redraw()
finally:
    termios.tcsetattr(fd, termios.TCSADRAIN, old)
    logf.close()
`
	if err := os.WriteFile(tuiScript, []byte(pyCode), 0700); err != nil {
		t.Fatal(err)
	}

	cfg, _ := setup(t, fixtureadapters.JSON{}, false)
	cfg.Mode = sessionhost.ModeInteractive
	cfg.InteractiveBackend = sessionhost.BackendNative
	cfg.Workspace = dir
	h := openHost(t, cfg)
	sock, _ := startTestHostServer(t, h)

	ctx := context.Background()
	if _, err := h.StartInteractive(ctx, sessionhost.InteractiveStartSpec{
		WorkDir: dir,
		Command: []string{"python3", "-u", tuiScript, rawLog},
		Rows:    24,
		Cols:    100,
	}); err != nil {
		t.Fatalf("StartInteractive native: %v", err)
	}

	// Wait until simulated TUI renders its empty "> " prompt
	deadline := time.Now().Add(3 * time.Second)
	for time.Now().Before(deadline) {
		screen, _ := h.InteractiveBackend().CaptureScreen(ctx, h.InteractiveSessionID())
		if ready, _ := sessionhost.IsInputReady(screen); ready {
			break
		}
		time.Sleep(25 * time.Millisecond)
	}

	// 1. Tier 1 Strict Priority: while `wait` subscriber is connected, ZERO PTY master writes!
	waitDone := make(chan sessionhost.Response, 1)
	waitErr := make(chan error, 1)
	go func() {
		resp, err := sessionhost.Wait(ctx, sock, cfg.Execution, 5*time.Second)
		if err != nil {
			waitErr <- err
			return
		}
		waitDone <- resp
	}()
	deadline = time.Now().Add(2 * time.Second)
	for h.WaitSubscriberCount() < 1 && time.Now().Before(deadline) {
		time.Sleep(5 * time.Millisecond)
	}

	if _, err := h.EnqueueInteractive(ctx, "wake:tier1", "TIER1-NATIVE-OUT-OF-BAND"); err != nil {
		t.Fatalf("EnqueueInteractive tier1: %v", err)
	}
	select {
	case err := <-waitErr:
		t.Fatalf("wait err: %v", err)
	case resp := <-waitDone:
		if resp.Code != "ok" || resp.WaitDelivery == nil || !strings.Contains(resp.WaitDelivery.Combined, "TIER1-NATIVE-OUT-OF-BAND") {
			t.Fatalf("unexpected tier1 delivery: %+v", resp)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("tier1 wait timed out on native backend")
	}
	if rawBytes, _ := os.ReadFile(rawLog); len(rawBytes) != 0 {
		t.Fatalf("Tier 1 leaked bytes to native PTY master: %q", string(rawBytes))
	}

	// 2. Tier 2 Empty-Input Draft Guard: type unsent draft into PTY -> delivery MUST defer!
	if err := h.InteractiveBackend().SendKeys(ctx, h.InteractiveSessionID(), "h"); err != nil {
		t.Fatalf("send draft char: %v", err)
	}
	deadline = time.Now().Add(2 * time.Second)
	for time.Now().Before(deadline) {
		screen, _ := h.InteractiveBackend().CaptureScreen(ctx, h.InteractiveSessionID())
		if ready, reason := sessionhost.IsInputReady(screen); !ready && reason == "user_typing" {
			break
		}
		time.Sleep(20 * time.Millisecond)
	}
	flushed, err := h.EnqueueInteractive(ctx, "wake:tier2", "TIER2-NATIVE-BRACKETED-PASTE")
	if err != nil || flushed {
		t.Fatalf("expected Tier 2 defer while human draft present: flushed=%v err=%v", flushed, err)
	}
	if got := len(h.Snapshot().PendingInteractive); got != 1 {
		t.Fatalf("expected 1 deferred item in PendingInteractive, got %d", got)
	}

	// 3. Clear draft (<C-u>) -> Tier 2 pastes atomic bracketed paste (\x1b[200~...\x1b[201~ + \r)!
	if err := h.InteractiveBackend().SendKeys(ctx, h.InteractiveSessionID(), "<C-u>"); err != nil {
		t.Fatalf("clear draft: %v", err)
	}
	deadline = time.Now().Add(2 * time.Second)
	for time.Now().Before(deadline) {
		screen, _ := h.InteractiveBackend().CaptureScreen(ctx, h.InteractiveSessionID())
		if ready, _ := sessionhost.IsInputReady(screen); ready {
			break
		}
		time.Sleep(20 * time.Millisecond)
	}

	flushed, err = h.FlushInteractiveQueue(ctx)
	if err != nil || !flushed {
		t.Fatalf("expected Tier 2 native paste flush: flushed=%v err=%v", flushed, err)
	}
	deadline = time.Now().Add(3 * time.Second)
	var rawBytes []byte
	wantSeq := "\x1b[200~TIER2-NATIVE-BRACKETED-PASTE\x1b[201~"
	for time.Now().Before(deadline) {
		rawBytes, _ = os.ReadFile(rawLog)
		if strings.Contains(string(rawBytes), wantSeq) && bytes.HasSuffix(rawBytes, []byte{'\r'}) {
			break
		}
		time.Sleep(20 * time.Millisecond)
	}
	if !strings.Contains(string(rawBytes), wantSeq) || !bytes.Contains(rawBytes, []byte("\x1b[201~\r")) {
		t.Fatalf("expected atomic bracketed paste + CR on PTY master, got raw=%q", string(rawBytes))
	}
}

func TestSpec006_V5_StreamingAttachResizeDetachReplayAndTLS13(t *testing.T) {
	homeDir := t.TempDir()
	dir := t.TempDir()

	cfg, _ := setup(t, fixtureadapters.JSON{}, false)
	cfg.Mode = sessionhost.ModeInteractive
	cfg.InteractiveBackend = sessionhost.BackendNative
	cfg.AccessMode = sessionhost.AccessRemote
	cfg.Workspace = dir
	h := openHost(t, cfg)
	sock, _ := startTestHostServer(t, h)

	// Start TLS 1.3 remote listener alongside Unix host.sock
	pub, priv, err := ed25519.GenerateKey(rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	authPath := filepath.Join(homeDir, "authorized_keys")
	if err := os.WriteFile(authPath, []byte(sessionhost.FormatOpenSSHEd25519AuthorizedKey(pub, "lead@test")+"\n"), 0600); err != nil {
		t.Fatal(err)
	}
	tcpLn, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	tlsCtx, tlsCancel := context.WithCancel(context.Background())
	defer tlsCancel()
	go func() {
		_ = sessionhost.ServeTLS(tlsCtx, tcpLn, h, authPath, 2*time.Second)
	}()

	// Interactive shell emitting scrollback and reporting live stty size on "SZ"
	script := `echo SCROLLBACK-LINE-1; while IFS= read -r line; do case "$line" in SZ) stty size;; QUIT) break;; *) echo "ECHO:$line";; esac; done`
	ctx := context.Background()
	if _, err := h.StartInteractive(ctx, sessionhost.InteractiveStartSpec{
		WorkDir: dir,
		Command: []string{"/bin/sh", "-c", script},
		Rows:    24,
		Cols:    80,
	}); err != nil {
		t.Fatalf("StartInteractive: %v", err)
	}
	deadline := time.Now().Add(3 * time.Second)
	for time.Now().Before(deadline) {
		screen, _ := h.InteractiveBackend().CaptureScreen(ctx, h.InteractiveSessionID())
		if strings.Contains(screen, "SCROLLBACK-LINE-1") {
			break
		}
		time.Sleep(20 * time.Millisecond)
	}

	// 1. Attach #1 over host.sock: verify replay, zero alt-screen/mouse-hijack, live SIGWINCH resize, and Ctrl-] d detach!
	conn1, err := sessionhost.DialAttachUnix(ctx, sock)
	if err != nil {
		t.Fatalf("DialAttachUnix: %v", err)
	}
	inR1, inW1 := io.Pipe()
	out1 := &syncBuffer{}
	resize1 := make(chan sessionhost.WinSize, 4)
	prefix, enabled, _ := sessionhost.ParseDetachKey("ctrl-]")
	attach1Done := make(chan error, 1)
	go func() {
		attach1Done <- sessionhost.AttachNativeStream(ctx, conn1, cfg.Execution, sessionhost.WinSize{Rows: 24, Cols: 80}, inR1, out1, resize1, sessionhost.NewDetachFilter(prefix, enabled))
	}()

	deadline = time.Now().Add(3 * time.Second)
	for !strings.Contains(out1.String(), "SCROLLBACK-LINE-1") && time.Now().Before(deadline) {
		time.Sleep(15 * time.Millisecond)
	}
	if !strings.Contains(out1.String(), "SCROLLBACK-LINE-1") {
		t.Fatalf("expected scrollback replay on attach #1, got %q", out1.String())
	}
	// Founder UX Invariant: NEVER inject alternate screen or mouse-wheel-to-arrow-key hijack sequences!
	for _, forbidden := range []string{"\x1b[?1049h", "\x1b[?47h", "\x1b[?1000h", "\x1b[?1006h", "\x1b[?1007h"} {
		if strings.Contains(out1.String(), forbidden) {
			t.Fatalf("attach emitted forbidden alt-screen/mouse-hijack sequence %q in %q", forbidden, out1.String())
		}
	}

	// Send live resize 37x111 and query stty size inside the PTY!
	resize1 <- sessionhost.WinSize{Rows: 37, Cols: 111}
	time.Sleep(100 * time.Millisecond)
	_, _ = inW1.Write([]byte("SZ\r"))
	deadline = time.Now().Add(3 * time.Second)
	for !strings.Contains(out1.String(), "37 111") && time.Now().Before(deadline) {
		time.Sleep(15 * time.Millisecond)
	}
	if !strings.Contains(out1.String(), "37 111") {
		t.Fatalf("expected live resize 37 111 reflected in PTY stty size, got %q", out1.String())
	}

	// Detach cleanly via Ctrl-] d -> PTY session MUST stay alive!
	_, _ = inW1.Write([]byte{0x1d, 'd'})
	_ = inW1.Close()
	select {
	case aerr := <-attach1Done:
		if !errors.Is(aerr, sessionhost.ErrAttachDetached) {
			t.Fatalf("expected ErrAttachDetached on Ctrl-] d, got %v", aerr)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("attach #1 did not detach cleanly")
	}
	if !h.InteractiveBackend().IsAlive(ctx, h.InteractiveSessionID()) {
		t.Fatal("native PTY session died after client detach")
	}

	// 2. Re-Attach #2 over Remote TLS 1.3: verify scrollback replay + bidirectional echo!
	conn2, err := sessionhost.DialAttachTLS(ctx, tcpLn.Addr().String(), priv)
	if err != nil {
		t.Fatalf("DialAttachTLS: %v", err)
	}
	inR2, inW2 := io.Pipe()
	out2 := &syncBuffer{}
	attach2Done := make(chan error, 1)
	go func() {
		attach2Done <- sessionhost.AttachNativeStream(ctx, conn2, cfg.Execution, sessionhost.WinSize{Rows: 37, Cols: 111}, inR2, out2, nil, sessionhost.NewDetachFilter(prefix, enabled))
	}()
	deadline = time.Now().Add(3 * time.Second)
	for (!strings.Contains(out2.String(), "SCROLLBACK-LINE-1") || !strings.Contains(out2.String(), "37 111")) && time.Now().Before(deadline) {
		time.Sleep(15 * time.Millisecond)
	}
	if !strings.Contains(out2.String(), "SCROLLBACK-LINE-1") || !strings.Contains(out2.String(), "37 111") {
		t.Fatalf("re-attach over TLS 1.3 missing replay state: %q", out2.String())
	}
	_, _ = inW2.Write([]byte("TLS-PING\r"))
	deadline = time.Now().Add(3 * time.Second)
	for !strings.Contains(out2.String(), "ECHO:TLS-PING") && time.Now().Before(deadline) {
		time.Sleep(15 * time.Millisecond)
	}
	if !strings.Contains(out2.String(), "ECHO:TLS-PING") {
		t.Fatalf("re-attach over TLS 1.3 failed bidirectional echo: %q", out2.String())
	}
	_, _ = inW2.Write([]byte{0x1d, 'd'})
	_ = inW2.Close()
	select {
	case aerr := <-attach2Done:
		if !errors.Is(aerr, sessionhost.ErrAttachDetached) {
			t.Fatalf("expected ErrAttachDetached on TLS detach, got %v", aerr)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("TLS re-attach did not detach cleanly")
	}

	// 3. Negative Control: AccessLocked MUST refuse streaming attach with access_locked!
	lCfg, _ := setup(t, fixtureadapters.JSON{}, false)
	lCfg.Mode = sessionhost.ModeInteractive
	lCfg.InteractiveBackend = sessionhost.BackendNative
	lCfg.AccessMode = sessionhost.AccessLocked
	lh := openHost(t, lCfg)
	lSock, _ := startTestHostServer(t, lh)
	lConn, err := sessionhost.DialAttachUnix(ctx, lSock)
	if err != nil {
		t.Fatalf("dial locked host: %v", err)
	}
	if err := sessionhost.AttachNativeStream(ctx, lConn, lCfg.Execution, sessionhost.WinSize{Rows: 24, Cols: 80}, nil, nil, nil, nil); err == nil || err.Error() != sessionhost.ErrAccessLocked.Error() {
		t.Fatalf("expected access_locked on attach in locked mode, got %v", err)
	}
}

func TestSpec006_V6_GuideExposesInteractiveBackend(t *testing.T) {
	st := sessionhost.State{
		Execution:                  "demo-native",
		Adapter:                    "json-fixture",
		Mode:                       sessionhost.ModeInteractive,
		InteractiveBackend:         sessionhost.BackendNative,
		InteractiveScrollbackLines: 50000,
		InteractiveScrollMode:      sessionhost.ScrollModeNative,
		InteractiveDetachKey:       "ctrl-b d",
		AccessMode:                 sessionhost.AccessLocal,
		InputState:                 sessionhost.InputIdle,
	}
	guide := sessionhost.RenderGuide(st)
	for _, want := range []string{
		"**Interactive Backend**: `native`",
		"**Scrollback**: `50000` lines",
		"**Scroll Mode**: `native`",
		"**Detach Key**: `ctrl-b d`",
		"features set interactive_backend native",
		"interactive_scrollback_lines",
		"interactive_scroll_mode",
		"interactive_detach_key",
		"haligward-sanctuary attach --execution demo-native",
	} {
		if !strings.Contains(guide, want) {
			t.Fatalf("RenderGuide missing %q:\n%s", want, guide)
		}
	}
}

func TestSpec006_V7_FounderUXScrollbackScrollModeAndDetachKeyConfig(t *testing.T) {
	home := t.TempDir()

	// 1. Out-of-the-box defaults: 50,000 scrollback lines (~15.26 MiB), native scroll ON, ctrl-] d detach
	cfg, err := sessionhost.LoadGlobalConfig(home)
	if err != nil {
		t.Fatalf("LoadGlobalConfig: %v", err)
	}
	if cfg.Features.InteractiveScrollbackLines != 50000 {
		t.Fatalf("expected default interactive_scrollback_lines=50000, got %d", cfg.Features.InteractiveScrollbackLines)
	}
	if cfg.Features.InteractiveScrollMode != sessionhost.ScrollModeNative {
		t.Fatalf("expected default interactive_scroll_mode=native, got %q", cfg.Features.InteractiveScrollMode)
	}
	if cfg.Features.InteractiveDetachKey != "ctrl-] d" {
		t.Fatalf("expected default interactive_detach_key='ctrl-] d', got %q", cfg.Features.InteractiveDetachKey)
	}
	if capBytes := sessionhost.ScrollbackRingBytes(50000); capBytes < 8<<20 || capBytes > 16<<20 {
		t.Fatalf("expected 50000-line ring byte cap in [8 MiB, 16 MiB], got %d", capBytes)
	}

	// 2. Persist & reload all 3 new feature toggles
	if _, err := sessionhost.SetGlobalFeature(home, "interactive_scrollback_lines", "120000"); err != nil {
		t.Fatalf("set interactive_scrollback_lines: %v", err)
	}
	if _, err := sessionhost.SetGlobalFeature(home, "interactive_scroll_mode", "passthrough"); err != nil {
		t.Fatalf("set interactive_scroll_mode: %v", err)
	}
	if _, err := sessionhost.SetGlobalFeature(home, "interactive_detach_key", "ctrl-p ctrl-q"); err != nil {
		t.Fatalf("set interactive_detach_key: %v", err)
	}
	reloaded, err := sessionhost.LoadGlobalConfig(home)
	if err != nil {
		t.Fatalf("reload config: %v", err)
	}
	if v, err := sessionhost.GetGlobalFeature(reloaded, "interactive_scrollback_lines"); err != nil || v != 120000 {
		t.Fatalf("get interactive_scrollback_lines = %v, %v", v, err)
	}
	if v, err := sessionhost.GetGlobalFeature(reloaded, "interactive_scroll_mode"); err != nil || v != "passthrough" {
		t.Fatalf("get interactive_scroll_mode = %v, %v", v, err)
	}
	if v, err := sessionhost.GetGlobalFeature(reloaded, "interactive_detach_key"); err != nil || v != "ctrl-p ctrl-q" {
		t.Fatalf("get interactive_detach_key = %v, %v", v, err)
	}

	// 3. Negative controls (fail closed on invalid values)
	for _, bad := range []string{"0", "-10", "50", "9999999", "notanint"} {
		if _, err := sessionhost.SetGlobalFeature(home, "interactive_scrollback_lines", bad); err == nil || err.Error() != "unsupported_interactive_scrollback_lines" {
			t.Fatalf("expected unsupported_interactive_scrollback_lines for %q, got %v", bad, err)
		}
	}
	for _, bad := range []string{"", "raw", "tmux"} {
		if _, err := sessionhost.SetGlobalFeature(home, "interactive_scroll_mode", bad); err == nil || err.Error() != "unsupported_interactive_scroll_mode" {
			t.Fatalf("expected unsupported_interactive_scroll_mode for %q, got %v", bad, err)
		}
	}
	for _, bad := range []string{"", "d", "ctrl-1", "ctrl-a b c", "alt-x"} {
		if _, err := sessionhost.SetGlobalFeature(home, "interactive_detach_key", bad); err == nil || err.Error() != "invalid_detach_key" {
			t.Fatalf("expected invalid_detach_key for %q, got %v", bad, err)
		}
	}

	// 4. Precedence checks
	if got, err := sessionhost.ResolveInteractiveScrollbackLines(2000, 10000, 50000); err != nil || got != 2000 {
		t.Fatalf("scrollback override precedence = %d,%v", got, err)
	}
	if got, err := sessionhost.ResolveInteractiveScrollMode("", "native", "passthrough"); err != nil || got != "native" {
		t.Fatalf("scroll mode state precedence = %q,%v", got, err)
	}
	if got, err := sessionhost.ResolveInteractiveDetachKey("ctrl-a x", "ctrl-b d", "ctrl-] d"); err != nil || got != "ctrl-a x" {
		t.Fatalf("detach key override precedence = %q,%v", got, err)
	}

	// 5. Custom two-key DetachChord filter (whole & split)
	chord, err := sessionhost.ParseDetachChord("ctrl-p ctrl-q")
	if err != nil || !chord.Enabled || chord.Prefix != 0x10 || chord.Second != 0x11 || chord.Normalized != "ctrl-p ctrl-q" {
		t.Fatalf("ParseDetachChord(ctrl-p ctrl-q) = %+v, %v", chord, err)
	}
	df := sessionhost.NewDetachFilterFromChord(chord)
	f1, d1 := df.Feed([]byte("hello\x10"))
	f2, d2 := df.Feed([]byte("\x11tail"))
	if string(f1) != "hello" || d1 || len(f2) != 0 || !d2 {
		t.Fatalf("custom chord split detach = (%q,%v) (%q,%v)", f1, d1, f2, d2)
	}

	// 6. Bounded RingBuffer line-cap + lazy growth
	rb := sessionhost.NewBoundedRingBuffer(2<<20, 100)
	for i := 1; i <= 150; i++ {
		rb.Write([]byte("line-" + string(rune('0'+(i/100)%10)) + string(rune('0'+(i/10)%10)) + string(rune('0'+i%10)) + "\n"))
	}
	retained := string(rb.Bytes())
	if strings.Contains(retained, "line-050\n") || !strings.Contains(retained, "line-051\n") || !strings.Contains(retained, "line-150\n") {
		t.Fatalf("expected exact last 100 lines retained, got prefix=%q", retained[:min(len(retained), 80)])
	}

	// 7. ScrollModeFilter: native strips alt-screen & mouse-hijack (even split byte-by-byte & combined CSI), preserves SGR/?25/?2004
	sample := "\x1b[?1049h\x1b[?2004;1000;1006;25h\x1b[?1007h\x1b[32mGREEN\x1b[0m\x1b[?1049l"
	wantNative := "\x1b[?2004;25h\x1b[32mGREEN\x1b[0m"
	nfWhole := sessionhost.NewScrollModeFilter(sessionhost.ScrollModeNative)
	gotWhole := string(nfWhole.Filter([]byte(sample))) + string(nfWhole.Flush())
	if gotWhole != wantNative {
		t.Fatalf("native ScrollModeFilter whole = %q, want %q", gotWhole, wantNative)
	}
	nfSplit := sessionhost.NewScrollModeFilter(sessionhost.ScrollModeNative)
	var splitOut bytes.Buffer
	for i := 0; i < len(sample); i++ {
		splitOut.Write(nfSplit.Filter([]byte{sample[i]}))
	}
	splitOut.Write(nfSplit.Flush())
	if splitOut.String() != wantNative {
		t.Fatalf("native ScrollModeFilter byte-split = %q, want %q", splitOut.String(), wantNative)
	}
	pf := sessionhost.NewScrollModeFilter(sessionhost.ScrollModePassthrough)
	if gotPass := string(pf.Filter([]byte(sample))) + string(pf.Flush()); gotPass != sample {
		t.Fatalf("passthrough ScrollModeFilter modified stream: %q", gotPass)
	}

	// 8. Live AttachNativeStreamWithOptions over host.sock: native filters child alt-screen/mouse-hijack; passthrough preserves it!
	dir := t.TempDir()
	hCfg, _ := setup(t, fixtureadapters.JSON{}, false)
	hCfg.Mode = sessionhost.ModeInteractive
	hCfg.InteractiveBackend = sessionhost.BackendNative
	hCfg.InteractiveScrollbackLines = 500
	hCfg.Workspace = dir
	h := openHost(t, hCfg)
	sock, _ := startTestHostServer(t, h)
	ctx := context.Background()
	script := `printf '\033[?1049h\033[?1000h\033[?1006h\033[?1007h\033[?2004hSCROLLMODE-PAYLOAD\r\n'; sleep 30`
	if _, err := h.StartInteractive(ctx, sessionhost.InteractiveStartSpec{
		WorkDir: dir,
		Command: []string{"/bin/sh", "-c", script},
		Rows:    24,
		Cols:    80,
	}); err != nil {
		t.Fatalf("StartInteractive: %v", err)
	}
	deadline := time.Now().Add(3 * time.Second)
	for time.Now().Before(deadline) {
		scr, _ := h.InteractiveBackend().CaptureScreen(ctx, h.InteractiveSessionID())
		if strings.Contains(scr, "SCROLLMODE-PAYLOAD") {
			break
		}
		time.Sleep(15 * time.Millisecond)
	}

	// Native attach strips child's ?1049h/?1000h/?1006h/?1007h while keeping ?2004h & payload
	c1, err := sessionhost.DialAttachUnix(ctx, sock)
	if err != nil {
		t.Fatal(err)
	}
	inR1, inW1 := io.Pipe()
	out1 := &syncBuffer{}
	done1 := make(chan error, 1)
	go func() {
		done1 <- sessionhost.AttachNativeStreamWithOptions(ctx, c1, hCfg.Execution, sessionhost.WinSize{Rows: 24, Cols: 80}, inR1, out1, nil, sessionhost.NewDetachFilterFromChord(chord), sessionhost.ScrollModeNative)
	}()
	deadline = time.Now().Add(3 * time.Second)
	for !strings.Contains(out1.String(), "SCROLLMODE-PAYLOAD") && time.Now().Before(deadline) {
		time.Sleep(15 * time.Millisecond)
	}
	_, _ = inW1.Write([]byte{0x10, 0x11}) // custom detach chord ctrl-p ctrl-q
	_ = inW1.Close()
	if aerr := <-done1; !errors.Is(aerr, sessionhost.ErrAttachDetached) {
		t.Fatalf("native custom-chord detach = %v", aerr)
	}
	if !strings.Contains(out1.String(), "\x1b[?2004h") || !strings.Contains(out1.String(), "SCROLLMODE-PAYLOAD") {
		t.Fatalf("native attach missing allowed sequence or payload: %q", out1.String())
	}
	for _, blocked := range []string{"\x1b[?1049h", "\x1b[?1000h", "\x1b[?1006h", "\x1b[?1007h"} {
		if strings.Contains(out1.String(), blocked) {
			t.Fatalf("native scroll_mode leaked blocked sequence %q in %q", blocked, out1.String())
		}
	}

	// Passthrough attach on the SAME running session receives the raw ?1049h & ?1000h escapes!
	c2, err := sessionhost.DialAttachUnix(ctx, sock)
	if err != nil {
		t.Fatal(err)
	}
	inR2, inW2 := io.Pipe()
	out2 := &syncBuffer{}
	done2 := make(chan error, 1)
	go func() {
		done2 <- sessionhost.AttachNativeStreamWithOptions(ctx, c2, hCfg.Execution, sessionhost.WinSize{Rows: 24, Cols: 80}, inR2, out2, nil, sessionhost.NewDetachFilterFromChord(chord), sessionhost.ScrollModePassthrough)
	}()
	deadline = time.Now().Add(3 * time.Second)
	for !strings.Contains(out2.String(), "SCROLLMODE-PAYLOAD") && time.Now().Before(deadline) {
		time.Sleep(15 * time.Millisecond)
	}
	_, _ = inW2.Write([]byte{0x10, 0x11})
	_ = inW2.Close()
	if aerr := <-done2; !errors.Is(aerr, sessionhost.ErrAttachDetached) {
		t.Fatalf("passthrough detach = %v", aerr)
	}
	if !strings.Contains(out2.String(), "\x1b[?1049h") || !strings.Contains(out2.String(), "\x1b[?1000h") {
		t.Fatalf("passthrough scroll_mode did not preserve raw escapes: %q", out2.String())
	}
}
