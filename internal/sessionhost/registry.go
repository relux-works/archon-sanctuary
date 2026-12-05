package sessionhost

import (
	"context"
	"encoding/json"
	"io"
	"os"
	"path/filepath"
	"sort"
	"syscall"
	"time"

	"github.com/relux-works/haligward-sanctuary/internal/goal"
	"github.com/relux-works/haligward-sanctuary/internal/runner"
)

type SessionPaths struct {
	HomeDir      string `json:"home_dir"`
	SessionDir   string `json:"session_dir"`
	StateDir     string `json:"state_dir"`
	RunnerSocket string `json:"runner_socket"`
	HostSocket   string `json:"host_socket"`
	OutputLog    string `json:"output_log"`
}

type SessionSummary struct {
	Execution          string     `json:"execution"`
	Adapter            string     `json:"adapter"`
	Mode               string     `json:"mode"`
	InteractiveBackend string     `json:"interactive_backend,omitempty"`
	TmuxSession        string     `json:"tmux_session,omitempty"`
	InputState     InputState `json:"input_state"`
	Fence          string     `json:"fence"`
	Epoch          uint64     `json:"epoch"`
	BgChildren     int        `json:"bg_children"`
	GoalStatus     string     `json:"goal_status"`
	GoalObjective  string     `json:"goal_objective,omitempty"`
	NativeSession  string     `json:"native_session,omitempty"`
	RunnerAlive    bool       `json:"runner_alive"`
	HostAlive      bool       `json:"host_alive"`
	RunnerPID      int        `json:"runner_pid,omitempty"`
	UnstuckCount   int        `json:"unstuck_count"`
	Frozen         bool       `json:"frozen,omitempty"`
	FreezeReason   string     `json:"freeze_reason,omitempty"`
}

const DefaultSharedRunDir = "/opt/haligward/run"

// SharedRunSocketPath returns the canonical cross-UID socket path
// (/opt/haligward/run/<execution>/host.sock) for execution.
func SharedRunSocketPath(execution string) string {
	if execution == "" {
		return ""
	}
	return filepath.Join(DefaultSharedRunDir, execution, "host.sock")
}

// ResolveExistingHostSocket returns the local session host.sock if present, or
// falls back to /opt/haligward/run/<execution>/host.sock when present on disk.
func ResolveExistingHostSocket(homeDir, execution string) string {
	paths := ResolveSessionPaths(homeDir, execution, "", "", "")
	if _, err := os.Stat(paths.HostSocket); err == nil {
		return paths.HostSocket
	}
	if shared := SharedRunSocketPath(execution); shared != "" {
		if _, err := os.Stat(shared); err == nil {
			return shared
		}
	}
	return paths.HostSocket
}

// DefaultHomeDir resolves the sanctuary home. Explicit environment overrides
// win; otherwise an existing ~/.haligward/sanctuary, then an existing
// ~/.archon/sanctuary (so live sessions stay reachable), then a fresh
// ~/.haligward/sanctuary.
func DefaultHomeDir() string {
	if env := FirstEnv("HALIGWARD_SANCTUARY_HOME", "ARCHON_SANCTUARY_HOME", "CURATOR_SESSION_HOST_HOME"); env != "" {
		return env
	}
	home, err := os.UserHomeDir()
	if err != nil || home == "" {
		return filepath.Join(os.TempDir(), "haligward-sanctuary")
	}
	haligwardDir := filepath.Join(home, ".haligward", "sanctuary")
	if _, err := os.Stat(haligwardDir); err == nil {
		return haligwardDir
	}
	archonDir := filepath.Join(home, ".archon", "sanctuary")
	if _, err := os.Stat(archonDir); err == nil {
		return archonDir
	}
	curatorDir := filepath.Join(home, ".curator", "session-host")
	if _, err := os.Stat(curatorDir); err == nil {
		return curatorDir
	}
	return haligwardDir
}

// ResolveSessionPaths computes canonical default paths under <home>/sessions/<execution>/
// when explicit stateDir, runnerSocket, or hostSocket flags are omitted.
func ResolveSessionPaths(homeDir, execution, stateDir, runnerSocket, hostSocket string) SessionPaths {
	if homeDir == "" {
		homeDir = DefaultHomeDir()
	}
	if execution == "" {
		execution = "default"
	}
	sessDir := filepath.Join(homeDir, "sessions", execution)
	if stateDir == "" {
		stateDir = sessDir
	}
	if runnerSocket == "" {
		runnerSocket = filepath.Join(sessDir, "runner.sock")
	}
	if hostSocket == "" {
		hostSocket = filepath.Join(sessDir, "host.sock")
	}
	return SessionPaths{
		HomeDir:      homeDir,
		SessionDir:   sessDir,
		StateDir:     stateDir,
		RunnerSocket: runnerSocket,
		HostSocket:   hostSocket,
		OutputLog:    filepath.Join(sessDir, "output.log"),
	}
}

// ListSessions scans <home>/sessions/*/state.json and queries live host/runner/process status.
func ListSessions(homeDir string) ([]SessionSummary, error) {
	if homeDir == "" {
		homeDir = DefaultHomeDir()
	}
	sessionsRoot := filepath.Join(homeDir, "sessions")
	entries, err := os.ReadDir(sessionsRoot)
	if err != nil {
		if os.IsNotExist(err) {
			return nil, nil
		}
		return nil, err
	}
	var out []SessionSummary
	for _, entry := range entries {
		if !entry.IsDir() {
			continue
		}
		execID := entry.Name()
		paths := ResolveSessionPaths(homeDir, execID, "", "", "")
		statePath := filepath.Join(paths.StateDir, "state.json")
		stateFile, err := os.Open(statePath)
		if err != nil {
			continue
		}
		var stateMtime time.Time
		var hasMtime bool
		var stateUID *uint32
		if fi, serr := stateFile.Stat(); serr == nil {
			stateMtime = fi.ModTime()
			hasMtime = true
			if stSys, ok := fi.Sys().(*syscall.Stat_t); ok {
				u := stSys.Uid
				stateUID = &u
			}
		}
		stateRaw, err := io.ReadAll(io.LimitReader(stateFile, 1024*1024))
		_ = stateFile.Close()
		if err != nil {
			continue
		}
		var st State
		if json.Unmarshal(stateRaw, &st) != nil {
			continue
		}
		hostAlive := false
		ctx, cancel := context.WithTimeout(context.Background(), 200*time.Millisecond)
		if resp, err := Call(ctx, paths.HostSocket, Request{Op: "status"}); err == nil && resp.Code == "ok" {
			st = resp.State
			hostAlive = true
		}
		cancel()

		runnerAlive := false
		runnerPID := 0
		rctx, rcancel := context.WithTimeout(context.Background(), 200*time.Millisecond)
		if rc, err := runner.Dial(rctx, paths.RunnerSocket); err == nil {
			if rstat, err := rc.Call(rctx, runner.Request{Op: "status", Execution: st.Execution}); err == nil && rstat.Code == "ok" {
				runnerAlive = !rstat.Exited
				runnerPID = rstat.PID
			}
			rc.Close()
		}
		rcancel()

		if st.Mode == ModeInteractive && st.RunnerPID > 0 {
			runnerPID = st.RunnerPID
			alive, unv := runnerProcessLiveness(runnerPID, st.RunnerStartedAt, stateUID, stateMtime, hasMtime, hostAlive)
			runnerAlive = alive || (unv != "" && hostAlive)
		} else if runnerPID == 0 && st.RunnerPID > 0 {
			runnerPID = st.RunnerPID
			alive, unv := runnerProcessLiveness(runnerPID, st.RunnerStartedAt, stateUID, stateMtime, hasMtime, hostAlive)
			runnerAlive = alive || (unv != "" && hostAlive)
		}

		mode := st.Mode
		if mode == "" {
			mode = ModeHeadless
		}
		nativeSess := st.NativeSession
		if nativeSess == "" && st.Protocol != nil {
			nativeSess = st.Protocol.View.NativeSession
		}
		bgCount := st.BackgroundWork
		if runnerPID > 0 {
			bgCount = goal.CountDescendantProcesses(runnerPID)
		}
		goalState := goal.StatusInactive
		goalObj := ""
		if st.Goal != nil && st.Goal.State != "" {
			goalState = st.Goal.State
			goalObj = st.Goal.Spec.Objective
		}
		frozen := st.Frozen
		freezeReason := st.FreezeReason
		fence := st.Fence
		if !frozen {
			if raw, err := os.ReadFile(filepath.Join(paths.StateDir, "frozen-fallback.json")); err == nil {
				var fb FallbackFreezeRecord
				if json.Unmarshal(raw, &fb) == nil {
					frozen = true
					freezeReason = fb.Reason
					fence = "held"
				}
			}
		}
		iback := st.InteractiveBackend
		if iback == "" && st.Features != nil && st.Features.InteractiveBackend != "" {
			iback = st.Features.InteractiveBackend
		}
		if iback == "" {
			if st.TmuxSession != "" {
				iback = BackendTmux
			} else {
				iback = BackendNative
			}
		}
		out = append(out, SessionSummary{
			Execution:          st.Execution,
			Adapter:            st.Adapter,
			Mode:               mode,
			InteractiveBackend: iback,
			TmuxSession:        st.TmuxSession,
			InputState:    st.InputState,
			Fence:         fence,
			Epoch:         st.Epoch,
			BgChildren:    bgCount,
			GoalStatus:    goalState,
			GoalObjective: goalObj,
			NativeSession: nativeSess,
			RunnerAlive:   runnerAlive,
			HostAlive:     hostAlive,
			RunnerPID:     runnerPID,
			UnstuckCount:  len(st.UnstuckEvents),
			Frozen:        frozen,
			FreezeReason:  freezeReason,
		})
	}
	sort.Slice(out, func(i, j int) bool { return out[i].Execution < out[j].Execution })
	return out, nil
}
