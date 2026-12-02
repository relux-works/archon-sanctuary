package launchspec_test

import (
	"errors"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/relux-works/haligward-sanctuary/internal/launchspec"
)

func TestLaunchSpecSaveLoadResumeAndBanner(t *testing.T) {
	dir := t.TempDir()
	specPath := filepath.Join(dir, launchspec.SpecFilename)
	rtPath := filepath.Join(dir, launchspec.RuntimeFilename)

	spec := launchspec.LaunchSpec{
		Seat:        "lead-a",
		Environment: "tech-lead",
		Harness:     "agy",
		Model:       "model-a",
		Effort:      "xhigh",
		Permissions: "yolo",
		Cwd:         "/work/repo",
		Resume:      launchspec.ResumeLast,
		Tags:        []string{"leads", "leads"},
	}
	if err := launchspec.SaveSpec(specPath, spec); err != nil {
		t.Fatalf("SaveSpec: %v", err)
	}
	info, err := os.Stat(specPath)
	if err != nil {
		t.Fatal(err)
	}
	if info.Mode().Perm() != 0600 {
		t.Fatalf("launch.json mode = %o, want 0600", info.Mode().Perm())
	}

	loaded, err := launchspec.LoadSpec(specPath)
	if err != nil {
		t.Fatalf("LoadSpec: %v", err)
	}
	if loaded.Version != launchspec.CurrentVersion || loaded.Harness != "antigravity" || loaded.EffectiveBackend() != launchspec.BackendNative {
		t.Fatalf("unexpected normalized spec: %+v", loaded)
	}
	if !slices.Equal(loaded.Tags, []string{"leads"}) || !loaded.HasTag("LEADS") {
		t.Fatalf("unexpected tags: %v", loaded.Tags)
	}

	exitZero := 0
	rt := launchspec.RuntimeSnapshot{
		Seat:               "lead-a",
		LastConversationID: "conv-999",
		ProfileRev:         "sha256:abc",
		StartedAt:          "2026-12-01T13:00:00Z",
		ExitStatus:         &exitZero,
	}
	if err := launchspec.SaveRuntime(rtPath, rt); err != nil {
		t.Fatalf("SaveRuntime: %v", err)
	}
	loadedRT, err := launchspec.LoadRuntime(rtPath)
	if err != nil {
		t.Fatalf("LoadRuntime: %v", err)
	}
	if cont, id, label := launchspec.ResolveResume(loaded, &loadedRT); cont || id != "conv-999" || label != "conv-999" {
		t.Fatalf("ResolveResume(with runtime) = (%v, %q, %q)", cont, id, label)
	}
	if cont, id, label := launchspec.ResolveResume(loaded, nil); !cont || id != "" || label != launchspec.ResumeLast {
		t.Fatalf("ResolveResume(no runtime) = (%v, %q, %q)", cont, id, label)
	}

	banner := launchspec.FormatBanner(loaded, &loadedRT, "saved")
	wantBanner := "seat=lead-a harness=antigravity model=model-a effort=xhigh perms=yolo backend=native cwd=/work/repo resume=conv-999 [saved]"
	if banner != wantBanner {
		t.Fatalf("banner = %q, want %q", banner, wantBanner)
	}
}

func TestLaunchSpecApplyOverridesAndRefusals(t *testing.T) {
	base := launchspec.LaunchSpec{
		Seat:        "worker-1",
		Environment: "default",
		Harness:     "codex",
		Model:       "model-1",
		Effort:      "medium",
		Permissions: "native",
	}
	newModel := "model-2"
	newEffort := "high"
	newBackend := "tmux"
	updated, changed := launchspec.ApplyOverrides(base, launchspec.Overrides{
		Model:   &newModel,
		Effort:  &newEffort,
		Backend: &newBackend,
	})
	if !changed || updated.Model != "model-2" || updated.Effort != "high" || updated.EffectiveBackend() != launchspec.BackendTmux {
		t.Fatalf("ApplyOverrides mismatch: changed=%v updated=%+v", changed, updated)
	}
	if _, changedAgain := launchspec.ApplyOverrides(updated, launchspec.Overrides{Model: &newModel}); changedAgain {
		t.Fatalf("expected identical override to report changed=false")
	}

	// Unknown / raw shell command fields MUST be refused.
	if _, err := launchspec.DecodeSpec([]byte(`{"version":"launch-spec/v1","seat":"bad","harness":"codex","command":"rm -rf /"}`)); !errors.Is(err, launchspec.ErrInvalidSpec) {
		t.Fatalf("expected ErrInvalidSpec for raw command field, got %v", err)
	}
	// Path traversal in seat name MUST be refused.
	if _, err := launchspec.DecodeSpec([]byte(`{"version":"launch-spec/v1","seat":"../escape","harness":"codex"}`)); !errors.Is(err, launchspec.ErrInvalidSeat) {
		t.Fatalf("expected ErrInvalidSeat for traversal seat, got %v", err)
	}
	// Unknown backend MUST be refused.
	if _, err := launchspec.DecodeSpec([]byte(`{"version":"launch-spec/v1","seat":"ok","harness":"codex","backend":"screen"}`)); !errors.Is(err, launchspec.ErrInvalidSpec) || !strings.Contains(err.Error(), "backend") {
		t.Fatalf("expected invalid backend refusal, got %v", err)
	}
	// Invalid permissions MUST be refused.
	if _, err := launchspec.DecodeSpec([]byte(`{"version":"launch-spec/v1","seat":"ok","harness":"codex","permissions":"root"}`)); !errors.Is(err, launchspec.ErrInvalidSpec) {
		t.Fatalf("expected invalid permissions refusal, got %v", err)
	}
	// Control characters MUST be refused.
	if _, err := launchspec.DecodeSpec([]byte(`{"version":"launch-spec/v1","seat":"ok","harness":"codex","model":"bad\nmodel"}`)); !errors.Is(err, launchspec.ErrInvalidSpec) {
		t.Fatalf("expected control char refusal, got %v", err)
	}
	// Runtime trailing tokens or unknown fields MUST be refused.
	if _, err := launchspec.DecodeRuntime([]byte(`{"version":"seat-runtime/v1","seat":"ok","extra":1}`)); !errors.Is(err, launchspec.ErrInvalidRuntime) {
		t.Fatalf("expected ErrInvalidRuntime for unknown field, got %v", err)
	}
}
