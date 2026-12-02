package sessionhost_test

import (
	"context"
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"

	ap "github.com/relux-works/haligward-sanctuary/internal/sessiondriver"
	"github.com/relux-works/haligward-sanctuary/internal/sessionhost"
)

func writeMockFigantheon(t *testing.T, dir, name, body string) string {
	t.Helper()
	p := filepath.Join(dir, name)
	if err := os.WriteFile(p, []byte("#!/bin/sh\n"+body+"\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	return p
}

func writeHaligwardConfig(t *testing.T, home string, providers map[string]any) {
	t.Helper()
	cfgDir := filepath.Join(home, ".haligward")
	if err := os.MkdirAll(cfgDir, 0o700); err != nil {
		t.Fatal(err)
	}
	raw, err := json.Marshal(map[string]any{
		"schema_version": 12,
		"providers":      providers,
	})
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(cfgDir, "config.json"), raw, 0o600); err != nil {
		t.Fatal(err)
	}
}

func TestRuntimeProviderDropInDoctorEnvConfigAndPrecedence(t *testing.T) {
	tmp := t.TempDir()
	homeDir := filepath.Join(tmp, "home")
	sanctuaryHome := filepath.Join(tmp, "sanctuary")
	if err := os.MkdirAll(sanctuaryHome, 0o700); err != nil {
		t.Fatal(err)
	}
	t.Setenv("HOME", homeDir)
	t.Setenv("HALIGWARD_CONFIG", "")
	t.Setenv("HALIGWARD_HOME", "")
	t.Setenv("ARCHON_CONFIG", "")
	t.Setenv("ARCHON_HOME", "")
	t.Setenv("CURATOR_CONFIG", "")
	t.Setenv("CURATOR_HOME", "")

	cfgFig := writeMockFigantheon(t, tmp, "figantheon-cfg", `
if [ "$1" != "drift" ]; then exit 2; fi
printf '{"protocol":"runtime-provider/v1","provider":"figantheon-cfg","report":{"checked_at":"2026-12-02T00:00:00Z","healthy":true,"error_count":0,"warn_count":0,"harnesses":[{"system":"fig-cfg-harness","installed":true,"binary":"/bin/fig-cfg","detected_release":"1.2.3","window":{"system":"fig-cfg-harness","current_release":"1.2.3","min_window_release":"1.0.0","feature_floor_release":"1.0.0","max_release_exclusive":"2.0.0"},"status":"ok","findings":[]}]}}\n'
`)
	envFig := writeMockFigantheon(t, tmp, "figantheon-env", `
if [ "$1" != "drift" ]; then exit 2; fi
printf '{"protocol":"runtime-provider/v1","provider":"figantheon-env","report":{"checked_at":"2026-12-02T00:00:00Z","healthy":false,"error_count":1,"warn_count":0,"harnesses":[{"system":"fig-env-harness","installed":true,"binary":"/bin/fig-env","detected_release":"9.0.0","window":{"system":"fig-env-harness","current_release":"1.2.3","min_window_release":"1.0.0","feature_floor_release":"1.0.0","max_release_exclusive":"2.0.0"},"status":"error","findings":[{"code":"major_version_cutover","severity":"error","detail":"fig-env-harness 9.0.0 crossed major"}]}]}}\n'
`)
	overrideFig := writeMockFigantheon(t, tmp, "figantheon-override", `
if [ "$1" != "drift" ]; then exit 2; fi
printf '{"protocol":"runtime-provider/v1","provider":"figantheon-override","report":{"checked_at":"2026-12-02T00:00:00Z","healthy":true,"error_count":0,"warn_count":0,"harnesses":[{"system":"fig-override-harness","installed":true,"binary":"/bin/fig-ov","detected_release":"3.4.5","window":{"system":"fig-override-harness","current_release":"3.4.5","min_window_release":"3.2.0","feature_floor_release":"3.2.0","max_release_exclusive":"4.0.0"},"status":"ok","findings":[]}]}}\n'
`)

	writeHaligwardConfig(t, homeDir, map[string]any{
		"runtime_provider": map[string]any{
			"executable": cfgFig,
			"enabled":    true,
		},
	})

	// 1. config.json providers.runtime_provider drives doctor --check-clis.
	t.Setenv(sessionhost.RuntimeProviderEnvVar, "")
	repCfg, err := sessionhost.RunDoctor(context.Background(), sessionhost.DoctorOptions{
		HomeDir:   sanctuaryHome,
		CheckCLIs: true,
	})
	if err != nil {
		t.Fatalf("RunDoctor(config): %v", err)
	}
	if !repCfg.Healthy || repCfg.CLIs == nil || len(repCfg.CLIs.Harnesses) != 1 || repCfg.CLIs.Harnesses[0].System != "fig-cfg-harness" {
		t.Fatalf("expected config figantheon report, got %+v", repCfg)
	}

	// 2. HALIGWARD_RUNTIME_PROVIDER env overrides config.json.
	t.Setenv(sessionhost.RuntimeProviderEnvVar, envFig)
	repEnv, err := sessionhost.RunDoctor(context.Background(), sessionhost.DoctorOptions{
		HomeDir:   sanctuaryHome,
		CheckCLIs: true,
	})
	if err != nil {
		t.Fatalf("RunDoctor(env): %v", err)
	}
	if repEnv.Healthy || repEnv.ErrorCount != 1 || repEnv.CLIs == nil || repEnv.CLIs.Harnesses[0].System != "fig-env-harness" {
		t.Fatalf("expected drifted env figantheon report, got %+v", repEnv)
	}
	if len(repEnv.Findings) != 1 || repEnv.Findings[0].Code != "cli_major_version_cutover" || repEnv.Findings[0].Subject != "fig-env-harness" {
		t.Fatalf("unexpected env doctor findings: %+v", repEnv.Findings)
	}

	// 3. Explicit RuntimeProvider override beats HALIGWARD_RUNTIME_PROVIDER and config.json.
	repOv, err := sessionhost.RunDoctor(context.Background(), sessionhost.DoctorOptions{
		HomeDir:         sanctuaryHome,
		CheckCLIs:       true,
		RuntimeProvider: overrideFig,
	})
	if err != nil {
		t.Fatalf("RunDoctor(override): %v", err)
	}
	if !repOv.Healthy || repOv.CLIs == nil || repOv.CLIs.Harnesses[0].System != "fig-override-harness" {
		t.Fatalf("expected explicit override figantheon report, got %+v", repOv)
	}
}

func TestRuntimeProviderDropInDriverNDJSONLifecycleAndDebugEvents(t *testing.T) {
	tmp := t.TempDir()
	closeMarker := filepath.Join(tmp, "closed.marker")
	figDriver := writeMockFigantheon(t, tmp, "figantheon-driver", `
if [ "$1" != "driver" ]; then exit 2; fi
printf '{"protocol":"runtime-provider/v1","op":"ready","resume_offset":42,"descriptor":{"Version":1,"ObservedRelease":"9.9.9","Name":"fig-driver","PrimaryTransport":"pipe","Capabilities":{"NextTurn":true,"Activity":true,"IdleFence":true}}}\n'
while IFS= read -r line; do
  case "$line" in
    *'"op":"begin"'*)
      printf '{"ok":true,"transition":{"Actions":[{"Key":"init-1","InputID":"","Bytes":"aW5pdAo="}],"Facts":null,"View":{"InputID":"","Activity":"unknown","NativeSession":"fig-sess","CurrentTurn":""},"Checkpoint":{"v":1,"step":"begin"}}}\n'
      ;;
    *'"op":"prepare"'*)
      printf '{"ok":true,"transition":{"Actions":[{"Key":"turn-1","InputID":"n1","Bytes":"dHVybgo="}],"Facts":null,"View":{"InputID":"n1","Activity":"busy","NativeSession":"fig-sess","CurrentTurn":""},"Checkpoint":{"v":1,"step":"prepare"}}}\n'
      ;;
    *'"op":"observe"'*)
      printf '{"ok":true,"transition":{"Actions":null,"Facts":[{"Kind":"input-accepted","InputID":"n1","NativeSession":"fig-sess","NativeID":"t1"}],"View":{"InputID":"n1","Activity":"idle","NativeSession":"fig-sess","CurrentTurn":"t1"},"Checkpoint":{"v":1,"step":"observe"}},"debug_events":[{"method":"item/agentMessage/delta","params":{"threadId":"fig-sess","turnId":"t1","itemId":"i1","delta":"fig-hello"}}]}\n'
      ;;
    *'"op":"snapshot"'*)
      printf '{"ok":true,"transition":{"Actions":null,"Facts":null,"View":{"InputID":"n1","Activity":"idle","NativeSession":"fig-sess","CurrentTurn":"t1"},"Checkpoint":{"v":1,"step":"snapshot"}}}\n'
      ;;
    *'"op":"close"'*)
      : > "`+closeMarker+`"
      printf '{"ok":true}\n'
      exit 0
      ;;
    *)
      printf '{"ok":false,"error":{"code":"unsupported_op","message":"bad op"}}\n'
      ;;
  esac
done
`)

	d, offset, err := sessionhost.OpenRuntimeDriver(figDriver, "fig-driver", sessionhost.SyntheticNotice, "", ap.Config{
		Lifecycle:     ap.Create,
		NativeRelease: "9.9.9",
		Workspace:     tmp,
	}, []byte(`{"v":1}`))
	if err != nil {
		t.Fatalf("OpenRuntimeDriver: %v", err)
	}
	if offset != 42 {
		t.Fatalf("resume offset = %d, want 42", offset)
	}
	if desc := d.Descriptor(); desc.Name != "fig-driver" || desc.ObservedRelease != "9.9.9" {
		t.Fatalf("unexpected descriptor: %+v", desc)
	}

	var mu sync.Mutex
	var debugSeen [][]byte
	d.SetDebugObserver(func(ev []byte) {
		mu.Lock()
		defer mu.Unlock()
		debugSeen = append(debugSeen, append([]byte(nil), ev...))
	})

	beg, err := d.Begin()
	if err != nil || len(beg.Actions) != 1 || beg.Actions[0].Key != "init-1" {
		t.Fatalf("Begin = (%+v, %v)", beg, err)
	}
	prep, err := d.Prepare(ap.Input{ID: "n1", Reference: "ref/1", Mode: ap.NextTurn})
	if err != nil || len(prep.Actions) != 1 || prep.Actions[0].Key != "turn-1" {
		t.Fatalf("Prepare = (%+v, %v)", prep, err)
	}
	obs, err := d.Observe(ap.Chunk{Offset: 42, Bytes: []byte("ok\n"), AtTail: true})
	if err != nil || obs.View.Activity != ap.Idle || len(obs.Facts) != 1 {
		t.Fatalf("Observe = (%+v, %v)", obs, err)
	}
	mu.Lock()
	evCount := len(debugSeen)
	var firstEv string
	if evCount > 0 {
		firstEv = string(debugSeen[0])
	}
	mu.Unlock()
	if evCount != 1 || !strings.Contains(firstEv, `"fig-hello"`) {
		t.Fatalf("expected 1 forwarded debug event containing fig-hello, got %d (%q)", evCount, firstEv)
	}

	snap := d.Snapshot()
	if string(snap.Checkpoint) != `{"v":1,"step":"snapshot"}` {
		t.Fatalf("unexpected snapshot checkpoint: %s", snap.Checkpoint)
	}

	if err := d.Close(); err != nil {
		t.Fatalf("Close: %v", err)
	}
	if _, err := os.Stat(closeMarker); err != nil {
		t.Fatalf("expected mock driver close handler to run: %v", err)
	}
	// Idempotent close must be safe.
	if err := d.Close(); err != nil {
		t.Fatalf("second Close: %v", err)
	}
}

func TestRuntimeProviderFailClosedModes(t *testing.T) {
	tmp := t.TempDir()
	homeDir := filepath.Join(tmp, "home")
	sanctuaryHome := filepath.Join(tmp, "sanctuary")
	if err := os.MkdirAll(sanctuaryHome, 0o700); err != nil {
		t.Fatal(err)
	}
	t.Setenv("HOME", homeDir)
	t.Setenv("HALIGWARD_CONFIG", "")
	t.Setenv("HALIGWARD_HOME", "")
	t.Setenv("ARCHON_CONFIG", "")
	t.Setenv("ARCHON_HOME", "")
	t.Setenv("CURATOR_CONFIG", "")
	t.Setenv("CURATOR_HOME", "")
	t.Setenv(sessionhost.RuntimeProviderEnvVar, "")

	// 1. runtime_provider_disabled in ~/.haligward/config.json fails closed.
	writeHaligwardConfig(t, homeDir, map[string]any{
		"runtime_provider": map[string]any{
			"executable": "haligward-pantheon",
			"enabled":    false,
		},
	})
	_, err := sessionhost.NewRuntimeProvider("").Drift(context.Background(), "", false, nil)
	var pe *sessionhost.RuntimeProviderError
	if !errors.As(err, &pe) || pe.Code != "runtime_provider_disabled" {
		t.Fatalf("expected runtime_provider_disabled from Drift, got %v", err)
	}
	if _, _, derr := sessionhost.OpenRuntimeDriver("", "codex", "", "", ap.Config{Lifecycle: ap.Create}, nil); !errors.As(derr, &pe) || pe.Code != "runtime_provider_disabled" {
		t.Fatalf("expected runtime_provider_disabled from OpenRuntimeDriver, got %v", derr)
	}
	docDisabled, err := sessionhost.RunDoctor(context.Background(), sessionhost.DoctorOptions{HomeDir: sanctuaryHome, CheckCLIs: true})
	if err != nil || docDisabled.Healthy || len(docDisabled.Findings) != 1 || docDisabled.Findings[0].Code != "runtime_provider_disabled" {
		t.Fatalf("expected doctor fail-closed runtime_provider_disabled, got report=%+v err=%v", docDisabled, err)
	}

	// 2. runtime_provider_unavailable on missing binary or unsafe executable path.
	for _, badExe := range []string{
		filepath.Join(tmp, "no-such-figantheon"),
		"figantheon;rm -rf /",
		"/tmp/../bin/figantheon",
	} {
		_, err := sessionhost.NewRuntimeProvider(badExe).Drift(context.Background(), "", false, nil)
		if !errors.As(err, &pe) || pe.Code != "runtime_provider_unavailable" {
			t.Fatalf("badExe=%q: expected runtime_provider_unavailable, got %v", badExe, err)
		}
		if _, _, derr := sessionhost.OpenRuntimeDriver(badExe, "codex", "", "", ap.Config{Lifecycle: ap.Create}, nil); !errors.As(derr, &pe) || pe.Code != "runtime_provider_unavailable" {
			t.Fatalf("badExe=%q: expected runtime_provider_unavailable from driver, got %v", badExe, derr)
		}
	}

	// 3. Malformed JSON & wrong protocol version fail closed with runtime_provider_invalid_response.
	badJSON := writeMockFigantheon(t, tmp, "figantheon-bad-json", `printf '{not-valid-json\n'`)
	_, err = sessionhost.NewRuntimeProvider(badJSON).Drift(context.Background(), "", false, nil)
	if !errors.As(err, &pe) || pe.Code != "runtime_provider_invalid_response" {
		t.Fatalf("expected runtime_provider_invalid_response for malformed drift JSON, got %v", err)
	}
	if _, _, derr := sessionhost.OpenRuntimeDriver(badJSON, "codex", "", "", ap.Config{Lifecycle: ap.Create}, nil); !errors.As(derr, &pe) || pe.Code != "runtime_provider_invalid_response" {
		t.Fatalf("expected runtime_provider_invalid_response for malformed driver JSON, got %v", derr)
	}
	docBadJSON, err := sessionhost.RunDoctor(context.Background(), sessionhost.DoctorOptions{
		HomeDir:         sanctuaryHome,
		CheckCLIs:       true,
		RuntimeProvider: badJSON,
	})
	if err != nil || docBadJSON.Healthy || len(docBadJSON.Findings) != 1 || docBadJSON.Findings[0].Code != "runtime_provider_invalid_response" {
		t.Fatalf("expected doctor fail-closed runtime_provider_invalid_response, got report=%+v err=%v", docBadJSON, err)
	}

	wrongProto := writeMockFigantheon(t, tmp, "figantheon-wrong-proto", `printf '{"protocol":"runtime-provider/v99","op":"ready","report":{"healthy":true}}\n'`)
	_, err = sessionhost.NewRuntimeProvider(wrongProto).Drift(context.Background(), "", false, nil)
	if !errors.As(err, &pe) || pe.Code != "runtime_provider_invalid_response" {
		t.Fatalf("expected runtime_provider_invalid_response for wrong drift protocol, got %v", err)
	}
	if _, _, derr := sessionhost.OpenRuntimeDriver(wrongProto, "codex", "", "", ap.Config{Lifecycle: ap.Create}, nil); !errors.As(derr, &pe) || pe.Code != "runtime_provider_invalid_response" {
		t.Fatalf("expected runtime_provider_invalid_response for wrong driver protocol, got %v", derr)
	}
}
