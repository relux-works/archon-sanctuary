package sessionhost_test

import (
	"bufio"
	"context"
	"encoding/json"
	"net"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/relux-works/haligward-sanctuary/internal/sessiondriver/fixtureadapters"
	"github.com/relux-works/haligward-sanctuary/internal/localipc"
	"github.com/relux-works/haligward-sanctuary/internal/sessionhost"
)

func startMockDoctorHost(t *testing.T, homeDir, execID string, st sessionhost.State) {
	t.Helper()
	sessDir := filepath.Join(homeDir, "sessions", execID)
	if err := os.MkdirAll(sessDir, 0700); err != nil {
		t.Fatal(err)
	}
	st.Execution = execID
	if st.Version == 0 {
		st.Version = 1
	}
	if st.Fence == "" {
		st.Fence = "open"
	}
	if st.InputState == "" {
		st.InputState = sessionhost.InputIdle
	}
	raw, err := json.Marshal(st)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(sessDir, "state.json"), raw, 0600); err != nil {
		t.Fatal(err)
	}
	ln, err := localipc.Listen(filepath.Join(sessDir, "host.sock"))
	if err != nil {
		t.Fatal(err)
	}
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
				_ = localipc.Write(c, sessionhost.Response{Code: "ok", State: st})
			}(conn)
		}
	}()
	t.Cleanup(func() {
		_ = ln.Close()
		<-done
	})
}

func TestRunDoctorHealthyActiveSessions(t *testing.T) {
	homeDir, err := os.MkdirTemp("/tmp", "doc-ok-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(homeDir) })
	_ = os.Chmod(homeDir, 0700)

	startMockDoctorHost(t, homeDir, "lead-sup", sessionhost.State{})
	startMockDoctorHost(t, homeDir, "worker-a", sessionhost.State{
		WakeHooks: []sessionhost.WakeHook{
			{ID: "sup-lead-worker-a", Events: []string{sessionhost.WakeEventQuiescent}, TargetExecution: "lead-sup"},
		},
	})

	// Add a valid symlink plus a directory symlink pointing back to itself (cycle safety).
	validTarget := filepath.Join(homeDir, "shared-target")
	if err := os.MkdirAll(validTarget, 0700); err != nil {
		t.Fatal(err)
	}
	geminiDir := filepath.Join(homeDir, "sessions", "worker-a", "gemini-dir")
	if err := os.MkdirAll(geminiDir, 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(validTarget, filepath.Join(geminiDir, "antigravity-cli")); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(filepath.Join(homeDir, "sessions", "worker-a"), filepath.Join(geminiDir, "loop-back")); err != nil {
		t.Fatal(err)
	}

	report, err := sessionhost.RunDoctor(context.Background(), sessionhost.DoctorOptions{HomeDir: homeDir})
	if err != nil {
		t.Fatalf("RunDoctor err = %v", err)
	}
	if !report.Healthy || report.ErrorCount != 0 || report.WarnCount != 0 {
		t.Fatalf("expected clean healthy report, got %+v", report)
	}
	if report.SessionsTotal != 2 || report.ActiveSessions != 2 {
		t.Fatalf("sessions=%d active=%d, want 2/2", report.SessionsTotal, report.ActiveSessions)
	}
	rendered := sessionhost.RenderDoctorReport(report)
	if !strings.Contains(rendered, "Sanctuary Doctor: OK") {
		t.Fatalf("unexpected render:\n%s", rendered)
	}
}

func TestRunDoctorDetectsSocketsWakeHooksAndBrokenSymlinks(t *testing.T) {
	homeDir, err := os.MkdirTemp("/tmp", "doc-bad-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(homeDir) })
	_ = os.Chmod(homeDir, 0700)

	// 1. Live supervisor target.
	startMockDoctorHost(t, homeDir, "sup-live", sessionhost.State{})

	// 2. Active session with:
	//    - hook targeting unreachable peer + delivery error (-> error + error)
	//    - hook targeting live peer with historical delivery error (-> warn)
	//    - broken symlink gemini-dir/antigravity-cli (-> error)
	startMockDoctorHost(t, homeDir, "active-lead", sessionhost.State{
		WakeHooks: []sessionhost.WakeHook{
			{
				ID:                "wh-dead-target",
				TargetExecution:   "missing-sup",
				LastDeliveryError: "target_execution=missing-sup status_error=host_unavailable",
			},
			{
				ID:                "wh-recovered-target",
				TargetExecution:   "sup-live",
				LastDeliveryError: "target_execution=sup-live status_error=host_unavailable",
			},
		},
	})
	geminiDir := filepath.Join(homeDir, "sessions", "active-lead", "gemini-dir")
	if err := os.MkdirAll(geminiDir, 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink("/nonexistent/path/agy-app-data", filepath.Join(geminiDir, "antigravity-cli")); err != nil {
		t.Fatal(err)
	}

	// 3. Dead session with stale host.sock on disk (-> warn) and broken symlink (-> warn).
	staleDir := filepath.Join(homeDir, "sessions", "dead-worker")
	if err := os.MkdirAll(staleDir, 0700); err != nil {
		t.Fatal(err)
	}
	_ = os.WriteFile(filepath.Join(staleDir, "state.json"), []byte(`{"version":1,"execution":"dead-worker"}`), 0600)
	staleLn, err := localipc.Listen(filepath.Join(staleDir, "host.sock"))
	if err != nil {
		t.Fatal(err)
	}
	staleLn.SetUnlinkOnClose(false)
	_ = staleLn.Close()
	if err := os.Symlink("/nonexistent/token", filepath.Join(staleDir, "broken-link")); err != nil {
		t.Fatal(err)
	}

	// 4. Dead host with a live runner PID (use current test process PID -> error).
	orphanDir := filepath.Join(homeDir, "sessions", "orphan-runner")
	if err := os.MkdirAll(orphanDir, 0700); err != nil {
		t.Fatal(err)
	}
	orphanState, _ := json.Marshal(sessionhost.State{Version: 1, Execution: "orphan-runner", RunnerPID: os.Getpid()})
	_ = os.WriteFile(filepath.Join(orphanDir, "state.json"), orphanState, 0600)

	// 5. Corrupt state.json (-> error).
	corruptDir := filepath.Join(homeDir, "sessions", "corrupt-sess")
	if err := os.MkdirAll(corruptDir, 0700); err != nil {
		t.Fatal(err)
	}
	_ = os.WriteFile(filepath.Join(corruptDir, "state.json"), []byte("{not-json"), 0600)

	report, err := sessionhost.RunDoctor(context.Background(), sessionhost.DoctorOptions{HomeDir: homeDir})
	if err != nil {
		t.Fatalf("RunDoctor err = %v", err)
	}
	if report.Healthy {
		t.Fatalf("expected unhealthy report, got %+v", report)
	}

	seen := map[string]sessionhost.DoctorSeverity{}
	for _, f := range report.Findings {
		seen[f.Execution+":"+f.Code+":"+f.Subject] = f.Severity
	}
	want := map[string]sessionhost.DoctorSeverity{
		"active-lead:wakehook_target_unreachable:wh-dead-target":   sessionhost.DoctorSeverityError,
		"active-lead:wakehook_delivery_error:wh-dead-target":       sessionhost.DoctorSeverityError,
		"active-lead:wakehook_delivery_error:wh-recovered-target":  sessionhost.DoctorSeverityWarn,
		"active-lead:broken_symlink:gemini-dir/antigravity-cli":    sessionhost.DoctorSeverityError,
		"dead-worker:stale_host_socket:host.sock":                  sessionhost.DoctorSeverityWarn,
		"dead-worker:broken_symlink:broken-link":                   sessionhost.DoctorSeverityWarn,
		"orphan-runner:host_dead_runner_alive:host.sock":           sessionhost.DoctorSeverityError,
		"corrupt-sess:corrupt_state_json:state.json":               sessionhost.DoctorSeverityError,
	}
	for key, wantSev := range want {
		gotSev, ok := seen[key]
		if !ok {
			t.Errorf("missing finding %q in %+v", key, seen)
		} else if gotSev != wantSev {
			t.Errorf("finding %q severity = %q, want %q", key, gotSev, wantSev)
		}
	}

	// ActiveOnly filters out dead-worker and corrupt-sess.
	activeOnly, err := sessionhost.RunDoctor(context.Background(), sessionhost.DoctorOptions{
		HomeDir:    homeDir,
		ActiveOnly: true,
	})
	if err != nil {
		t.Fatalf("RunDoctor(ActiveOnly) err = %v", err)
	}
	for _, s := range activeOnly.Sessions {
		if s.Execution == "dead-worker" || s.Execution == "corrupt-sess" {
			t.Fatalf("ActiveOnly unexpectedly included %s", s.Execution)
		}
	}

	// Single execution filter.
	single, err := sessionhost.RunDoctor(context.Background(), sessionhost.DoctorOptions{
		HomeDir:   homeDir,
		Execution: "active-lead",
	})
	if err != nil {
		t.Fatalf("RunDoctor(Execution) err = %v", err)
	}
	if single.SessionsTotal != 1 || single.Sessions[0].Execution != "active-lead" {
		t.Fatalf("unexpected single report: %+v", single)
	}
}

func TestWakeHookRetryAbortsOnHostClose(t *testing.T) {
	restoreRetry := sessionhost.SetWakeHookRetryBackoff([]time.Duration{
		5 * time.Second,
		5 * time.Second,
	})
	t.Cleanup(restoreRetry)

	homeDir, err := os.MkdirTemp("/tmp", "wh-hostclose-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(homeDir) })
	_ = os.Chmod(homeDir, 0700)

	cfg, _ := setup(t, fixtureadapters.JSON{}, false)
	cfg.StateDir = filepath.Join(homeDir, "sessions", "source-hostclose")
	_ = os.MkdirAll(cfg.StateDir, 0700)
	h := openHost(t, cfg)
	_, _ = h.AddWakeHook(sessionhost.WakeHook{
		ID:              "wh-close",
		Events:          []string{sessionhost.WakeEventQuiescent},
		TargetExecution: "never-arrives",
	})

	go func() {
		time.Sleep(40 * time.Millisecond)
		_ = h.Close()
	}()
	start := time.Now()
	h.FireWakeHooks(context.Background(), sessionhost.WakeEventQuiescent, "close-1", "closing host")
	if elapsed := time.Since(start); elapsed > 500*time.Millisecond {
		t.Fatalf("FireWakeHooks did not abort on h.Close(): took %v", elapsed)
	}
}

func TestRunDoctorCheckCLIsDetectsHealthyAndDrifted(t *testing.T) {
	homeDir, err := os.MkdirTemp("/tmp", "doc-cli-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(homeDir) })
	_ = os.Chmod(homeDir, 0700)

	// 1. Healthy fake agy binary in an isolated PATH.
	healthyBin := filepath.Join(homeDir, "bin-ok")
	if err := os.MkdirAll(healthyBin, 0755); err != nil {
		t.Fatal(err)
	}
	okScript := "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo '1.5.21'; exit 0; fi\n" +
		"echo 'Usage: agy --gemini-dir <dir> --model <m> --effort <e> --dangerously-skip-permissions --continue --resume <id>'\n"
	if err := os.WriteFile(filepath.Join(healthyBin, "agy"), []byte(okScript), 0755); err != nil {
		t.Fatal(err)
	}

	rep, err := sessionhost.RunDoctor(context.Background(), sessionhost.DoctorOptions{
		HomeDir:   homeDir,
		CheckCLIs: true,
		CLIEnv:    []string{"PATH=" + healthyBin + ":/bin:/usr/bin"},
	})
	if err != nil {
		t.Fatalf("RunDoctor healthy CLI err = %v", err)
	}
	if rep.CLIs == nil || !rep.Healthy || rep.ErrorCount != 0 {
		t.Fatalf("expected healthy doctor report with CLIs, got %+v", rep)
	}
	if rendered := sessionhost.RenderDoctorReport(rep); !strings.Contains(rendered, "Pantheon CLI Capability Doctor:") {
		t.Fatalf("expected rendered report to contain Pantheon CLI Capability Doctor section, got:\n%s", rendered)
	}

	// 2. Drifted fake agy binary (major bump 2.0.0 + missing --resume).
	badBin := filepath.Join(homeDir, "bin-bad")
	if err := os.MkdirAll(badBin, 0755); err != nil {
		t.Fatal(err)
	}
	badScript := "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo '2.0.0'; exit 0; fi\n" +
		"echo 'Usage: agy --model <m>'\n"
	if err := os.WriteFile(filepath.Join(badBin, "agy"), []byte(badScript), 0755); err != nil {
		t.Fatal(err)
	}

	badRep, err := sessionhost.RunDoctor(context.Background(), sessionhost.DoctorOptions{
		HomeDir:   homeDir,
		CheckCLIs: true,
		CLIEnv:    []string{"PATH=" + badBin + ":/bin:/usr/bin"},
	})
	if err != nil {
		t.Fatalf("RunDoctor drifted CLI err = %v", err)
	}
	if badRep.Healthy || badRep.ErrorCount == 0 {
		t.Fatalf("expected drifted CLI report to be unhealthy, got %+v", badRep)
	}
	hasMajor := false
	for _, f := range badRep.Findings {
		if f.Code == "cli_major_version_cutover" && f.Subject == "antigravity" {
			hasMajor = true
		}
	}
	if !hasMajor {
		t.Fatalf("expected cli_major_version_cutover finding for antigravity, got %+v", badRep.Findings)
	}
}

func TestDoctorRejectsRecycledPIDAndSetRunnerPIDUpdatesStartedAt(t *testing.T) {
	homeDir := t.TempDir()
	// 1. Recycled PID with mismatched RunnerStartedAt -> healthy (no false orphan).
	recycledDir := filepath.Join(homeDir, "sessions", "recycled")
	if err := os.MkdirAll(recycledDir, 0700); err != nil {
		t.Fatal(err)
	}
	staleStart := time.Now().UTC().Add(-2 * time.Hour).Format(time.RFC3339)
	raw, _ := json.Marshal(sessionhost.State{
		Version:         1,
		Execution:       "recycled",
		RunnerPID:       os.Getpid(),
		RunnerStartedAt: staleStart,
	})
	if err := os.WriteFile(filepath.Join(recycledDir, "state.json"), raw, 0600); err != nil {
		t.Fatal(err)
	}
	rep, err := sessionhost.RunDoctor(context.Background(), sessionhost.DoctorOptions{
		HomeDir:   homeDir,
		Execution: "recycled",
	})
	if err != nil {
		t.Fatalf("RunDoctor recycled err = %v", err)
	}
	if !rep.Healthy || len(rep.Findings) != 0 {
		t.Fatalf("expected recycled PID to be rejected cleanly, got %+v", rep)
	}

	// 2. Legacy state.json whose mtime predates the live process by >2s -> healthy.
	legacyDir := filepath.Join(homeDir, "sessions", "legacy-recycled")
	if err := os.MkdirAll(legacyDir, 0700); err != nil {
		t.Fatal(err)
	}
	legacyPath := filepath.Join(legacyDir, "state.json")
	legacyRaw, _ := json.Marshal(sessionhost.State{
		Version:   1,
		Execution: "legacy-recycled",
		RunnerPID: os.Getpid(),
	})
	if err := os.WriteFile(legacyPath, legacyRaw, 0600); err != nil {
		t.Fatal(err)
	}
	oldTime := time.Now().Add(-2 * time.Hour)
	if err := os.Chtimes(legacyPath, oldTime, oldTime); err != nil {
		t.Fatal(err)
	}
	legacyRep, err := sessionhost.RunDoctor(context.Background(), sessionhost.DoctorOptions{
		HomeDir:   homeDir,
		Execution: "legacy-recycled",
	})
	if err != nil {
		t.Fatalf("RunDoctor legacy-recycled err = %v", err)
	}
	if !legacyRep.Healthy || len(legacyRep.Findings) != 0 {
		t.Fatalf("expected legacy recycled PID to be rejected by mtime, got %+v", legacyRep)
	}

	// 3. Go SetRunnerPID over a Rust-written stale RunnerStartedAt must update RunnerStartedAt.
	cfg, _ := setup(t, fixtureadapters.JSON{}, false)
	cfg.StateDir = filepath.Join(homeDir, "sessions", "cross-lang")
	if err := os.MkdirAll(cfg.StateDir, 0700); err != nil {
		t.Fatal(err)
	}
	h0 := openHost(t, cfg)
	_ = h0.Close()
	stateFile := filepath.Join(cfg.StateDir, "state.json")
	seedRaw, err := os.ReadFile(stateFile)
	if err != nil {
		t.Fatalf("read initial state.json: %v", err)
	}
	var seed sessionhost.State
	if err := json.Unmarshal(seedRaw, &seed); err != nil {
		t.Fatalf("decode initial state.json: %v", err)
	}
	seed.RunnerPID = 999999
	seed.RunnerStartedAt = "2000-01-01T00:00:00Z"
	patched, err := json.Marshal(seed)
	if err != nil {
		t.Fatalf("marshal patched state.json: %v", err)
	}
	if err := os.WriteFile(stateFile, patched, 0600); err != nil {
		t.Fatal(err)
	}
	h := openHost(t, cfg)
	h.SetRunnerPID(os.Getpid())
	_ = h.Close()
	persistedRaw, err := os.ReadFile(stateFile)
	if err != nil {
		t.Fatalf("read persisted state.json: %v", err)
	}
	var st sessionhost.State
	if err := json.Unmarshal(persistedRaw, &st); err != nil {
		t.Fatalf("decode persisted state.json: %v", err)
	}
	if st.RunnerPID != os.Getpid() {
		t.Fatalf("RunnerPID = %d, want %d", st.RunnerPID, os.Getpid())
	}
	if st.RunnerStartedAt == "" || st.RunnerStartedAt == "2000-01-01T00:00:00Z" {
		t.Fatalf("SetRunnerPID left stale/empty RunnerStartedAt=%q attached to new PID", st.RunnerStartedAt)
	}
}
