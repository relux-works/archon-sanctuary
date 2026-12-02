// Package launchspec defines the closed declarative LaunchSpec (launch.json)
// and RuntimeSnapshot (runtime.json) contracts for Haligward seats (HS-WIRE-007).
//
// A Seat separates one concrete launch instance (model, effort, permissions,
// cwd, resume policy, supervisor, backend, tags) from its static Environment
// (profile, skills, MCP). LaunchSpec NEVER stores raw shell command strings.
package launchspec

import (
	"errors"
	"fmt"
	"regexp"
	"slices"
	"strings"
)

const (
	// CurrentVersion is the closed schema identifier for launch.json.
	CurrentVersion = "launch-spec/v1"
	// CurrentRuntimeVersion is the closed schema identifier for runtime.json.
	CurrentRuntimeVersion = "seat-runtime/v1"

	// ResumeLast resumes the recorded runtime conversation ID if present,
	// falling back to harness --continue / resume --last.
	ResumeLast = "last"
	// ResumeNew starts a fresh session without continuing or resuming.
	ResumeNew = "new"

	// BackendNative is the first-class default interactive Sanctuary backend.
	BackendNative = "native"
	// BackendTmux selects the tmux interactive backend explicitly.
	BackendTmux = "tmux"

	// PermissionModeNative keeps the harness's native approval posture.
	PermissionModeNative = "native"
	// PermissionModeYolo enables full-auto / skip-permissions posture.
	PermissionModeYolo = "yolo"

	// SpecFilename is the canonical declarative launch file inside a seat dir.
	SpecFilename = "launch.json"
	// RuntimeFilename is the canonical runtime snapshot inside a seat dir.
	RuntimeFilename = "runtime.json"
)

var (
	// ErrInvalidSpec reports a malformed or policy-violating LaunchSpec.
	ErrInvalidSpec = errors.New("launchspec: invalid launch specification")
	// ErrInvalidSeat reports a missing or unsafe seat identifier.
	ErrInvalidSeat = errors.New("launchspec: invalid seat identifier")
	// ErrInvalidRuntime reports a malformed RuntimeSnapshot.
	ErrInvalidRuntime = errors.New("launchspec: invalid runtime snapshot")
)

var validSeatPattern = regexp.MustCompile(`^[a-zA-Z0-9][a-zA-Z0-9._-]{0,63}$`)

var canonicalHarnessAliases = map[string]string{
	"claude": "claude_code",
	"codex":  "codex_cli",
	"agy":    "antigravity",
	"kimi":   "kimi_code",
}

var canonicalSystemAliases = map[string]string{
	"claude":      "claude-code",
	"claude_code": "claude-code",
	"codex_cli":   "codex",
	"agy":         "antigravity",
	"kimi_code":   "kimi",
	"gemini":      "gemini-cli",
	"qwen":        "qwen-code",
}

// LaunchSpec is the declarative configuration persisted at seats/<name>/launch.json.
// Raw shell command strings are intentionally excluded from this schema.
type LaunchSpec struct {
	Version     string   `json:"version"`
	Seat        string   `json:"seat"`
	Environment string   `json:"environment,omitempty"`
	Harness     string   `json:"harness"`
	Model       string   `json:"model,omitempty"`
	Effort      string   `json:"effort,omitempty"`
	Permissions string   `json:"permissions,omitempty"`
	Cwd         string   `json:"cwd,omitempty"`
	Workspaces  []string `json:"workspaces,omitempty"`
	Resume      string   `json:"resume,omitempty"`
	Supervisor  string   `json:"supervisor,omitempty"`
	Backend     string   `json:"backend,omitempty"`
	Tags        []string `json:"tags,omitempty"`
}

// RuntimeSnapshot records the mutable runtime state of a seat at seats/<name>/runtime.json.
type RuntimeSnapshot struct {
	Version            string `json:"version"`
	Seat               string `json:"seat"`
	LastConversationID string `json:"last_conversation_id,omitempty"`
	ProfileRev         string `json:"profile_rev,omitempty"`
	StartedAt          string `json:"started_at,omitempty"`
	ExitStatus         *int   `json:"exit_status,omitempty"`
}

// Overrides carries explicit CLI override fields merged onto a base LaunchSpec.
type Overrides struct {
	Environment *string
	Harness     *string
	Model       *string
	Effort      *string
	Permissions *string
	Cwd         *string
	Workspaces  []string
	SetWorksp   bool
	Resume      *string
	Supervisor  *string
	Backend     *string
	Tags        []string
	SetTags     bool
}

// CanonicalHarnessID normalizes short CLI aliases to canonical harness IDs.
func CanonicalHarnessID(raw string) string {
	trimmed := strings.TrimSpace(raw)
	if canonical, ok := canonicalHarnessAliases[trimmed]; ok {
		return canonical
	}
	return trimmed
}

func validSystemID(raw string) bool {
	trimmed := strings.TrimSpace(raw)
	if mapped, ok := canonicalSystemAliases[trimmed]; ok {
		trimmed = mapped
	}
	if trimmed == "" {
		return false
	}
	lowered := strings.ToLower(trimmed)
	for _, seg := range strings.Split(lowered, "-") {
		if seg == "" {
			return false
		}
		for _, r := range seg {
			if (r >= 'a' && r <= 'z') || (r >= '0' && r <= '9') {
				continue
			}
			return false
		}
	}
	return true
}

// ValidateSeatName rejects empty, oversized, or path-traversing seat names.
func ValidateSeatName(seat string) error {
	s := strings.TrimSpace(seat)
	if s == "" || s == "." || s == ".." || strings.Contains(s, "..") || !validSeatPattern.MatchString(s) {
		return fmt.Errorf("%w: %q", ErrInvalidSeat, seat)
	}
	return nil
}

// Normalize canonicalizes whitespace, defaults Version, and normalizes Harness.
func (s LaunchSpec) Normalize() LaunchSpec {
	out := s
	out.Version = strings.TrimSpace(out.Version)
	if out.Version == "" {
		out.Version = CurrentVersion
	}
	out.Seat = strings.TrimSpace(out.Seat)
	out.Environment = strings.TrimSpace(out.Environment)
	out.Harness = CanonicalHarnessID(out.Harness)
	out.Model = strings.TrimSpace(out.Model)
	out.Effort = strings.TrimSpace(out.Effort)
	out.Permissions = strings.ToLower(strings.TrimSpace(out.Permissions))
	out.Cwd = strings.TrimSpace(out.Cwd)
	out.Resume = strings.TrimSpace(out.Resume)
	out.Supervisor = strings.TrimSpace(out.Supervisor)
	out.Backend = strings.ToLower(strings.TrimSpace(out.Backend))
	if len(out.Workspaces) > 0 {
		ws := make([]string, 0, len(out.Workspaces))
		for _, w := range out.Workspaces {
			if t := strings.TrimSpace(w); t != "" {
				ws = append(ws, t)
			}
		}
		out.Workspaces = ws
	}
	if len(out.Tags) > 0 {
		tags := make([]string, 0, len(out.Tags))
		for _, t := range out.Tags {
			if c := strings.TrimSpace(t); c != "" && !slices.Contains(tags, c) {
				tags = append(tags, c)
			}
		}
		out.Tags = tags
	}
	return out
}

// EffectiveBackend returns the interactive Sanctuary backend for this seat,
// defaulting to BackendNative when omitted.
func (s LaunchSpec) EffectiveBackend() string {
	b := strings.ToLower(strings.TrimSpace(s.Backend))
	if b == "" {
		return BackendNative
	}
	return b
}

// EffectivePermissions returns the normalized permission posture ("native" or "yolo").
func (s LaunchSpec) EffectivePermissions() string {
	p := strings.ToLower(strings.TrimSpace(s.Permissions))
	if p == "" {
		return PermissionModeNative
	}
	return p
}

// HasTag reports whether the seat carries tag (case-insensitive).
func (s LaunchSpec) HasTag(tag string) bool {
	want := strings.TrimSpace(tag)
	if want == "" {
		return false
	}
	for _, t := range s.Tags {
		if strings.EqualFold(strings.TrimSpace(t), want) {
			return true
		}
	}
	return false
}

// Validate enforces the closed LaunchSpec contract.
func (s LaunchSpec) Validate() error {
	n := s.Normalize()
	if n.Version != CurrentVersion {
		return fmt.Errorf("%w: unsupported version %q (want %q)", ErrInvalidSpec, n.Version, CurrentVersion)
	}
	if err := ValidateSeatName(n.Seat); err != nil {
		return err
	}
	if n.Harness == "" {
		return fmt.Errorf("%w: harness is required", ErrInvalidSpec)
	}
	if !validSystemID(n.Harness) {
		return fmt.Errorf("%w: invalid harness %q", ErrInvalidSpec, n.Harness)
	}
	if n.Permissions != "" && n.Permissions != PermissionModeNative && n.Permissions != PermissionModeYolo {
		return fmt.Errorf("%w: invalid permissions %q (want %s or %s)", ErrInvalidSpec, n.Permissions, PermissionModeNative, PermissionModeYolo)
	}
	if n.Backend != "" && n.Backend != BackendNative && n.Backend != BackendTmux {
		return fmt.Errorf("%w: invalid backend %q (want %s or %s)", ErrInvalidSpec, n.Backend, BackendNative, BackendTmux)
	}
	if n.Supervisor != "" {
		if err := ValidateSeatName(n.Supervisor); err != nil {
			return fmt.Errorf("%w: invalid supervisor %q", ErrInvalidSpec, n.Supervisor)
		}
	}
	if strings.ContainsAny(n.Model, "\r\n\x00") || strings.ContainsAny(n.Effort, "\r\n\x00") || strings.ContainsAny(n.Resume, "\r\n\x00") {
		return fmt.Errorf("%w: control characters are forbidden in launch spec fields", ErrInvalidSpec)
	}
	return nil
}

// ApplyOverrides merges explicit CLI override fields onto base and reports
// whether any field changed.
func ApplyOverrides(base LaunchSpec, ov Overrides) (LaunchSpec, bool) {
	before := base.Normalize()
	out := before
	if ov.Environment != nil {
		out.Environment = strings.TrimSpace(*ov.Environment)
	}
	if ov.Harness != nil {
		out.Harness = CanonicalHarnessID(*ov.Harness)
	}
	if ov.Model != nil {
		out.Model = strings.TrimSpace(*ov.Model)
	}
	if ov.Effort != nil {
		out.Effort = strings.TrimSpace(*ov.Effort)
	}
	if ov.Permissions != nil {
		out.Permissions = strings.ToLower(strings.TrimSpace(*ov.Permissions))
	}
	if ov.Cwd != nil {
		out.Cwd = strings.TrimSpace(*ov.Cwd)
	}
	if ov.SetWorksp {
		out.Workspaces = slices.Clone(ov.Workspaces)
	}
	if ov.Resume != nil {
		out.Resume = strings.TrimSpace(*ov.Resume)
	}
	if ov.Supervisor != nil {
		out.Supervisor = strings.TrimSpace(*ov.Supervisor)
	}
	if ov.Backend != nil {
		out.Backend = strings.ToLower(strings.TrimSpace(*ov.Backend))
	}
	if ov.SetTags {
		out.Tags = slices.Clone(ov.Tags)
	}
	out = out.Normalize()
	changed := out.Version != before.Version ||
		out.Seat != before.Seat ||
		out.Environment != before.Environment ||
		out.Harness != before.Harness ||
		out.Model != before.Model ||
		out.Effort != before.Effort ||
		out.Permissions != before.Permissions ||
		out.Cwd != before.Cwd ||
		out.Resume != before.Resume ||
		out.Supervisor != before.Supervisor ||
		out.Backend != before.Backend ||
		!slices.Equal(out.Workspaces, before.Workspaces) ||
		!slices.Equal(out.Tags, before.Tags)
	return out, changed
}

// ResolveResume resolves spec.Resume against an optional RuntimeSnapshot into
// (continueSession, resumeID, displayLabel).
func ResolveResume(spec LaunchSpec, rt *RuntimeSnapshot) (bool, string, string) {
	r := strings.TrimSpace(spec.Resume)
	switch {
	case r == "", strings.EqualFold(r, ResumeNew):
		return false, "", ResumeNew
	case strings.EqualFold(r, ResumeLast):
		if rt != nil && strings.TrimSpace(rt.LastConversationID) != "" {
			id := strings.TrimSpace(rt.LastConversationID)
			return false, id, id
		}
		return true, "", ResumeLast
	default:
		return false, r, r
	}
}

// FormatBanner renders the mandatory crisp 1-line startup banner for a seat
// launch so operators never silently drift on stale overrides.
func FormatBanner(spec LaunchSpec, rt *RuntimeSnapshot, modeLabel string) string {
	spec = spec.Normalize()
	model := spec.Model
	if model == "" {
		model = "default"
	}
	effort := spec.Effort
	if effort == "" {
		effort = "default"
	}
	cwd := spec.Cwd
	if cwd == "" {
		cwd = "."
	}
	_, _, resumeLabel := ResolveResume(spec, rt)
	if modeLabel == "" {
		modeLabel = "up"
	}
	return fmt.Sprintf("seat=%s harness=%s model=%s effort=%s perms=%s backend=%s cwd=%s resume=%s [%s]",
		spec.Seat, spec.Harness, model, effort, spec.EffectivePermissions(), spec.EffectiveBackend(), cwd, resumeLabel, modeLabel)
}
