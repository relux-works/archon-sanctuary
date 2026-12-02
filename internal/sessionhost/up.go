package sessionhost

import (
	"context"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"sort"
	"strings"
	"time"

	"github.com/relux-works/haligward-sanctuary/internal/launchspec"
)

// UpStatus describes the planned or executed outcome for one seat in UpReport.
type UpStatus string

const (
	UpStatusStarted        UpStatus = "started"
	UpStatusAlreadyRunning UpStatus = "already_running"
	UpStatusDryRun         UpStatus = "dry_run"
	UpStatusError          UpStatus = "error"
)

// UpOptions configures `haligward-sanctuary up` seat discovery and launch planning.
type UpOptions struct {
	HomeDir         string
	Seat            string
	All             bool
	Tag             string
	BackendOverride string
	HaligwardBin    string
	Restart         bool
	DryRun          bool
	ProbeTimeout    time.Duration
}

// UpSeatPlan describes one discovered declarative seat ready for launch or skip.
type UpSeatPlan struct {
	Seat         string                      `json:"seat"`
	Harness      string                      `json:"harness"`
	Environment  string                      `json:"environment,omitempty"`
	Backend      string                      `json:"backend"`
	Supervisor   string                      `json:"supervisor,omitempty"`
	Cwd          string                      `json:"cwd,omitempty"`
	Tags         []string                    `json:"tags,omitempty"`
	HostAlive    bool                        `json:"host_alive"`
	Banner       string                      `json:"banner"`
	Status       UpStatus                    `json:"status"`
	SanctuaryArg []string                    `json:"sanctuary_args,omitempty"`
	TmuxCommand  []string                    `json:"tmux_command,omitempty"`
	Error        string                      `json:"error,omitempty"`
	Spec         launchspec.LaunchSpec       `json:"-"`
	Runtime      *launchspec.RuntimeSnapshot `json:"-"`
}

// UpReport aggregates planned/executed seat launches for a Sanctuary `up` call.
type UpReport struct {
	HomeDir string       `json:"home_dir"`
	DryRun  bool         `json:"dry_run"`
	Seats   []UpSeatPlan `json:"seats"`
}

// PlanUp discovers declarative seats under <home>/sessions/<seat>/launch.json,
// probes existing host.sock liveness, resolves effective interactive backends
// (defaulting to native per SPEC-016), and constructs deterministic start
// arguments without ever passing raw shell strings from launch.json.
func PlanUp(ctx context.Context, opts UpOptions) (UpReport, error) {
	if ctx == nil {
		ctx = context.Background()
	}
	homeDir := strings.TrimSpace(opts.HomeDir)
	if homeDir == "" {
		homeDir = DefaultHomeDir()
	}
	report := UpReport{
		HomeDir: homeDir,
		DryRun:  opts.DryRun,
		Seats:   []UpSeatPlan{},
	}

	seatArg := strings.TrimSpace(opts.Seat)
	tagFilter := strings.TrimSpace(opts.Tag)
	if seatArg != "" && (opts.All || tagFilter != "") {
		return report, errors.New("invalid_request: cannot combine a seat name with --all or --tag")
	}
	if seatArg == "" && !opts.All && tagFilter == "" {
		return report, errors.New("invalid_request: specify <seat>, --all, or --tag <tag>")
	}

	var backendOverride string
	if raw := strings.TrimSpace(opts.BackendOverride); raw != "" {
		norm, err := ValidInteractiveBackend(raw)
		if err != nil {
			return report, err
		}
		backendOverride = norm
	}

	haligwardBin := strings.TrimSpace(opts.HaligwardBin)
	if haligwardBin == "" {
		if found, err := exec.LookPath("haligward"); err == nil && found != "" {
			haligwardBin = found
		} else {
			haligwardBin = "haligward"
		}
	}

	timeout := opts.ProbeTimeout
	if timeout <= 0 {
		timeout = 500 * time.Millisecond
	}

	seatNames, err := discoverSeatNames(homeDir, seatArg)
	if err != nil {
		return report, err
	}

	for _, name := range seatNames {
		paths := ResolveSessionPaths(homeDir, name, "", "", "")
		specPath := filepath.Join(paths.SessionDir, launchspec.SpecFilename)
		spec, serr := launchspec.LoadSpec(specPath)
		if serr != nil {
			if seatArg != "" {
				if errors.Is(serr, os.ErrNotExist) {
					return report, fmt.Errorf("seat_launch_spec_not_found: %s (%s)", name, specPath)
				}
				return report, fmt.Errorf("invalid_seat_launch_spec: %s: %w", name, serr)
			}
			// In fleet discovery mode, record the corrupt spec rather than aborting other seats.
			report.Seats = append(report.Seats, UpSeatPlan{
				Seat:   name,
				Status: UpStatusError,
				Error:  serr.Error(),
			})
			continue
		}
		if spec.Seat != name {
			errMsg := fmt.Sprintf("launch.json seat %q does not match directory %q", spec.Seat, name)
			if seatArg != "" {
				return report, fmt.Errorf("invalid_seat_launch_spec: %s", errMsg)
			}
			report.Seats = append(report.Seats, UpSeatPlan{
				Seat:   name,
				Status: UpStatusError,
				Error:  errMsg,
			})
			continue
		}
		if tagFilter != "" && !spec.HasTag(tagFilter) {
			continue
		}

		rtPath := filepath.Join(paths.SessionDir, launchspec.RuntimeFilename)
		var rtPtr *launchspec.RuntimeSnapshot
		if loadedRT, rerr := launchspec.LoadRuntime(rtPath); rerr == nil {
			rtCopy := loadedRT
			rtPtr = &rtCopy
		}

		backend := spec.EffectiveBackend()
		if backendOverride != "" {
			backend = backendOverride
		}
		effectiveSpec := spec
		effectiveSpec.Backend = backend

		hostAlive := false
		if _, statErr := os.Stat(paths.HostSocket); statErr == nil {
			pctx, pcancel := context.WithTimeout(ctx, timeout)
			resp, cerr := Call(pctx, paths.HostSocket, Request{Op: "status"})
			pcancel()
			if cerr == nil && resp.Code == "ok" {
				hostAlive = true
			}
		}

		modeLabel := "saved"
		status := UpStatusDryRun
		if hostAlive && !opts.Restart {
			status = UpStatusAlreadyRunning
			modeLabel = "running"
		} else if opts.DryRun {
			status = UpStatusDryRun
			modeLabel = "dry-run"
		} else if hostAlive && opts.Restart {
			modeLabel = "restarted"
		}

		sanctuaryArgs, tmuxCmd := BuildUpStartArgs(homeDir, haligwardBin, effectiveSpec, backend)
		plan := UpSeatPlan{
			Seat:         spec.Seat,
			Harness:      spec.Harness,
			Environment:  spec.Environment,
			Backend:      backend,
			Supervisor:   spec.Supervisor,
			Cwd:          spec.Cwd,
			Tags:         slices.Clone(spec.Tags),
			HostAlive:    hostAlive,
			Banner:       launchspec.FormatBanner(effectiveSpec, rtPtr, modeLabel),
			Status:       status,
			SanctuaryArg: sanctuaryArgs,
			TmuxCommand:  tmuxCmd,
			Spec:         effectiveSpec,
			Runtime:      rtPtr,
		}
		report.Seats = append(report.Seats, plan)
	}

	return report, nil
}

func discoverSeatNames(homeDir, singleSeat string) ([]string, error) {
	if singleSeat != "" {
		if err := launchspec.ValidateSeatName(singleSeat); err != nil {
			return nil, fmt.Errorf("invalid_seat_name: %w", err)
		}
		return []string{singleSeat}, nil
	}
	sessionsRoot := filepath.Join(homeDir, "sessions")
	entries, err := os.ReadDir(sessionsRoot)
	if err != nil {
		if os.IsNotExist(err) {
			return nil, nil
		}
		return nil, err
	}
	var seats []string
	for _, entry := range entries {
		if !entry.IsDir() {
			continue
		}
		name := entry.Name()
		specPath := filepath.Join(sessionsRoot, name, launchspec.SpecFilename)
		if _, err := os.Stat(specPath); err == nil {
			seats = append(seats, name)
		}
	}
	sort.Strings(seats)
	return seats, nil
}

// BuildUpStartArgs produces the Sanctuary CLI invocation (and optional tmux
// session bootstrap argv when backend == "tmux") for a validated LaunchSpec.
// It never sets --fresh so persisted GoalChain, Reminders, WakeHooks, and
// isolated ANTIGRAVITY_APP_DATA_DIR survive restarts and reboots.
func BuildUpStartArgs(homeDir, haligwardBin string, spec launchspec.LaunchSpec, backend string) ([]string, []string) {
	if backend == "" {
		backend = spec.EffectiveBackend()
	}
	if haligwardBin == "" {
		haligwardBin = "haligward"
	}
	innerCmd := quoteArg(haligwardBin) + " up " + quoteArg(spec.Seat) + " --once"

	if backend == BackendTmux {
		tmuxCmd := []string{"tmux", "new-session", "-d", "-s", spec.Seat}
		if spec.Cwd != "" {
			tmuxCmd = append(tmuxCmd, "-c", spec.Cwd)
		}
		tmuxCmd = append(tmuxCmd, haligwardBin, "up", spec.Seat, "--once")

		args := []string{
			"serve",
			"--detach",
			"--home", homeDir,
			"--execution", spec.Seat,
			"--mode", ModeInteractive,
			"--interactive-backend", BackendTmux,
			"--adapter", "json-fixture",
			"--input-state", string(InputIdle),
			"--tmux-session", spec.Seat,
		}
		if spec.Cwd != "" {
			args = append(args, "--workspace", spec.Cwd)
		}
		args = appendSupervisorArgs(args, spec.Supervisor)
		return args, tmuxCmd
	}

	args := []string{
		"start",
		"--detach",
		"--home", homeDir,
		"--execution", spec.Seat,
		"--mode", ModeInteractive,
		"--interactive-backend", BackendNative,
	}
	if spec.Cwd != "" {
		args = append(args, "--workspace", spec.Cwd)
	}
	args = appendSupervisorArgs(args, spec.Supervisor)
	args = append(args, "--cmd", innerCmd)
	return args, nil
}

func appendSupervisorArgs(args []string, supervisor string) []string {
	sup := strings.TrimSpace(supervisor)
	if sup != "" {
		return append(args, "--supervisor", sup, "--auto-supervisor-hook=true")
	}
	return append(args, "--supervisor", "", "--auto-supervisor-hook=false")
}

func quoteArg(s string) string {
	if s == "" {
		return "''"
	}
	needsQuote := false
	for _, r := range s {
		if r == ' ' || r == '\t' || r == '\n' || r == '\'' || r == '"' || r == '\\' {
			needsQuote = true
			break
		}
	}
	if !needsQuote {
		return s
	}
	return "'" + strings.ReplaceAll(s, "'", `'\''`) + "'"
}
