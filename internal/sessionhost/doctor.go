package sessionhost

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"syscall"
	"time"
)

// DoctorSeverity classifies diagnostic findings produced by RunDoctor.
type DoctorSeverity string

const (
	DoctorSeverityError DoctorSeverity = "error"
	DoctorSeverityWarn  DoctorSeverity = "warn"
)

// DoctorOptions configures a Sanctuary health audit across session directories
// and (when CheckCLIs is enabled) installed agent CLIs via runtime-provider/v1.
type DoctorOptions struct {
	HomeDir         string
	Execution       string
	ActiveOnly      bool
	CheckCLIs       bool
	CLIEnv          []string
	RuntimeProvider string
	ProbeTimeout    time.Duration
	MaxSymlinkDepth int
}

// DoctorFinding describes a single health issue discovered during a doctor run.
type DoctorFinding struct {
	Code      string         `json:"code"`
	Severity  DoctorSeverity `json:"severity"`
	Execution string         `json:"execution"`
	Subject   string         `json:"subject,omitempty"`
	Detail    string         `json:"detail"`
	Hint      string         `json:"hint,omitempty"`
}

// DoctorSessionStatus summarizes the audited health of one session directory.
type DoctorSessionStatus struct {
	Execution        string `json:"execution"`
	HostSocketExists bool   `json:"host_socket_exists"`
	HostAlive        bool   `json:"host_alive"`
	RunnerAlive      bool   `json:"runner_alive"`
	RunnerPID        int    `json:"runner_pid,omitempty"`
	WakeHookCount    int    `json:"wake_hook_count"`
	BrokenSymlinks   int    `json:"broken_symlinks"`
	FindingCount     int    `json:"finding_count"`
}

// DoctorReport is the deterministic structured output of RunDoctor.
type DoctorReport struct {
	HomeDir        string                  `json:"home_dir"`
	CheckedAt      string                  `json:"checked_at"`
	SessionsTotal  int                     `json:"sessions_total"`
	ActiveSessions int                     `json:"active_sessions"`
	Healthy        bool                    `json:"healthy"`
	ErrorCount     int                     `json:"error_count"`
	WarnCount      int                     `json:"warn_count"`
	Findings       []DoctorFinding         `json:"findings"`
	Sessions       []DoctorSessionStatus   `json:"sessions"`
	CLIs           *CapabilityDriftReport `json:"clis,omitempty"`
}

// RunDoctor audits Sanctuary session directories for active host.sock liveness,
// WakeHook target reachability and delivery errors, corrupt state files, and
// broken symlinks (e.g. gemini-dir/antigravity-cli).
func RunDoctor(ctx context.Context, opts DoctorOptions) (DoctorReport, error) {
	if ctx == nil {
		ctx = context.Background()
	}
	homeDir := strings.TrimSpace(opts.HomeDir)
	if homeDir == "" {
		homeDir = DefaultHomeDir()
	}
	probeTimeout := opts.ProbeTimeout
	if probeTimeout <= 0 {
		probeTimeout = 500 * time.Millisecond
	}
	maxDepth := opts.MaxSymlinkDepth
	if maxDepth <= 0 {
		maxDepth = 5
	}

	report := DoctorReport{
		HomeDir:   homeDir,
		CheckedAt: time.Now().UTC().Format(time.RFC3339),
		Healthy:   true,
		Findings:  []DoctorFinding{},
		Sessions:  []DoctorSessionStatus{},
	}

	sessionsRoot := filepath.Join(homeDir, "sessions")
	var execIDs []string
	if target := strings.TrimSpace(opts.Execution); target != "" {
		sessDir := filepath.Join(sessionsRoot, target)
		if st, err := os.Stat(sessDir); err != nil || !st.IsDir() {
			return report, fmt.Errorf("session_not_found: %s", target)
		}
		execIDs = []string{target}
	} else {
		entries, err := os.ReadDir(sessionsRoot)
		if err != nil {
			if !os.IsNotExist(err) {
				return report, err
			}
		} else {
			for _, entry := range entries {
				if entry.IsDir() {
					execIDs = append(execIDs, entry.Name())
				}
			}
			sort.Strings(execIDs)
		}
	}

	targetLiveness := map[string]bool{}
	probeTargetAlive := func(execID string) bool {
		if alive, cached := targetLiveness[execID]; cached {
			return alive
		}
		paths := ResolveSessionPaths(homeDir, execID, "", "", "")
		pctx, cancel := context.WithTimeout(ctx, probeTimeout)
		resp, err := Call(pctx, paths.HostSocket, Request{Op: "status"})
		cancel()
		alive := err == nil && resp.Code == "ok"
		targetLiveness[execID] = alive
		return alive
	}

	explicitTarget := strings.TrimSpace(opts.Execution) != ""

	for _, execID := range execIDs {
		if ctx.Err() != nil {
			return report, ctx.Err()
		}
		paths := ResolveSessionPaths(homeDir, execID, "", "", "")
		var findings []DoctorFinding
		addFinding := func(f DoctorFinding) {
			f.Execution = execID
			findings = append(findings, f)
		}

		// 1. Check host.sock presence and live status probe.
		_, sockStatErr := os.Lstat(paths.HostSocket)
		hostSockExists := sockStatErr == nil
		var liveState State
		var haveState bool
		hostAlive := false
		if hostSockExists {
			pctx, cancel := context.WithTimeout(ctx, probeTimeout)
			resp, err := Call(pctx, paths.HostSocket, Request{Op: "status"})
			cancel()
			if err == nil && resp.Code == "ok" {
				hostAlive = true
				liveState = resp.State
				haveState = true
				targetLiveness[execID] = true
			} else if err == nil {
				targetLiveness[execID] = false
				addFinding(DoctorFinding{
					Code:     "host_unhealthy_status",
					Severity: DoctorSeverityError,
					Subject:  "host.sock",
					Detail:   fmt.Sprintf("status returned code=%s", resp.Code),
					Hint:     fmt.Sprintf("inspect session logs under %s or restart %s", paths.SessionDir, execID),
				})
			} else {
				targetLiveness[execID] = false
			}
		} else {
			targetLiveness[execID] = false
		}

		// 2. Fallback to persisted state.json if host is not responding.
		// Open once to keep mtime/owner UID and JSON contents from the same snapshot.
		statePath := filepath.Join(paths.StateDir, "state.json")
		var stateMtime time.Time
		var hasStateMtime bool
		var stateOwnerUID *uint32
		if f, oerr := os.Open(statePath); oerr == nil {
			if fi, serr := f.Stat(); serr == nil {
				stateMtime = fi.ModTime()
				hasStateMtime = true
				if stSys, ok := fi.Sys().(*syscall.Stat_t); ok {
					u := stSys.Uid
					stateOwnerUID = &u
				}
			}
			if !haveState {
				raw, rerr := io.ReadAll(io.LimitReader(f, 1024*1024))
				if rerr != nil {
					addFinding(DoctorFinding{
						Code:     "unreadable_state_json",
						Severity: DoctorSeverityError,
						Subject:  "state.json",
						Detail:   rerr.Error(),
					})
				} else if uerr := json.Unmarshal(raw, &liveState); uerr != nil {
					addFinding(DoctorFinding{
						Code:     "corrupt_state_json",
						Severity: DoctorSeverityError,
						Subject:  "state.json",
						Detail:   uerr.Error(),
						Hint:     fmt.Sprintf("inspect or reset corrupt state.json for %s (--fresh)", execID),
					})
				} else {
					haveState = true
				}
			}
			_ = f.Close()
		} else if !haveState && !errors.Is(oerr, os.ErrNotExist) {
			addFinding(DoctorFinding{
				Code:     "unreadable_state_json",
				Severity: DoctorSeverityError,
				Subject:  "state.json",
				Detail:   oerr.Error(),
			})
		}

		// 3. Check runner PID identity/liveness and detect dead-host / stale-socket states.
		runnerPID := 0
		runnerAlive := false
		runnerUnverifiable := ""
		if haveState && liveState.RunnerPID > 0 {
			runnerPID = liveState.RunnerPID
			runnerAlive, runnerUnverifiable = runnerProcessLiveness(
				runnerPID,
				liveState.RunnerStartedAt,
				stateOwnerUID,
				stateMtime,
				hasStateMtime,
				hostAlive,
			)
		}

		if opts.ActiveOnly && !hostAlive && !runnerAlive {
			continue
		}

		if !hostAlive && runnerAlive {
			addFinding(DoctorFinding{
				Code:     "host_dead_runner_alive",
				Severity: DoctorSeverityError,
				Subject:  "host.sock",
				Detail:   fmt.Sprintf("runner pid=%d is alive but host.sock is unreachable", runnerPID),
				Hint:     fmt.Sprintf("restart host supervision for %s or inspect %s", execID, filepath.Join(paths.SessionDir, "host.log")),
			})
		} else if !hostAlive && runnerUnverifiable != "" {
			addFinding(DoctorFinding{
				Code:     "runner_identity_unverifiable",
				Severity: DoctorSeverityError,
				Subject:  fmt.Sprintf("pid %d", runnerPID),
				Detail:   fmt.Sprintf("runner process exists but identity could not be verified (%s)", runnerUnverifiable),
				Hint:     fmt.Sprintf("inspect runner_started_at or process-probe availability for %s", execID),
			})
		} else if hostSockExists && !hostAlive {
			addFinding(DoctorFinding{
				Code:     "stale_host_socket",
				Severity: DoctorSeverityWarn,
				Subject:  "host.sock",
				Detail:   "host.sock exists on disk but no live host is listening",
				Hint:     fmt.Sprintf("remove stale %s or restart with --fresh", paths.HostSocket),
			})
		}

		// 4. Audit WakeHooks on active sessions (or explicitly requested session).
		hookCount := 0
		if haveState {
			hookCount = len(liveState.WakeHooks)
		}
		if haveState && (hostAlive || runnerAlive || explicitTarget) {
			for _, wh := range liveState.WakeHooks {
				if strings.TrimSpace(wh.TargetExecution) == "" && strings.TrimSpace(wh.TmuxSession) == "" && strings.TrimSpace(wh.Command) == "" {
					addFinding(DoctorFinding{
						Code:     "wakehook_missing_target",
						Severity: DoctorSeverityError,
						Subject:  wh.ID,
						Detail:   "wakehook declares no target_execution, tmux_session, or command",
						Hint:     fmt.Sprintf("remove or re-register hook %s on %s", wh.ID, execID),
					})
					continue
				}
				targetAlive := true
				if wh.TargetExecution != "" {
					targetAlive = probeTargetAlive(wh.TargetExecution)
					if !targetAlive {
						addFinding(DoctorFinding{
							Code:     "wakehook_target_unreachable",
							Severity: DoctorSeverityError,
							Subject:  wh.ID,
							Detail:   fmt.Sprintf("target_execution=%s host.sock is not live", wh.TargetExecution),
							Hint:     fmt.Sprintf("start %s or remove stale wakehook %s on %s", wh.TargetExecution, wh.ID, execID),
						})
					}
				}
				if strings.TrimSpace(wh.LastDeliveryError) != "" {
					sev := DoctorSeverityWarn
					hint := fmt.Sprintf("target %s is now reachable; error will clear on next hook fire", wh.TargetExecution)
					if !targetAlive {
						sev = DoctorSeverityError
						hint = fmt.Sprintf("target %s is unreachable; restore target session", wh.TargetExecution)
					} else if wh.TargetExecution == "" {
						hint = fmt.Sprintf("inspect wakehook %s command/tmux delivery on %s", wh.ID, execID)
					}
					addFinding(DoctorFinding{
						Code:     "wakehook_delivery_error",
						Severity: sev,
						Subject:  wh.ID,
						Detail:   wh.LastDeliveryError,
						Hint:     hint,
					})
				}
			}
		}

		// 5. Audit broken symlinks under the session directory (without following dir symlinks).
		broken := findBrokenSymlinks(paths.SessionDir, maxDepth)
		for _, bs := range broken {
			sev := DoctorSeverityWarn
			if hostAlive || runnerAlive || explicitTarget {
				sev = DoctorSeverityError
			}
			addFinding(DoctorFinding{
				Code:     "broken_symlink",
				Severity: sev,
				Subject:  bs.RelPath,
				Detail:   fmt.Sprintf("target=%s err=%s", bs.Target, bs.Err),
				Hint:     fmt.Sprintf("repair or relink %s in session %s", bs.RelPath, execID),
			})
		}

		report.SessionsTotal++
		if hostAlive {
			report.ActiveSessions++
		}
		for _, f := range findings {
			if f.Severity == DoctorSeverityError {
				report.ErrorCount++
			} else {
				report.WarnCount++
			}
		}
		report.Findings = append(report.Findings, findings...)
		report.Sessions = append(report.Sessions, DoctorSessionStatus{
			Execution:        execID,
			HostSocketExists: hostSockExists,
			HostAlive:        hostAlive,
			RunnerAlive:      runnerAlive,
			RunnerPID:        runnerPID,
			WakeHookCount:    hookCount,
			BrokenSymlinks:   len(broken),
			FindingCount:     len(findings),
		})
	}

	if opts.CheckCLIs {
		cliEnv := opts.CLIEnv
		if cliEnv == nil {
			cliEnv = os.Environ()
		}
		cliRep, derr := NewRuntimeProvider(opts.RuntimeProvider).Drift(ctx, "", false, cliEnv)
		if derr != nil {
			report.ErrorCount++
			report.Findings = append(report.Findings, DoctorFinding{
				Code:      runtimeProviderErrorCode(derr),
				Severity:  DoctorSeverityError,
				Execution: "cli",
				Subject:   "runtime_provider",
				Detail:    derr.Error(),
				Hint:      "verify HALIGWARD_RUNTIME_PROVIDER or ~/.haligward/config.json providers.runtime_provider",
			})
		} else {
			report.CLIs = &cliRep
			for _, hr := range cliRep.Harnesses {
				for _, f := range hr.Findings {
					sev := DoctorSeverityWarn
					if f.Severity == CapabilityDriftError {
						sev = DoctorSeverityError
						report.ErrorCount++
					} else {
						report.WarnCount++
					}
					report.Findings = append(report.Findings, DoctorFinding{
						Code:      "cli_" + f.Code,
						Severity:  sev,
						Execution: "cli",
						Subject:   hr.System,
						Detail:    f.Detail,
						Hint:      f.Hint,
					})
				}
			}
		}
	}

	report.Healthy = report.ErrorCount == 0
	return report, nil
}

type brokenSymlink struct {
	RelPath string
	Target  string
	Err     string
}

func findBrokenSymlinks(root string, maxDepth int) []brokenSymlink {
	var out []brokenSymlink
	var walk func(dir string, depth int)
	walk = func(dir string, depth int) {
		if depth > maxDepth {
			return
		}
		entries, err := os.ReadDir(dir)
		if err != nil {
			return
		}
		for _, entry := range entries {
			full := filepath.Join(dir, entry.Name())
			mode := entry.Type()
			if mode&os.ModeSymlink != 0 {
				if _, statErr := os.Stat(full); statErr != nil {
					target, _ := os.Readlink(full)
					rel, rerr := filepath.Rel(root, full)
					if rerr != nil {
						rel = full
					}
					out = append(out, brokenSymlink{
						RelPath: filepath.ToSlash(rel),
						Target:  target,
						Err:     statErr.Error(),
					})
				}
				// Never descend through directory symlinks (avoids cycles and external trees).
				continue
			}
			if entry.IsDir() {
				walk(full, depth+1)
			}
		}
	}
	walk(root, 1)
	sort.Slice(out, func(i, j int) bool { return out[i].RelPath < out[j].RelPath })
	return out
}

// RenderDoctorReport formats a human-readable summary of a DoctorReport.
func RenderDoctorReport(report DoctorReport) string {
	var b strings.Builder
	status := "OK"
	if report.ErrorCount > 0 {
		status = "UNHEALTHY"
	} else if report.WarnCount > 0 {
		status = "WARN"
	}
	fmt.Fprintf(&b, "Sanctuary Doctor: %s (home=%s sessions=%d active=%d errors=%d warnings=%d)\n",
		status, report.HomeDir, report.SessionsTotal, report.ActiveSessions, report.ErrorCount, report.WarnCount)
	if len(report.Findings) == 0 {
		b.WriteString("No issues found.\n")
	} else {
		for _, f := range report.Findings {
			sev := strings.ToUpper(string(f.Severity))
			if f.Subject != "" {
				fmt.Fprintf(&b, "  [%s] %s (%s) %s: %s\n", sev, f.Execution, f.Code, f.Subject, f.Detail)
			} else {
				fmt.Fprintf(&b, "  [%s] %s (%s): %s\n", sev, f.Execution, f.Code, f.Detail)
			}
			if f.Hint != "" {
				fmt.Fprintf(&b, "         hint: %s\n", f.Hint)
			}
		}
	}
	if report.CLIs != nil {
		b.WriteByte('\n')
		b.WriteString(RenderCapabilityDriftReport(*report.CLIs))
	}
	return b.String()
}
