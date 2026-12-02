package sessionhost_test

import (
	"context"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/relux-works/haligward-sanctuary/internal/launchspec"
	"github.com/relux-works/haligward-sanctuary/internal/sessionhost"
)

func writeTestSeat(t *testing.T, homeDir string, spec launchspec.LaunchSpec, rt *launchspec.RuntimeSnapshot) {
	t.Helper()
	sessDir := filepath.Join(homeDir, "sessions", spec.Seat)
	if err := os.MkdirAll(sessDir, 0700); err != nil {
		t.Fatal(err)
	}
	if err := launchspec.SaveSpec(filepath.Join(sessDir, launchspec.SpecFilename), spec); err != nil {
		t.Fatal(err)
	}
	if rt != nil {
		if err := launchspec.SaveRuntime(filepath.Join(sessDir, launchspec.RuntimeFilename), *rt); err != nil {
			t.Fatal(err)
		}
	}
}

func TestPlanUpDiscoversSeatsDefaultsNativeAndFiltersTags(t *testing.T) {
	homeDir, err := os.MkdirTemp("/tmp", "up-plan-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(homeDir) })
	_ = os.Chmod(homeDir, 0700)

	writeTestSeat(t, homeDir, launchspec.LaunchSpec{
		Version:     launchspec.CurrentVersion,
		Seat:        "lead-a",
		Environment: "tech-lead",
		Harness:     "agy",
		Model:       "gemini-4-neon-xhigh",
		Effort:      "xhigh",
		Permissions: "yolo",
		Resume:      launchspec.ResumeLast,
		Cwd:         "/tmp/work-a",
		Supervisor:  "cto",
		Tags:        []string{"lead", "core"},
	}, &launchspec.RuntimeSnapshot{
		Version:            launchspec.CurrentRuntimeVersion,
		Seat:               "lead-a",
		LastConversationID: "conv-123",
	})

	writeTestSeat(t, homeDir, launchspec.LaunchSpec{
		Version:     launchspec.CurrentVersion,
		Seat:        "worker-b",
		Environment: "worker",
		Harness:     "codex",
		Model:       "gpt-6.2-sol",
		Effort:      "high",
		Permissions: "yolo",
		Backend:     launchspec.BackendTmux,
		Tags:        []string{"worker"},
	}, nil)

	// Mark lead-a as already live via mock host.sock.
	startMockDoctorHost(t, homeDir, "lead-a", sessionhost.State{})

	// 1. --all discovers both seats, skips live lead-a, plans worker-b with explicit tmux.
	rep, err := sessionhost.PlanUp(context.Background(), sessionhost.UpOptions{
		HomeDir:      homeDir,
		All:          true,
		DryRun:       true,
		HaligwardBin: "/usr/local/bin/haligward",
	})
	if err != nil {
		t.Fatalf("PlanUp(--all) err = %v", err)
	}
	if len(rep.Seats) != 2 {
		t.Fatalf("len(Seats) = %d, want 2: %+v", len(rep.Seats), rep.Seats)
	}

	lead := rep.Seats[0]
	if lead.Seat != "lead-a" || lead.Backend != sessionhost.BackendNative || lead.Status != sessionhost.UpStatusAlreadyRunning {
		t.Fatalf("unexpected lead-a plan: %+v", lead)
	}
	if !strings.Contains(lead.Banner, "backend=native") || !strings.Contains(lead.Banner, "seat=lead-a") {
		t.Fatalf("unexpected lead banner: %q", lead.Banner)
	}
	if slices.Contains(lead.SanctuaryArg, "--fresh") {
		t.Fatalf("up must never pass --fresh (would wipe GoalChain/Reminders/WakeHooks): %v", lead.SanctuaryArg)
	}
	if !slices.Contains(lead.SanctuaryArg, "--cmd") || !slices.Contains(lead.SanctuaryArg, "/usr/local/bin/haligward up lead-a --once") {
		t.Fatalf("expected native --cmd invocation, got %v", lead.SanctuaryArg)
	}

	worker := rep.Seats[1]
	if worker.Seat != "worker-b" || worker.Backend != sessionhost.BackendTmux || worker.Status != sessionhost.UpStatusDryRun {
		t.Fatalf("unexpected worker-b plan: %+v", worker)
	}
	if worker.SanctuaryArg[0] != "serve" || !slices.Contains(worker.SanctuaryArg, "--tmux-session") {
		t.Fatalf("expected tmux serve invocation, got %v", worker.SanctuaryArg)
	}
	if len(worker.TmuxCommand) == 0 || worker.TmuxCommand[0] != "tmux" {
		t.Fatalf("expected tmux bootstrap command, got %v", worker.TmuxCommand)
	}

	// 2. --restart forces relaunch of already-running seat.
	restartRep, err := sessionhost.PlanUp(context.Background(), sessionhost.UpOptions{
		HomeDir:      homeDir,
		Seat:         "lead-a",
		Restart:      true,
		DryRun:       true,
		HaligwardBin: "/usr/local/bin/haligward",
	})
	if err != nil {
		t.Fatalf("PlanUp(--restart) err = %v", err)
	}
	if len(restartRep.Seats) != 1 || restartRep.Seats[0].Status != sessionhost.UpStatusDryRun {
		t.Fatalf("expected --restart to plan dry_run launch, got %+v", restartRep.Seats)
	}

	// 3. --tag filter selects only matching seats; --backend overrides launch.json.
	tagRep, err := sessionhost.PlanUp(context.Background(), sessionhost.UpOptions{
		HomeDir:         homeDir,
		Tag:             "worker",
		BackendOverride: sessionhost.BackendNative,
		DryRun:          true,
		HaligwardBin:    "/usr/local/bin/haligward",
	})
	if err != nil {
		t.Fatalf("PlanUp(--tag) err = %v", err)
	}
	if len(tagRep.Seats) != 1 || tagRep.Seats[0].Seat != "worker-b" || tagRep.Seats[0].Backend != sessionhost.BackendNative {
		t.Fatalf("unexpected tag/override report: %+v", tagRep.Seats)
	}

	// 4. Negative checks: missing seat, combining seat + --all, unknown backend, seat/dir mismatch.
	if _, err := sessionhost.PlanUp(context.Background(), sessionhost.UpOptions{HomeDir: homeDir, Seat: "missing-seat"}); err == nil {
		t.Fatalf("expected missing seat error")
	}
	if _, err := sessionhost.PlanUp(context.Background(), sessionhost.UpOptions{HomeDir: homeDir, Seat: "lead-a", All: true}); err == nil {
		t.Fatalf("expected conflict error for seat + --all")
	}
	if _, err := sessionhost.PlanUp(context.Background(), sessionhost.UpOptions{HomeDir: homeDir, All: true, BackendOverride: "screen"}); err == nil {
		t.Fatalf("expected invalid backend error")
	}
	mismatchDir := filepath.Join(homeDir, "sessions", "wrong-dir")
	if err := os.MkdirAll(mismatchDir, 0700); err != nil {
		t.Fatal(err)
	}
	if err := launchspec.SaveSpec(filepath.Join(mismatchDir, launchspec.SpecFilename), launchspec.LaunchSpec{
		Version: launchspec.CurrentVersion,
		Seat:    "other-seat",
		Harness: "codex",
	}); err != nil {
		t.Fatal(err)
	}
	if _, err := sessionhost.PlanUp(context.Background(), sessionhost.UpOptions{HomeDir: homeDir, Seat: "wrong-dir"}); err == nil {
		t.Fatalf("expected mismatched seat directory error")
	}
}
