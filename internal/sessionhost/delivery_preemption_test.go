package sessionhost_test

import (
	"bufio"
	"bytes"
	"context"
	"errors"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/relux-works/haligward-sanctuary/internal/sessiondriver/fixtureadapters"
	"github.com/relux-works/haligward-sanctuary/internal/goal"
	"github.com/relux-works/haligward-sanctuary/internal/localipc"
	"github.com/relux-works/haligward-sanctuary/internal/runner"
	"github.com/relux-works/haligward-sanctuary/internal/sessionhost"
)

func TestLargeFixtureProcess(t *testing.T) {
	if os.Getenv("SESSION_HOST_LARGE_FIXTURE") != "1" {
		return
	}
	_, _ = os.Stdout.WriteString("{\"kind\":\"ready\"}\n")
	reader := bufio.NewReaderSize(os.Stdin, localipc.MaxFrame)
	for {
		line, err := reader.ReadSlice('\n')
		if errors.Is(err, io.EOF) && len(line) == 0 {
			os.Exit(0)
		}
		if err != nil && !errors.Is(err, io.EOF) {
			os.Exit(2)
		}
		line = bytes.TrimSuffix(bytes.TrimSuffix(line, []byte{'\n'}), []byte{'\r'})
		if len(line) == 0 {
			continue
		}
		var env fixtureadapters.Envelope
		if derr := fixtureadapters.DecodeLine(bytes.NewReader(line), &env); derr != nil || env.Kind != "notice" {
			os.Exit(3)
		}
		env.Kind = "applied"
		if werr := fixtureadapters.WriteLine(os.Stdout, env); werr != nil {
			os.Exit(4)
		}
		if errors.Is(err, io.EOF) {
			os.Exit(0)
		}
	}
}

func TestSpec005_V6_InterruptPreemptsRunawayHeadlessTurnAndRespectsGuards(t *testing.T) {
	// 1. Real headless runner running a shell loop that spawns a runaway `sleep 30` child per notice
	dir, err := os.MkdirTemp("/tmp", "sanctuary-preempt-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(dir) })

	script := filepath.Join(dir, "loop.sh")
	scriptBody := `#!/bin/sh
echo '{"kind":"ready"}'
while IFS= read -r line; do
  if [ -n "$line" ]; then
    echo "$line" | sed 's/"kind":"notice"/"kind":"applied"/'
    case "$line" in
      *RUNAWAY*)
        sleep 30 &
        wait $!
        ;;
    esac
  fi
done
`
	if err := os.WriteFile(script, []byte(scriptBody), 0700); err != nil {
		t.Fatal(err)
	}

	rSock := filepath.Join(dir, "r.sock")
	srv, err := runner.Start(runner.Config{
		Socket:    rSock,
		Execution: "preempt-exec",
		IOTimeout: 2 * time.Second,
		Plan:      runner.Plan{Binary: "/bin/sh", Args: []string{script}, Cwd: dir, Env: os.Environ()},
	})
	if err != nil {
		t.Fatalf("runner.Start: %v", err)
	}
	t.Cleanup(func() { _ = srv.Close() })

	cfg := sessionhost.Config{
		StateDir:  filepath.Join(dir, "state"),
		Socket:    rSock,
		Execution: "preempt-exec",
		Adapter:   fixtureadapters.JSON{},
		IOTimeout: 2 * time.Second,
		Selection: sessionhost.Selection{Vendor: "google", Model: "neon", Reasoning: "xhigh"},
	}
	h := openHost(t, cfg)
	// Attach an active GoalChain so deliverNext gates on descendant processes (simulating real worker)
	if _, err := h.SetGoal(goal.Spec{Objective: "Runaway test", GraceMs: 60000}); err != nil {
		t.Fatal(err)
	}
	sock, _ := startTestHostServer(t, h)

	if _, err := h.Enqueue(sessionhost.Notice{ID: "runaway-1", Prompt: "RUNAWAY task"}); err != nil {
		t.Fatal(err)
	}
	await(t, h, "runaway-1", "applied")

	// Wait until the runaway `sleep 30` child appears under runnerPID
	deadline := time.Now().Add(3 * time.Second)
	for goal.CountDescendantProcesses(h.RunnerPID()) == 0 && time.Now().Before(deadline) {
		time.Sleep(20 * time.Millisecond)
	}
	if goal.CountDescendantProcesses(h.RunnerPID()) == 0 {
		t.Fatalf("expected runaway sleep descendant process under runnerPID %d", h.RunnerPID())
	}

	// Enqueue URGENT STOP with --interrupt -> MUST kill sleep 30 fast WITHOUT killing runner loop!
	start := time.Now()
	cctx, ccancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer ccancel()
	st := h.Snapshot()
	resp, err := sessionhost.Call(cctx, sock, sessionhost.Request{
		Op:        "enqueue",
		Execution: st.Execution,
		Epoch:     st.Epoch,
		Notice:    sessionhost.Notice{ID: "urg-stop", Prompt: "URGENT STOP: abort runaway", Urgent: true, Interrupt: true},
	})
	if err != nil || resp.Code != "ok" || len(resp.InterruptedPIDs) == 0 {
		t.Fatalf("expected --interrupt to preempt runaway descendant: resp=%+v err=%v", resp, err)
	}
	await(t, h, "urg-stop", "applied")
	if elapsed := time.Since(start); elapsed > 5*time.Second {
		t.Fatalf("preemption took too long (%v); runaway turn was not interrupted", elapsed)
	}
	if rstat := inspectRunner(t, cfg); rstat.Exited {
		t.Fatalf("runner loop process was killed by --interrupt; expected loop to stay alive")
	}

	// 2. Negative guard: AccessLocked MUST refuse external --urgent/--interrupt with access_locked
	lCfg, _ := setup(t, fixtureadapters.JSON{}, false)
	lCfg.AccessMode = sessionhost.AccessLocked
	lh := openHost(t, lCfg)
	lSock, _ := startTestHostServer(t, lh)
	lst := lh.Snapshot()
	lResp, err := sessionhost.Call(cctx, lSock, sessionhost.Request{
		Op:        "enqueue",
		Execution: lst.Execution,
		Epoch:     lst.Epoch,
		Notice:    sessionhost.Notice{ID: "blocked", Prompt: "URGENT", Urgent: true, Interrupt: true},
	})
	if err != nil || lResp.Code != sessionhost.ErrAccessLocked.Error() {
		t.Fatalf("expected access_locked for --interrupt in locked mode, got resp=%+v err=%v", lResp, err)
	}
}

func TestSpec005_V7_LargeNotice16KBPlusAppliesWithOpenFence(t *testing.T) {
	dir, err := os.MkdirTemp("/tmp", "sanctuary-large-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(dir) })
	binary, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	rSock := filepath.Join(dir, "r.sock")
	srv, err := runner.Start(runner.Config{
		Socket:    rSock,
		Execution: "large-exec",
		IOTimeout: 3 * time.Second,
		Plan: runner.Plan{
			Binary: binary,
			Args:   []string{"-test.run=^TestLargeFixtureProcess$"},
			Cwd:    dir,
			Env:    []string{"SESSION_HOST_LARGE_FIXTURE=1", "GORACE=atexit_sleep_ms=0"},
		},
	})
	if err != nil {
		t.Fatalf("runner.Start: %v", err)
	}
	t.Cleanup(func() { _ = srv.Close() })

	cfg := sessionhost.Config{
		StateDir:  filepath.Join(dir, "state"),
		Socket:    rSock,
		Execution: "large-exec",
		Adapter:   fixtureadapters.JSON{},
		IOTimeout: 3 * time.Second,
		Selection: sessionhost.Selection{Vendor: "google", Model: "neon", Reasoning: "xhigh"},
	}
	h := openHost(t, cfg)

	// Enqueue two 18 KiB notices (well over the 4096-byte legacy cap and exercising chunked reads + consume!)
	large1 := "BIG-1:" + strings.Repeat("0123456789abcdef", 1152) // ~18.4 KiB
	large2 := "BIG-2:" + strings.Repeat("fedcba9876543210", 1152) // ~18.4 KiB
	if _, err := h.Enqueue(sessionhost.Notice{ID: "big-1", Prompt: large1}); err != nil {
		t.Fatalf("enqueue 18KB notice 1: %v", err)
	}
	st1 := await(t, h, "big-1", "applied")
	if st1.Fence != "open" {
		t.Fatalf("expected fence=open after 18KB notice 1, got %q", st1.Fence)
	}
	if _, err := h.Enqueue(sessionhost.Notice{ID: "big-2", Prompt: large2}); err != nil {
		t.Fatalf("enqueue 18KB notice 2: %v", err)
	}
	st2 := await(t, h, "big-2", "applied")
	if st2.Fence != "open" {
		t.Fatalf("expected fence=open after 18KB notice 2, got %q", st2.Fence)
	}
}

func TestSpec005_V8_QuiescenceGraceSuppression(t *testing.T) {
	cfg, _ := setup(t, fixtureadapters.JSON{}, false)
	h := openHost(t, cfg)
	marker := filepath.Join(t.TempDir(), "grace.txt")
	if _, err := h.AddWakeHook(sessionhost.WakeHook{
		ID:      "grace-check",
		Events:  []string{sessionhost.WakeEventQuiescent},
		Command: "printf 'fired' > " + marker,
	}); err != nil {
		t.Fatal(err)
	}
	if _, err := h.SetGoal(goal.Spec{Objective: "Grace test", GraceMs: 120}); err != nil {
		t.Fatal(err)
	}
	// Immediate StepGoal during waiting_grace_period MUST NOT fire WakeEventQuiescent!
	if _, st, err := h.StepGoal(context.Background()); err != nil || st.LastReason != "waiting_grace_period" {
		t.Fatalf("expected waiting_grace_period on immediate tick, got st=%+v err=%v", st, err)
	}
	if _, err := os.Stat(marker); err == nil {
		t.Fatalf("WakeEventQuiescent fired prematurely during waiting_grace_period")
	}
	// After GraceMs elapses, StepGoal MUST fire WakeEventQuiescent once
	time.Sleep(150 * time.Millisecond)
	if _, _, err := h.StepGoal(context.Background()); err != nil {
		t.Fatal(err)
	}
	if raw, err := os.ReadFile(marker); err != nil || string(raw) != "fired" {
		t.Fatalf("expected WakeEventQuiescent after grace elapsed, got %q err=%v", string(raw), err)
	}
}

func TestSpec005_V9_HeadlessLogWatermarkPreventsStaleRefire(t *testing.T) {
	cfg, _ := setup(t, fixtureadapters.JSON{}, false)
	h := openHost(t, cfg)
	ctx := context.Background()

	logPath := filepath.Join(cfg.StateDir, "agy-exec.log")
	appendLog := func(s string) {
		f, err := os.OpenFile(logPath, os.O_CREATE|os.O_WRONLY|os.O_APPEND, 0600)
		if err != nil {
			t.Fatalf("open exec log: %v", err)
		}
		if _, err := f.WriteString(s); err != nil {
			_ = f.Close()
			t.Fatalf("write exec log: %v", err)
		}
		_ = f.Close()
	}

	// 1. Real transient network error in agy-exec.log triggers transient-stream-drop-retry once
	appendLog("✕ There was a network issue connecting to the server. Please check your connection.\n")
	win1 := h.ReadHeadlessOutputWindow(ctx)
	res1, ok1 := h.EvaluateUnstuck(win1)
	if !ok1 || res1.RuleID != "transient-stream-drop-retry" {
		t.Fatalf("expected transient-stream-drop-retry on initial error, got ok=%v res=%+v win=%q", ok1, res1, win1)
	}

	// 2. Subsequent poll with NO new bytes returns empty (watermark already at EOF)
	if winEmpty := h.ReadHeadlessOutputWindow(ctx); winEmpty != "" {
		t.Fatalf("expected empty delta when no new bytes written, got %q", winEmpty)
	}

	// 3. Appending healthy agent output MUST return ONLY the new delta and NOT re-scan the old error!
	appendLog("Healthy progress: finished step 2 and verified tests.\n")
	win2 := h.ReadHeadlessOutputWindow(ctx)
	if strings.Contains(win2, "network issue") {
		t.Fatalf("watermark failed: stale handled error reappeared in delta %q", win2)
	}
	if _, ok2 := h.EvaluateUnstuck(win2); ok2 {
		t.Fatalf("expected no unstuck match on healthy appended output %q", win2)
	}

	// 4. Markdown prose quoting an error string in backticks MUST be filtered out
	appendLog("- Fixed stale `tls: bad record MAC` rescan bug in supervision.go\n")
	win3 := h.ReadHeadlessOutputWindow(ctx)
	if strings.Contains(win3, "tls: bad record MAC") {
		t.Fatalf("expected markdown backtick-quoted prose filtered out, got %q", win3)
	}

	// 5. Log truncation/rotation resets watermark and catches a genuinely new error
	if err := os.WriteFile(logPath, []byte("Error: tls: bad record MAC\n"), 0600); err != nil {
		t.Fatal(err)
	}
	win4 := h.ReadHeadlessOutputWindow(ctx)
	if !strings.Contains(win4, "tls: bad record MAC") {
		t.Fatalf("expected rotated log fresh error to be captured, got %q", win4)
	}
}
