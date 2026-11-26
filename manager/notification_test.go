package manager_test

import (
	"context"
	"os"
	"path/filepath"
	"testing"
	"time"

	"github.com/relux-works/curator-session-host/manager"
)

func TestPublicManagerRejectsInvalidOptions(t *testing.T) {
	state := filepath.Join(t.TempDir(), "state")
	m, err := manager.Open(context.Background(), manager.Options{StateDir: state})
	if m != nil || err == nil {
		t.Fatal("incomplete options admitted")
	}
	if _, err := os.Stat(state); !os.IsNotExist(err) {
		t.Fatal("invalid options created state", err)
	}
	var zero manager.Manager
	if _, err := zero.Snapshot(context.Background()); err == nil {
		t.Fatal("zero manager granted status")
	}
	if err := zero.Close(context.Background()); err == nil {
		t.Fatal("zero manager closed as admitted")
	}
}

func TestPublicManagerLiveLifecycleAndReconnect(t *testing.T) {
	dir, err := os.MkdirTemp("/tmp", "mgr-test-*")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(dir) })
	if err := os.Chmod(dir, 0700); err != nil {
		t.Fatal(err)
	}
	runnerSock := filepath.Join(dir, "r.sock")
	stateDir := filepath.Join(dir, "state")

	m1, err := manager.Open(context.Background(), manager.Options{
		StateDir:     stateDir,
		RunnerSocket: runnerSock,
		Execution:    "exec-mgr-1",
		Adapter:      "line-fixture",
		InputState:   "idle",
		Selection:    manager.Selection{Vendor: "v1", Model: "m1", Reasoning: "r1"},
		IOTimeout:    2 * time.Second,
		StopSignal:   "term",
		Plan: &manager.Plan{
			Binary: "/bin/sh",
			Args:   []string{"-c", `while IFS= read -r line; do printf 'applied\t%s\n' "$line"; done`},
			Cwd:    dir,
			Env:    []string{},
		},
	})
	if err != nil {
		t.Fatal(err)
	}

	rec, err := m1.Enqueue(context.Background(), manager.Notice{ID: "n1", Reference: "task/1"})
	if err != nil || rec.Sequence != 1 {
		t.Fatalf("enqueue failed: %v %+v", err, rec)
	}

	deadline := time.Now().Add(2 * time.Second)
	for time.Now().Before(deadline) {
		st, err := m1.Snapshot(context.Background())
		if err != nil {
			t.Fatal(err)
		}
		if len(st.Records) == 1 && st.Records[0].State == "applied" {
			break
		}
		time.Sleep(15 * time.Millisecond)
	}

	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	obs, err := m1.Observe(ctx, 0)
	if err != nil || len(obs.Data) == 0 {
		t.Fatalf("observe failed: %v %+v", err, obs)
	}

	// Close m1 (controller release) and reconnect m2 to the same running runner.
	if err := m1.Close(context.Background()); err != nil {
		t.Fatal(err)
	}
	m2, err := manager.Open(context.Background(), manager.Options{
		StateDir:     stateDir,
		RunnerSocket: runnerSock,
		Execution:    "exec-mgr-1",
		Adapter:      "line-fixture",
		InputState:   "idle",
		Selection:    manager.Selection{Vendor: "v1", Model: "m1", Reasoning: "r1"},
		IOTimeout:    2 * time.Second,
	})
	if err != nil {
		t.Fatal(err)
	}
	defer m2.Close(context.Background())

	st2, err := m2.Snapshot(context.Background())
	if err != nil || st2.Epoch != 2 || len(st2.Records) != 1 || st2.Records[0].State != "applied" {
		t.Fatalf("unexpected reconnected state: %v %+v", err, st2)
	}

	stopRes, err := m2.Stop(ctx)
	if err != nil || stopRes.Code != "stopped" {
		t.Fatalf("stop failed: %v %+v", err, stopRes)
	}
}
