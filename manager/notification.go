// Package manager provides the public Go session-management seam over the
// swarma-session-host core (runner + Host controller).
package manager

import (
	"context"
	"errors"
	"time"

	claudedriver "github.com/relux-works/curator-runtimes/pkg/agentic/systems/claude/sessiondriver"
	codexadapter "github.com/relux-works/curator-runtimes/pkg/agentic/systems/codex/sessiondriver"
	ap "github.com/relux-works/curator-runtimes/pkg/sessiondriver"
	"github.com/relux-works/curator-runtimes/pkg/sessiondriver/fixtureadapters"
	"github.com/relux-works/curator-session-host/internal/runner"
	host "github.com/relux-works/curator-session-host/internal/sessionhost"
)

type Selection = host.Selection
type Notice = host.Notice
type Record = host.Record
type State = host.State
type Plan = runner.Plan
type RunnerResponse = runner.Response

type Options struct {
	StateDir         string
	RunnerSocket     string
	Execution        string
	Adapter          string // "json-fixture", "line-fixture", or "codex" (default: "codex")
	InputState       string // for fixture adapters ("idle" permits delivery)
	NoticeMode       string // "synthetic" (default) or "work-reference"
	PermissionPolicy string
	Workspace        string
	NativeRelease    string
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
	if options.StateDir == "" || options.RunnerSocket == "" || options.Execution == "" || options.IOTimeout <= 0 {
		return nil, errors.New("invalid_manager_options")
	}
	adapterName := options.Adapter
	if adapterName == "" {
		adapterName = "codex"
	}
	noticeMode := options.NoticeMode
	if adapterName == "codex" && noticeMode == "" {
		noticeMode = host.SyntheticNotice
	}
	cfg := host.Config{
		StateDir:     options.StateDir,
		Socket:       options.RunnerSocket,
		Execution:    options.Execution,
		Selection:    options.Selection,
		IOTimeout:    options.IOTimeout,
		PollInterval: options.PollInterval,
		NoticeMode:   noticeMode,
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
		var err error
		srv, err = runner.Start(runner.Config{
			Socket:     options.RunnerSocket,
			Execution:  options.Execution,
			Plan:       *options.Plan,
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
