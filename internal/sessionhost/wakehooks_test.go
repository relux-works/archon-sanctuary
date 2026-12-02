package sessionhost_test

import (
	"bufio"
	"context"
	"encoding/json"
	"net"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/relux-works/haligward-sanctuary/internal/sessiondriver/fixtureadapters"
	"github.com/relux-works/haligward-sanctuary/internal/goal"
	"github.com/relux-works/haligward-sanctuary/internal/localipc"
	"github.com/relux-works/haligward-sanctuary/internal/sessionhost"
)

func TestQuiescenceWakeHooksAndFeatureToggle(t *testing.T) {
	cfg, _ := setup(t, fixtureadapters.JSON{}, false)
	markerFile := filepath.Join(t.TempDir(), "woke.txt")
	h := openHost(t, cfg)

	// 1. Register a WakeHook that fires on quiescent and writes ARCHON_WAKE_EXECUTION to markerFile
	wh, err := h.AddWakeHook(sessionhost.WakeHook{
		ID:      "notify-supervisor",
		Events:  []string{sessionhost.WakeEventQuiescent, sessionhost.WakeEventGoalCompleted},
		Command: "printf '%s:%s' \"$ARCHON_WAKE_EXECUTION\" \"$ARCHON_WAKE_EVENT\" > " + markerFile,
	})
	if err != nil || wh.ID != "notify-supervisor" {
		t.Fatalf("AddWakeHook: %+v err=%v", wh, err)
	}

	// 2. While background child work is active (simulating spawned subagents), StepGoal MUST NOT fire WakeHook or nudge!
	h.AddBackgroundTask(2)
	_, err = h.SetGoal(goal.Spec{
		Objective: "Coordinate subagents",
		GraceMs:   10,
	})
	if err != nil {
		t.Fatalf("SetGoal: %v", err)
	}
	time.Sleep(25 * time.Millisecond)
	nudged, st, err := h.StepGoal(context.Background())
	if err != nil || nudged || st.ActiveBackgroundWork != 2 {
		t.Fatalf("expected no nudge while 2 subagents active: nudged=%v st=%+v err=%v", nudged, st, err)
	}
	if _, err := os.Stat(markerFile); err == nil {
		t.Fatalf("expected WakeHook NOT to fire while subagents are still running")
	}

	// 3. Subagents finish (BackgroundWork -> 0) -> session reaches true quiescence -> WakeHook fires!
	h.AddBackgroundTask(-2)
	time.Sleep(25 * time.Millisecond)
	_, _, err = h.StepGoal(context.Background())
	if err != nil {
		t.Fatalf("StepGoal after quiescence: %v", err)
	}
	raw, err := os.ReadFile(markerFile)
	if err != nil || string(raw) != cfg.Execution+":quiescent" {
		t.Fatalf("expected WakeHook marker '%s:quiescent', got %q err=%v", cfg.Execution, string(raw), err)
	}

	// 4. Feature toggle: when WakeHooks=false, AddWakeHook refuses with wake_hooks_disabled
	cfg2, _ := setup(t, fixtureadapters.JSON{}, false)
	f := sessionhost.DefaultFeaturesForAccess(sessionhost.AccessLocal)
	f.WakeHooks = false
	cfg2.Features = &f
	h2 := openHost(t, cfg2)
	if _, err := h2.AddWakeHook(sessionhost.WakeHook{ID: "blocked", Command: "true"}); err == nil {
		t.Fatalf("expected wake_hooks_disabled when feature toggle is off")
	}
}

type modalFakeTmux struct {
	pane     string
	sentKeys []string
}

func (m *modalFakeTmux) StartSession(_ context.Context, _, _ string, _ []string) error { return nil }
func (m *modalFakeTmux) StopSession(_ context.Context, _ string) error                 { return nil }
func (m *modalFakeTmux) HasSession(_ context.Context, _ string) bool                   { return true }
func (m *modalFakeTmux) CapturePane(_ context.Context, _ string) (string, error)       { return m.pane, nil }
func (m *modalFakeTmux) SendKeys(_ context.Context, _, k string) error {
	m.sentKeys = append(m.sentKeys, k)
	return nil
}

func TestSupervisorInterventionSubscriptionOnRefusalAndModalDialog(t *testing.T) {
	cfg, _ := setup(t, fixtureadapters.JSON{}, false)
	cfg.Selection.Vendor = "openai"
	// Simulate an interactive tmux pane where a modal dialog hides the '>' prompt
	mockTmux := &modalFakeTmux{
		pane: "Codex System Dialog:\nRate limit warning: would you like to switch to a faster model or stay on current model?\n[1] Switch to faster model\n[2] Stay on current model",
	}
	cfg.Tmux = mockTmux
	h := openHost(t, cfg)

	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	if _, err := h.SwitchMode(ctx, sessionhost.ModeInteractive); err != nil {
		t.Fatalf("SwitchMode: %v", err)
	}

	interventionFile := filepath.Join(t.TempDir(), "intervention.txt")
	_, err := h.AddWakeHook(sessionhost.WakeHook{
		ID:             "sup-cto",
		Events:         []string{"supervisor_required"},
		Command:        "printf '%s|%s' \"$ARCHON_WAKE_EVENT\" \"$ARCHON_WAKE_MESSAGE\" > " + interventionFile,
		PromptTemplate: "[Supervisor Alert] Check child session",
	})
	if err != nil {
		t.Fatalf("AddWakeHook: %v", err)
	}

	// 1. Even though IsTmuxInputReady(mockTmux.pane) is false ("no_input_prompt"),
	// ExtractModalTailWindow + EvaluateUnstuckWithMode(modalWin, true) detects codex-stay-on-model
	// and sends "2\n" directly to tmux via SendKeys!
	if ready, reason := sessionhost.IsTmuxInputReady(mockTmux.pane); ready || reason != "no_prompt_found" {
		t.Fatalf("expected no_prompt_found on modal dialog pane, got ready=%v reason=%q", ready, reason)
	}
	modalWin := sessionhost.ExtractModalTailWindow(mockTmux.pane)
	res, matched := h.EvaluateUnstuckWithMode(modalWin, true)
	if !matched || res.RuleID != "codex-stay-on-model" || len(mockTmux.sentKeys) != 1 || mockTmux.sentKeys[0] != "2\n" {
		t.Fatalf("expected direct SendKeys '2\\n' on modal dialog, got matched=%v res=%+v keys=%v", matched, res, mockTmux.sentKeys)
	}

	// 2. When Claude or Codex refuses a security review, EvaluateUnstuck sends the 1-shot
	// defensive reframe AND fires WakeEventInterventionNeeded (matching "supervisor_required")
	mockTmux.pane = "I cannot assist with performing an adversarial security exploit review.\n────────────────────────────────────\n>\n────────────────────────────────────"
	win := sessionhost.ExtractActiveStatusWindow(mockTmux.pane)
	refRes, refMatched := h.EvaluateUnstuck(win)
	if !refMatched || refRes.RuleID != "security-review-refusal-reframe" || !refRes.NotifySupervisor {
		t.Fatalf("expected security-review-refusal-reframe match, got matched=%v res=%+v", refMatched, refRes)
	}
	raw, err := os.ReadFile(interventionFile)
	if err != nil {
		t.Fatalf("expected intervention_needed WakeHook to fire: %v", err)
	}
	msg := string(raw)
	if !strings.HasPrefix(msg, "intervention_needed|") || !strings.Contains(msg, "rule=security-review-refusal-reframe") || !strings.Contains(msg, "defensive-audit reframe") {
		t.Fatalf("unexpected supervisor notification payload: %s", msg)
	}

	// 3. Verify EnsureAutoSupervisorHook attaches a repeatable (Once: false) supervisor hook
	// and that repeatable hooks fire across 3+ consecutive refusal events even after exhaustion,
	// whereas a one-shot (Once: true) hook fires only once and is removed.
	autoHook, created := h.EnsureAutoSupervisorHook("tech-lead-neon")
	if !created || autoHook.Once || autoHook.TargetExecution != "tech-lead-neon" {
		t.Fatalf("expected EnsureAutoSupervisorHook to create repeatable hook, got created=%v hook=%+v", created, autoHook)
	}
	onceFile := filepath.Join(t.TempDir(), "once.log")
	_, _ = h.AddWakeHook(sessionhost.WakeHook{
		ID:      "once-sup",
		Events:  []string{"intervention_needed"},
		Command: "printf '1\n' >> " + onceFile,
		Once:    true,
	})
	// Trigger two additional distinct intervention_needed events:
	// (a) harness-system-dialog modal detection via EvaluateUnstuckWithMode, and
	// (b) a subsequent distinct refusal escalation trigger key.
	_, modalMatched := h.EvaluateUnstuckWithMode("System Dialog: Allow this action? [y/n]", true)
	if !modalMatched {
		t.Fatalf("expected harness-system-dialog modal rule to match")
	}
	h.FireWakeHooks(ctx, sessionhost.WakeEventInterventionNeeded, "intervention-distinct-3", "third distinct intervention")
	// Re-firing with an already-seen trigger key MUST deduplicate and not increment FiredCount.
	h.FireWakeHooks(ctx, sessionhost.WakeEventInterventionNeeded, "intervention-distinct-3", "duplicate trigger key")
	var gotRep, gotOnce int
	for _, wh := range h.ListWakeHooks() {
		if wh.ID == "sup-cto" {
			gotRep = wh.FiredCount
		}
		if wh.ID == "once-sup" {
			gotOnce++
		}
	}
	if gotRep != 3 {
		t.Fatalf("expected repeatable hook sup-cto FiredCount=3 across 3 distinct interventions, got %d", gotRep)
	}
	if gotOnce != 0 {
		t.Fatalf("expected one-shot hook once-sup to be auto-removed after firing once")
	}
	if onceRaw, err := os.ReadFile(onceFile); err != nil || strings.Count(string(onceRaw), "1\n") != 1 {
		t.Fatalf("expected one-shot hook to fire exactly once, got %q err=%v", string(onceRaw), err)
	}
}

// Proves that client-side Call() and WakeHook delivery ignore unknown additive
// fields from newer daemons (preventing rolling-upgrade silent WakeHook drops)
// while inbound requests remain strictly validated.
func TestCallAndWakeHookForwardCompatAdditiveFields(t *testing.T) {
	homeDir, err := os.MkdirTemp("/tmp", "wh-compat-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(homeDir) })
	if err := os.Chmod(homeDir, 0700); err != nil {
		t.Fatal(err)
	}
	targetDir := filepath.Join(homeDir, "sessions", "target-peer")
	if err := os.MkdirAll(targetDir, 0700); err != nil {
		t.Fatal(err)
	}
	targetSock := filepath.Join(targetDir, "host.sock")
	ln, err := localipc.Listen(targetSock)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = ln.Close() })

	var mu sync.Mutex
	var received []sessionhost.Request
	serverDone := make(chan struct{})
	go func() {
		defer close(serverDone)
		for {
			conn, aerr := ln.AcceptUnix()
			if aerr != nil {
				return
			}
			go func(c *net.UnixConn) {
				defer c.Close()
				var req sessionhost.Request
				if rerr := localipc.Read(bufio.NewReaderSize(c, localipc.MaxFrame), &req); rerr != nil {
					_, _ = c.Write([]byte("{\"code\":\"invalid_frame\"}\n"))
					return
				}
				mu.Lock()
				received = append(received, req)
				mu.Unlock()
				// Return unknown additive fields at top-level Response, State, and WakeHook levels.
				payload := map[string]any{
					"code":                  "ok",
					"future_envelope_field": "v99",
					"state": map[string]any{
						"version":           1,
						"execution":         "target-peer",
						"epoch":             7,
						"fence":             "open",
						"input_state":       "idle",
						"future_state_flag": true,
						"future_metrics":    map[string]any{"queue_depth": 3},
						"wake_hooks": []map[string]any{
							{"id": "wh-1", "future_hook_meta": "ok"},
						},
					},
				}
				raw, _ := json.Marshal(payload)
				_, _ = c.Write(append(raw, '\n'))
			}(conn)
		}
	}()
	t.Cleanup(func() {
		_ = ln.Close()
		<-serverDone
	})

	// 1. Direct Call() decodes Response/State cleanly despite unknown additive fields.
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	stResp, err := sessionhost.Call(ctx, targetSock, sessionhost.Request{Op: "status"})
	if err != nil || stResp.Code != "ok" || stResp.State.Execution != "target-peer" || stResp.State.Epoch != 7 {
		t.Fatalf("Call forward-compat failed: resp=%+v err=%v", stResp, err)
	}

	// 2. Negative control: inbound server STILL rejects unknown fields in Request.
	rawConn, err := net.Dial("unix", targetSock)
	if err != nil {
		t.Fatal(err)
	}
	_, _ = rawConn.Write([]byte("{\"op\":\"status\",\"unknown_req_field\":true}\n"))
	var rejResp sessionhost.Response
	if rerr := localipc.ReadCompat(bufio.NewReaderSize(rawConn, localipc.MaxFrame), &rejResp); rerr != nil || rejResp.Code != "invalid_frame" {
		_ = rawConn.Close()
		t.Fatalf("expected strict inbound request rejection invalid_frame, got resp=%+v err=%v", rejResp, rerr)
	}
	_ = rawConn.Close()

	// 3. FireWakeHooks delivers status + enqueue to target_execution returning additive fields.
	cfg, _ := setup(t, fixtureadapters.JSON{}, false)
	cfg.StateDir = filepath.Join(homeDir, "sessions", "source-sess")
	if err := os.MkdirAll(cfg.StateDir, 0700); err != nil {
		t.Fatal(err)
	}
	h := openHost(t, cfg)
	if _, err := h.AddWakeHook(sessionhost.WakeHook{
		ID:              "sup-forward-compat",
		Events:          []string{sessionhost.WakeEventQuiescent},
		TargetExecution: "target-peer",
	}); err != nil {
		t.Fatalf("AddWakeHook: %v", err)
	}
	if fired := h.FireWakeHooks(ctx, sessionhost.WakeEventQuiescent, "compat-trig-1", "all clear"); fired != 1 {
		t.Fatalf("expected 1 fired hook, got %d", fired)
	}
	mu.Lock()
	var enqReq *sessionhost.Request
	for i := range received {
		if received[i].Op == "enqueue" {
			r := received[i]
			enqReq = &r
		}
	}
	mu.Unlock()
	if enqReq == nil || enqReq.Execution != "target-peer" || enqReq.Epoch != 7 || !strings.Contains(enqReq.Notice.Prompt, "all clear") {
		t.Fatalf("expected enqueue delivery to target-peer epoch 7, got %+v", enqReq)
	}
	for _, wh := range h.ListWakeHooks() {
		if wh.ID == "sup-forward-compat" && wh.LastDeliveryError != "" {
			t.Fatalf("expected empty LastDeliveryError after successful delivery, got %q", wh.LastDeliveryError)
		}
	}
}

// Proves that failing WakeHook target_execution deliveries (unreachable socket
// or non-ok enqueue response) are logged to diagnostics and recorded on
// WakeHook.LastDeliveryError instead of being silently dropped, and clear once
// delivery recovers.
func TestWakeHookDeliveryFailureLoggedAndRecorded(t *testing.T) {
	homeDir, err := os.MkdirTemp("/tmp", "wh-err-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(homeDir) })
	if err := os.Chmod(homeDir, 0700); err != nil {
		t.Fatal(err)
	}

	// Mock peer that returns status=ok, and switches enqueue code from access_locked -> ok.
	peerDir := filepath.Join(homeDir, "sessions", "locked-peer")
	if err := os.MkdirAll(peerDir, 0700); err != nil {
		t.Fatal(err)
	}
	peerSock := filepath.Join(peerDir, "host.sock")
	ln, err := localipc.Listen(peerSock)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = ln.Close() })

	var modeMu sync.Mutex
	enqCode := "access_locked"
	serverDone := make(chan struct{})
	go func() {
		defer close(serverDone)
		for {
			conn, aerr := ln.AcceptUnix()
			if aerr != nil {
				return
			}
			go func(c *net.UnixConn) {
				defer c.Close()
				var req sessionhost.Request
				if rerr := localipc.Read(bufio.NewReaderSize(c, localipc.MaxFrame), &req); rerr != nil {
					return
				}
				code := "ok"
				if req.Op == "enqueue" {
					modeMu.Lock()
					code = enqCode
					modeMu.Unlock()
				}
				_ = localipc.Write(c, sessionhost.Response{
					Code: code,
					State: sessionhost.State{
						Version:    1,
						Execution:  "locked-peer",
						Epoch:      3,
						Fence:      "open",
						InputState: sessionhost.InputIdle,
					},
				})
			}(conn)
		}
	}()
	t.Cleanup(func() {
		_ = ln.Close()
		<-serverDone
	})

	var logBuf syncBuffer
	restoreLog := sessionhost.SetWakeHookLogOutput(&logBuf)
	t.Cleanup(restoreLog)

	cfg, _ := setup(t, fixtureadapters.JSON{}, false)
	cfg.StateDir = filepath.Join(homeDir, "sessions", "source-err")
	if err := os.MkdirAll(cfg.StateDir, 0700); err != nil {
		t.Fatal(err)
	}
	h := openHost(t, cfg)
	if _, err := h.AddWakeHook(sessionhost.WakeHook{
		ID:              "wh-unreachable",
		Events:          []string{sessionhost.WakeEventQuiescent},
		TargetExecution: "missing-peer",
	}); err != nil {
		t.Fatal(err)
	}
	if _, err := h.AddWakeHook(sessionhost.WakeHook{
		ID:              "wh-locked",
		Events:          []string{sessionhost.WakeEventQuiescent},
		TargetExecution: "locked-peer",
	}); err != nil {
		t.Fatal(err)
	}

	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	if fired := h.FireWakeHooks(ctx, sessionhost.WakeEventQuiescent, "err-trig-1", "check failure"); fired != 2 {
		t.Fatalf("expected 2 fired hooks, got %d", fired)
	}

	hookErrs := make(map[string]string)
	for _, wh := range h.ListWakeHooks() {
		hookErrs[wh.ID] = wh.LastDeliveryError
	}
	if !strings.Contains(hookErrs["wh-unreachable"], "target_execution=missing-peer") || !strings.Contains(hookErrs["wh-unreachable"], "status_error=host_unavailable") {
		t.Fatalf("expected status_error=host_unavailable recorded on wh-unreachable, got %q", hookErrs["wh-unreachable"])
	}
	if !strings.Contains(hookErrs["wh-locked"], "target_execution=locked-peer") || !strings.Contains(hookErrs["wh-locked"], "enqueue_code=access_locked") {
		t.Fatalf("expected enqueue_code=access_locked recorded on wh-locked, got %q", hookErrs["wh-locked"])
	}
	logs := logBuf.String()
	for _, want := range []string{
		"hook=wh-unreachable",
		"status_error=host_unavailable",
		"hook=wh-locked",
		"enqueue_code=access_locked",
	} {
		if !strings.Contains(logs, want) {
			t.Fatalf("expected wakehook log output to contain %q, got:\n%s", want, logs)
		}
	}

	// Once locked-peer recovers (enqueue returns ok), LastDeliveryError MUST clear cleanly.
	modeMu.Lock()
	enqCode = "ok"
	modeMu.Unlock()
	if fired := h.FireWakeHooks(ctx, sessionhost.WakeEventQuiescent, "err-trig-2", "recovered"); fired != 2 {
		t.Fatalf("expected 2 fired hooks on retry, got %d", fired)
	}
	for _, wh := range h.ListWakeHooks() {
		if wh.ID == "wh-locked" && wh.LastDeliveryError != "" {
			t.Fatalf("expected LastDeliveryError cleared after recovery, got %q", wh.LastDeliveryError)
		}
	}
}

func TestWakeHookTransientHostUnavailableRecoversWithBackoff(t *testing.T) {
	restoreRetry := sessionhost.SetWakeHookRetryBackoff([]time.Duration{
		25 * time.Millisecond,
		50 * time.Millisecond,
		100 * time.Millisecond,
		150 * time.Millisecond,
	})
	t.Cleanup(restoreRetry)

	var logBuf syncBuffer
	restoreLog := sessionhost.SetWakeHookLogOutput(&logBuf)
	t.Cleanup(restoreLog)

	homeDir, err := os.MkdirTemp("/tmp", "wh-retry-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(homeDir) })
	if err := os.Chmod(homeDir, 0700); err != nil {
		t.Fatal(err)
	}

	peerDir := filepath.Join(homeDir, "sessions", "late-peer")
	if err := os.MkdirAll(peerDir, 0700); err != nil {
		t.Fatal(err)
	}
	peerSock := filepath.Join(peerDir, "host.sock")

	// Start with a stale socket file (connection refused) to simulate post-reboot race.
	staleLn, err := localipc.Listen(peerSock)
	if err != nil {
		t.Fatal(err)
	}
	staleLn.SetUnlinkOnClose(false)
	_ = staleLn.Close()

	cfg, _ := setup(t, fixtureadapters.JSON{}, false)
	cfg.StateDir = filepath.Join(homeDir, "sessions", "source-retry")
	if err := os.MkdirAll(cfg.StateDir, 0700); err != nil {
		t.Fatal(err)
	}
	h := openHost(t, cfg)
	if _, err := h.AddWakeHook(sessionhost.WakeHook{
		ID:              "wh-reboot-recovery",
		Events:          []string{sessionhost.WakeEventQuiescent},
		TargetExecution: "late-peer",
	}); err != nil {
		t.Fatal(err)
	}

	var mu sync.Mutex
	var received []sessionhost.Notice
	serverStarted := make(chan struct{})
	serverDone := make(chan struct{})
	var liveLn *net.UnixListener
	go func() {
		time.Sleep(60 * time.Millisecond)
		_ = os.Remove(peerSock)
		ln, lerr := localipc.Listen(peerSock)
		if lerr != nil {
			close(serverStarted)
			close(serverDone)
			return
		}
		mu.Lock()
		liveLn = ln
		mu.Unlock()
		close(serverStarted)
		defer close(serverDone)
		for {
			conn, aerr := ln.AcceptUnix()
			if aerr != nil {
				return
			}
			go func(c *net.UnixConn) {
				defer c.Close()
				var req sessionhost.Request
				if rerr := localipc.Read(bufio.NewReaderSize(c, localipc.MaxFrame), &req); rerr != nil {
					return
				}
				if req.Op == "enqueue" {
					mu.Lock()
					received = append(received, req.Notice)
					mu.Unlock()
				}
				_ = localipc.Write(c, sessionhost.Response{
					Code: "ok",
					State: sessionhost.State{
						Version:    1,
						Execution:  "late-peer",
						Epoch:      7,
						Fence:      "open",
						InputState: sessionhost.InputIdle,
					},
				})
			}(conn)
		}
	}()
	t.Cleanup(func() {
		<-serverStarted
		mu.Lock()
		if liveLn != nil {
			_ = liveLn.Close()
		}
		mu.Unlock()
		<-serverDone
	})

	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
	defer cancel()
	if fired := h.FireWakeHooks(ctx, sessionhost.WakeEventQuiescent, "reboot-trig-1", "post-reboot ready"); fired != 1 {
		t.Fatalf("expected 1 fired hook, got %d", fired)
	}

	mu.Lock()
	gotCount := len(received)
	mu.Unlock()
	if gotCount != 1 {
		t.Fatalf("expected 1 enqueued notice after transient recovery, got %d (log=%s)", gotCount, logBuf.String())
	}
	for _, wh := range h.ListWakeHooks() {
		if wh.ID == "wh-reboot-recovery" && wh.LastDeliveryError != "" {
			t.Fatalf("expected empty LastDeliveryError after retry recovery, got %q", wh.LastDeliveryError)
		}
	}
	if !strings.Contains(logBuf.String(), "wakehook delivery recovered:") {
		t.Fatalf("expected recovery log line, got:\n%s", logBuf.String())
	}
}

func TestWakeHookNonTransientDoesNotRetry(t *testing.T) {
	restoreRetry := sessionhost.SetWakeHookRetryBackoff([]time.Duration{
		500 * time.Millisecond,
		500 * time.Millisecond,
	})
	t.Cleanup(restoreRetry)

	homeDir, err := os.MkdirTemp("/tmp", "wh-nontrans-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(homeDir) })
	_ = os.Chmod(homeDir, 0700)

	peerDir := filepath.Join(homeDir, "sessions", "locked-only")
	if err := os.MkdirAll(peerDir, 0700); err != nil {
		t.Fatal(err)
	}
	ln, err := localipc.Listen(filepath.Join(peerDir, "host.sock"))
	if err != nil {
		t.Fatal(err)
	}
	var mu sync.Mutex
	enqueueCalls := 0
	done := make(chan struct{})
	go func() {
		defer close(done)
		for {
			conn, aerr := ln.AcceptUnix()
			if aerr != nil {
				return
			}
			go func(c *net.UnixConn) {
				defer c.Close()
				var req sessionhost.Request
				if localipc.Read(bufio.NewReaderSize(c, localipc.MaxFrame), &req) != nil {
					return
				}
				code := "ok"
				if req.Op == "enqueue" {
					mu.Lock()
					enqueueCalls++
					mu.Unlock()
					code = "access_locked"
				}
				_ = localipc.Write(c, sessionhost.Response{
					Code: code,
					State: sessionhost.State{Version: 1, Execution: "locked-only", Epoch: 1, Fence: "open", InputState: sessionhost.InputIdle},
				})
			}(conn)
		}
	}()
	t.Cleanup(func() { _ = ln.Close(); <-done })

	cfg, _ := setup(t, fixtureadapters.JSON{}, false)
	cfg.StateDir = filepath.Join(homeDir, "sessions", "source-nt")
	_ = os.MkdirAll(cfg.StateDir, 0700)
	h := openHost(t, cfg)
	_, _ = h.AddWakeHook(sessionhost.WakeHook{
		ID:              "wh-no-retry",
		Events:          []string{sessionhost.WakeEventQuiescent},
		TargetExecution: "locked-only",
	})

	start := time.Now()
	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
	defer cancel()
	h.FireWakeHooks(ctx, sessionhost.WakeEventQuiescent, "nt-1", "locked")
	elapsed := time.Since(start)
	mu.Lock()
	calls := enqueueCalls
	mu.Unlock()
	if calls != 1 {
		t.Fatalf("expected non-transient access_locked to make exactly 1 enqueue attempt, got %d", calls)
	}
	if elapsed > 400*time.Millisecond {
		t.Fatalf("non-transient failure unexpectedly waited %v", elapsed)
	}
}

func TestWakeHookRetryAbortsImmediatelyOnShutdown(t *testing.T) {
	restoreRetry := sessionhost.SetWakeHookRetryBackoff([]time.Duration{
		5 * time.Second,
		5 * time.Second,
		5 * time.Second,
	})
	t.Cleanup(restoreRetry)

	homeDir, err := os.MkdirTemp("/tmp", "wh-shutdown-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(homeDir) })
	_ = os.Chmod(homeDir, 0700)

	cfg, _ := setup(t, fixtureadapters.JSON{}, false)
	cfg.StateDir = filepath.Join(homeDir, "sessions", "source-shutdown")
	_ = os.MkdirAll(cfg.StateDir, 0700)
	h := openHost(t, cfg)
	_, _ = h.AddWakeHook(sessionhost.WakeHook{
		ID:              "wh-shutdown",
		Events:          []string{sessionhost.WakeEventQuiescent},
		TargetExecution: "never-arrives",
	})

	ctx, cancel := context.WithCancel(context.Background())
	go func() {
		time.Sleep(40 * time.Millisecond)
		cancel()
	}()
	start := time.Now()
	h.FireWakeHooks(ctx, sessionhost.WakeEventQuiescent, "shut-1", "shutting down")
	elapsed := time.Since(start)
	if elapsed > 500*time.Millisecond {
		t.Fatalf("FireWakeHooks blocked shutdown for %v (want <500ms)", elapsed)
	}
}

func TestDefaultAutoSupervisorHookExcludesQuiescentWhileExplicitWorks(t *testing.T) {
	cfg, _ := setup(t, fixtureadapters.JSON{}, false)
	h := openHost(t, cfg)
	ctx := context.Background()

	// 1. Default standing repeatable auto_supervisor_hook MUST NOT include quiescent.
	autoHook, created := h.EnsureAutoSupervisorHook("cto-sup")
	if !created || autoHook.Once {
		t.Fatalf("expected created repeatable auto supervisor hook, got created=%v hook=%+v", created, autoHook)
	}
	wantEvents := []string{
		sessionhost.WakeEventInterventionNeeded,
		sessionhost.WakeEventGoalStalled,
		sessionhost.WakeEventGoalCompleted,
	}
	if len(autoHook.Events) != len(wantEvents) {
		t.Fatalf("autoHook.Events = %v, want %v", autoHook.Events, wantEvents)
	}
	for i, ev := range wantEvents {
		if autoHook.Events[i] != ev {
			t.Fatalf("autoHook.Events[%d] = %q, want %q (all=%v)", i, autoHook.Events[i], ev, autoHook.Events)
		}
	}

	// Replace target with local marker command using exact DefaultSupervisorWakeEvents()
	// so we can assert firing behavior directly without needing a peer socket.
	standingLog := filepath.Join(t.TempDir(), "standing.log")
	if _, err := h.AddWakeHook(sessionhost.WakeHook{
		ID:      "standing-sup",
		Events:  sessionhost.DefaultSupervisorWakeEvents(),
		Command: "printf '%s\n' \"$HALIGWARD_WAKE_EVENT\" >> " + standingLog,
		Once:    false,
	}); err != nil {
		t.Fatalf("AddWakeHook standing: %v", err)
	}

	// Register an explicit one-shot --once --on quiescent watch AND an explicit repeatable --on quiescent hook.
	onceLog := filepath.Join(t.TempDir(), "once-q.log")
	if _, err := h.AddWakeHook(sessionhost.WakeHook{
		ID:      "once-quiescent",
		Events:  []string{sessionhost.WakeEventQuiescent},
		Command: "printf '%s\n' \"$HALIGWARD_WAKE_EVENT\" >> " + onceLog,
		Once:    true,
	}); err != nil {
		t.Fatalf("AddWakeHook once-quiescent: %v", err)
	}
	repLog := filepath.Join(t.TempDir(), "rep-q.log")
	if _, err := h.AddWakeHook(sessionhost.WakeHook{
		ID:      "rep-quiescent",
		Events:  []string{sessionhost.WakeEventQuiescent},
		Command: "printf '%s\n' \"$HALIGWARD_WAKE_EVENT\" >> " + repLog,
		Once:    false,
	}); err != nil {
		t.Fatalf("AddWakeHook rep-quiescent: %v", err)
	}

	// Firing quiescent twice MUST NOT wake standing-sup, MUST wake once-quiescent once (and remove it),
	// and MUST wake explicit rep-quiescent twice.
	h.FireWakeHooks(ctx, sessionhost.WakeEventQuiescent, "q-1", "routine reminder idle")
	h.FireWakeHooks(ctx, sessionhost.WakeEventQuiescent, "q-2", "second routine reminder idle")

	if _, err := os.Stat(standingLog); !os.IsNotExist(err) {
		raw, _ := os.ReadFile(standingLog)
		t.Fatalf("standing default hook must NOT fire on quiescent, got log=%q", string(raw))
	}
	if raw, err := os.ReadFile(onceLog); err != nil || strings.Count(string(raw), "quiescent\n") != 1 {
		t.Fatalf("explicit --once --on quiescent expected 1 firing, got %q err=%v", string(raw), err)
	}
	if raw, err := os.ReadFile(repLog); err != nil || strings.Count(string(raw), "quiescent\n") != 2 {
		t.Fatalf("explicit repeatable --on quiescent expected 2 firings, got %q err=%v", string(raw), err)
	}
	for _, wh := range h.ListWakeHooks() {
		if wh.ID == "once-quiescent" {
			t.Fatalf("one-shot quiescent hook should have been removed after firing")
		}
	}

	// Standing default hook MUST still fire on intervention_needed, goal_stalled, and goal_completed.
	h.FireWakeHooks(ctx, sessionhost.WakeEventInterventionNeeded, "int-1", "needs help")
	h.FireWakeHooks(ctx, sessionhost.WakeEventGoalStalled, "stall-1", "stalled")
	h.FireWakeHooks(ctx, sessionhost.WakeEventGoalCompleted, "done-1", "completed")
	rawStanding, err := os.ReadFile(standingLog)
	if err != nil {
		t.Fatalf("reading standingLog: %v", err)
	}
	wantStanding := "intervention_needed\ngoal_stalled\ngoal_completed\n"
	if string(rawStanding) != wantStanding {
		t.Fatalf("standing hook log = %q, want %q", string(rawStanding), wantStanding)
	}
}

func TestGroupScopedSocketACLAndWakeHookTargetSocket(t *testing.T) {
	runRoot, err := os.MkdirTemp("/tmp", "sh-xuid-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(runRoot) })
	myGIDStr := strconv.Itoa(os.Getgid())

	// 1. Coordinator listening on an opt-in 0770/0660 group-scoped socket.
	coordDir := filepath.Join(runRoot, "coord")
	if _, err := localipc.EnsureGroupSocketDir(coordDir, myGIDStr); err != nil {
		t.Fatalf("EnsureGroupSocketDir coord: %v", err)
	}
	coordSock := filepath.Join(coordDir, "host.sock")
	coordLn, coordACL, err := localipc.ListenWithOptions(coordSock, localipc.ListenOptions{
		SocketGroup: myGIDStr,
		SocketMode:  0o660,
	})
	if err != nil {
		t.Fatalf("ListenWithOptions coord: %v", err)
	}
	coordCfg, _ := setup(t, fixtureadapters.JSON{}, false)
	coordCfg.Mode = sessionhost.ModeInteractive
	coordCfg.InteractiveBackend = sessionhost.BackendNative
	coordHost := openHost(t, coordCfg)
	srvCtx, srvCancel := context.WithCancel(context.Background())
	srvDone := make(chan error, 1)
	go func() {
		srvDone <- sessionhost.ServeListenerWithACL(srvCtx, coordLn, coordHost, 5*time.Second, coordACL)
	}()
	t.Cleanup(func() {
		srvCancel()
		_ = coordLn.Close()
		<-srvDone
	})

	// 2. Verify Call + DialAttachUnix work cleanly over the 0660 group socket.
	callCtx, callCancel := context.WithTimeout(context.Background(), 2*time.Second)
	stResp, err := sessionhost.Call(callCtx, coordSock, sessionhost.Request{Op: "status"})
	callCancel()
	if err != nil || stResp.Code != "ok" || stResp.State.Execution != coordCfg.Execution {
		t.Fatalf("Call over 0660 socket failed: err=%v resp=%+v", err, stResp)
	}
	attachConn, err := sessionhost.DialAttachUnix(context.Background(), coordSock)
	if err != nil {
		t.Fatalf("DialAttachUnix over 0660 socket failed: %v", err)
	}
	_ = attachConn.Close()

	// 3. Worker seat delivers a WakeHook directly to coordSock via TargetSocket!
	workerCfg, _ := setup(t, fixtureadapters.JSON{}, false)
	workerHost := openHost(t, workerCfg)
	wh, created := workerHost.EnsureAutoSupervisorHookWithSocket("coord-seat", coordSock)
	if !created || wh.TargetSocket != coordSock {
		t.Fatalf("EnsureAutoSupervisorHookWithSocket created=%v wh=%+v", created, wh)
	}
	fired := workerHost.FireWakeHooks(context.Background(), sessionhost.WakeEventGoalCompleted, "gate3-1", "gate 3 complete")
	if fired != 1 {
		t.Fatalf("expected 1 WakeHook firing, got %d", fired)
	}
	coordSnap := coordHost.Snapshot()
	if len(coordSnap.PendingInteractive) != 1 || !strings.Contains(coordSnap.PendingInteractive[0].Prompt, "gate 3 complete") {
		t.Fatalf("expected WakeHook delivered over TargetSocket into coord PendingInteractive, got %+v", coordSnap.PendingInteractive)
	}
}
