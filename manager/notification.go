// Package manager provides the public Go session-management seam over the
// curator-session-host core (runner + Host controller).
package manager

import (
	"context"
	"errors"
	"slices"
	"time"

	claudedriver "github.com/relux-works/haligward-pantheon/pkg/agentic/systems/claude/sessiondriver"
	codexadapter "github.com/relux-works/haligward-pantheon/pkg/agentic/systems/codex/sessiondriver"
	ap "github.com/relux-works/haligward-pantheon/pkg/sessiondriver"
	"github.com/relux-works/haligward-pantheon/pkg/sessiondriver/fixtureadapters"
	"github.com/relux-works/haligward-sanctuary/internal/goal"
	"github.com/relux-works/haligward-sanctuary/internal/runner"
	host "github.com/relux-works/haligward-sanctuary/internal/sessionhost"
)

type Selection = host.Selection
type Notice = host.Notice
type Record = host.Record
type State = host.State
type Features = host.Features
type UnstuckEvent = host.UnstuckEvent
type SessionSummary = host.SessionSummary
type GoalSpec = goal.Spec
type GoalStep = goal.GoalStep
type GoalStatus = goal.Status
type Plan = runner.Plan
type RunnerResponse = runner.Response

type Options struct {
	HomeDir          string
	StateDir         string
	RunnerSocket     string
	Execution        string
	Adapter          string // "json-fixture", "line-fixture", "codex", or "claude" (default: "codex")
	InputState       string // for fixture adapters ("idle" permits delivery)
	NoticeMode       string // "synthetic" (default) or "work-reference"
	PermissionPolicy string
	Workspace        string
	NativeRelease    string
	Mode             string // "headless" (default) or "interactive"
	AccessMode       string // "locked", "local" (default), or "remote"
	Features         *Features
	SelfToken        string
	TmuxSession      string
	UnstuckRulesPath string
	Tmux             host.TmuxDriver
	Selection        Selection
	IOTimeout        time.Duration
	PollInterval     time.Duration
	StopSignal       string
	Plan             *Plan // Optional: if non-nil, Open starts an in-process runner.Server first
}

type Manager struct {
	host   *host.Host
	runner *runner.Server
}

// Open starts or attaches a Host controller to a runner endpoint.
// When Options.Plan is provided, Open also starts the owned runner.Server.
func Open(ctx context.Context, options Options) (*Manager, error) {
	if ctx == nil || ctx.Err() != nil {
		return nil, errors.New("context_invalid")
	}
	if options.Execution == "" || options.IOTimeout <= 0 {
		return nil, errors.New("invalid_manager_options")
	}
	if options.StateDir == "" || options.RunnerSocket == "" {
		paths := host.ResolveSessionPaths(options.HomeDir, options.Execution, options.StateDir, options.RunnerSocket, "")
		options.StateDir = paths.StateDir
		options.RunnerSocket = paths.RunnerSocket
	}
	adapterName := options.Adapter
	if adapterName == "" {
		adapterName = "codex"
	}
	noticeMode := options.NoticeMode
	if adapterName == "codex" && noticeMode == "" {
		noticeMode = host.SyntheticNotice
	}
	selfTok := options.SelfToken
	if selfTok == "" {
		selfTok = host.GenerateSelfToken()
	}
	cfg := host.Config{
		StateDir:         options.StateDir,
		Socket:           options.RunnerSocket,
		Execution:        options.Execution,
		Workspace:        options.Workspace,
		Mode:             options.Mode,
		AccessMode:       options.AccessMode,
		Features:         options.Features,
		SelfToken:        selfTok,
		TmuxSession:      options.TmuxSession,
		UnstuckRulesPath: options.UnstuckRulesPath,
		Tmux:             options.Tmux,
		Selection:        options.Selection,
		IOTimeout:        options.IOTimeout,
		PollInterval:     options.PollInterval,
		NoticeMode:       noticeMode,
	}
	switch adapterName {
	case "json-fixture":
		inState := host.InputState(options.InputState)
		cfg.Adapter = fixtureadapters.Gated{NoticeAdapter: fixtureadapters.JSON{}, State: inState}
	case "line-fixture":
		inState := host.InputState(options.InputState)
		cfg.Adapter = fixtureadapters.Gated{NoticeAdapter: fixtureadapters.Lines{}, State: inState}
	case "codex":
		cfg.ProtocolName = "codex"
		cfg.ProtocolFactory = func(saved []byte) (ap.Driver, uint64, error) {
			return codexadapter.OpenDriverWithOptions(
				ap.Config{
					NativeRelease: options.NativeRelease,
					Lifecycle:     ap.Create,
					Selection: ap.Selection{
						Provider: options.Selection.Vendor,
						Model:    options.Selection.Model,
						Effort:   options.Selection.Reasoning,
					},
					Workspace: options.Workspace,
				},
				codexadapter.DriverOptions{
					NoticeMode:       noticeMode,
					PermissionPolicy: options.PermissionPolicy,
				},
				saved,
			)
		}
	case "claude", claudedriver.DriverName:
		cfg.ProtocolName = claudedriver.DriverName
		cfg.ProtocolFactory = func(saved []byte) (ap.Driver, uint64, error) {
			return claudedriver.OpenDriver(
				ap.Config{
					NativeRelease: options.NativeRelease,
					Lifecycle:     ap.Create,
					Selection: ap.Selection{
						Provider: options.Selection.Vendor,
						Model:    options.Selection.Model,
						Effort:   options.Selection.Reasoning,
					},
					Workspace: options.Workspace,
				},
				saved,
			)
		}
	default:
		return nil, errors.New("unsupported_adapter")
	}

	var srv *runner.Server
	if options.Plan != nil {
		stopSig := options.StopSignal
		if stopSig == "" {
			stopSig = "none"
		}
		plan := *options.Plan
		plan.Env = append(slices.Clone(plan.Env),
			host.SelfTokenEnv+"="+selfTok,
			host.ExecutionEnv+"="+options.Execution,
			host.ArchonSelfTokenEnv+"="+selfTok,
			host.ArchonExecutionEnv+"="+options.Execution,
			host.LegacySelfTokenEnv+"="+selfTok,
			host.LegacyExecutionEnv+"="+options.Execution,
		)
		var err error
		srv, err = runner.Start(runner.Config{
			Socket:     options.RunnerSocket,
			Execution:  options.Execution,
			Plan:       plan,
			IOTimeout:  options.IOTimeout,
			StopSignal: stopSig,
		})
		if err != nil {
			return nil, err
		}
	}

	h, err := host.Open(cfg)
	if err != nil {
		if srv != nil {
			_ = srv.Close()
		}
		return nil, err
	}
	return &Manager{host: h, runner: srv}, nil
}

func (m *Manager) Snapshot(ctx context.Context) (State, error) {
	if m == nil || m.host == nil || ctx == nil || ctx.Err() != nil {
		return State{}, errors.New("manager_unavailable")
	}
	return m.host.Snapshot(), nil
}

func (m *Manager) Enqueue(ctx context.Context, notice Notice) (Record, error) {
	if m == nil || m.host == nil || ctx == nil || ctx.Err() != nil {
		return Record{}, errors.New("manager_unavailable")
	}
	return m.host.Enqueue(notice)
}

func (m *Manager) SwitchMode(ctx context.Context, targetMode string) (State, error) {
	if m == nil || m.host == nil || ctx == nil || ctx.Err() != nil {
		return State{}, errors.New("manager_unavailable")
	}
	return m.host.SwitchMode(ctx, targetMode)
}

func (m *Manager) SetGoal(ctx context.Context, spec GoalSpec) (GoalStatus, error) {
	if m == nil || m.host == nil || ctx == nil || ctx.Err() != nil {
		return GoalStatus{}, errors.New("manager_unavailable")
	}
	return m.host.SetGoal(spec)
}

func (m *Manager) SetGoalWithAuth(ctx context.Context, spec GoalSpec, selfToken string) (GoalStatus, error) {
	if m == nil || m.host == nil || ctx == nil || ctx.Err() != nil {
		return GoalStatus{}, errors.New("manager_unavailable")
	}
	return m.host.SetGoalWithAuth(spec, m.host.VerifySelfToken(selfToken))
}

func (m *Manager) ClearGoal(ctx context.Context) (GoalStatus, error) {
	if m == nil || m.host == nil || ctx == nil || ctx.Err() != nil {
		return GoalStatus{}, errors.New("manager_unavailable")
	}
	return m.host.ClearGoal()
}

func (m *Manager) AdvanceGoal(ctx context.Context, selfToken string) (GoalStatus, error) {
	if m == nil || m.host == nil || ctx == nil || ctx.Err() != nil {
		return GoalStatus{}, errors.New("manager_unavailable")
	}
	return m.host.AdvanceGoalWithAuth(ctx, m.host.VerifySelfToken(selfToken))
}

func (m *Manager) StepGoal(ctx context.Context) (bool, GoalStatus, error) {
	if m == nil || m.host == nil || ctx == nil || ctx.Err() != nil {
		return false, GoalStatus{}, errors.New("manager_unavailable")
	}
	return m.host.StepGoal(ctx)
}

func (m *Manager) SelfToken() string {
	if m == nil || m.host == nil {
		return ""
	}
	return m.host.SelfToken()
}

func (m *Manager) Observe(ctx context.Context, offset int) (RunnerResponse, error) {
	if m == nil || m.host == nil || ctx == nil || ctx.Err() != nil {
		return RunnerResponse{}, errors.New("manager_unavailable")
	}
	return m.host.Observe(ctx, offset)
}

func (m *Manager) Stop(ctx context.Context) (RunnerResponse, error) {
	if m == nil || m.host == nil || ctx == nil || ctx.Err() != nil {
		return RunnerResponse{}, errors.New("manager_unavailable")
	}
	return m.host.Stop(ctx)
}

// Close releases the Host controller without killing an externally owned runner.
func (m *Manager) Close(ctx context.Context) error {
	if m == nil || m.host == nil || ctx == nil {
		return errors.New("manager_unavailable")
	}
	return m.host.Close()
}
