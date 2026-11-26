package main

import (
	"context"
	"encoding/json"
	"flag"
	"fmt"
	"os"
	"os/signal"
	"syscall"
	"time"

	claudedriver "github.com/relux-works/curator-runtimes/pkg/agentic/systems/claude/sessiondriver"
	codexadapter "github.com/relux-works/curator-runtimes/pkg/agentic/systems/codex/sessiondriver"
	ap "github.com/relux-works/curator-runtimes/pkg/sessiondriver"
	"github.com/relux-works/curator-runtimes/pkg/sessiondriver/fixtureadapters"
	"github.com/relux-works/curator-session-host/internal/localipc"
	"github.com/relux-works/curator-session-host/internal/runner"
	"github.com/relux-works/curator-session-host/internal/sessionhost"
)

func fail(code string, exit int) {
	fmt.Fprintln(os.Stderr, code)
	os.Exit(exit)
}

func main() {
	if len(os.Args) < 2 {
		fail("usage: swarma-session-host start|serve|status|enqueue|observe|stop|request [flags]", 2)
	}
	switch os.Args[1] {
	case "start":
		os.Exit(serve(os.Args[2:], true))
	case "serve":
		os.Exit(serve(os.Args[2:], false))
	case "status":
		cliCall(os.Args[2:], "status")
	case "observe":
		cliCall(os.Args[2:], "observe")
	case "enqueue":
		cliCall(os.Args[2:], "enqueue")
	case "stop":
		cliCall(os.Args[2:], "stop")
	case "request":
		request(os.Args[2:])
	default:
		fail("unknown_command", 2)
	}
}

func serve(args []string, withRunner bool) int {
	name := "serve"
	if withRunner {
		name = "start"
	}
	flags := flag.NewFlagSet(name, flag.ExitOnError)
	var cfg sessionhost.Config
	var socket, adapter, inputState, workspace, nativeRelease, codexPolicy, planPath, stopSignal string
	flags.StringVar(&socket, "socket", "", "absolute private host socket")
	flags.StringVar(&cfg.Socket, "runner", "", "absolute runner socket")
	flags.StringVar(&cfg.StateDir, "state", "", "absolute private state directory")
	flags.StringVar(&cfg.Execution, "execution", "", "execution identifier")
	flags.StringVar(&adapter, "adapter", "", "json-fixture, line-fixture or codex")
	flags.StringVar(&cfg.NoticeMode, "notice-mode", "", "synthetic or opt-in work-reference (Codex only)")
	flags.StringVar(&codexPolicy, "codex-policy", "", "separately admitted yolo policy; required for work-reference")
	flags.StringVar(&inputState, "input-state", "", "explicit synthetic input state; idle permits delivery")
	flags.StringVar(&cfg.Selection.Vendor, "vendor", "", "opaque selection")
	flags.StringVar(&cfg.Selection.Model, "model", "", "opaque selection")
	flags.StringVar(&cfg.Selection.Reasoning, "reasoning", "", "opaque selection")
	flags.DurationVar(&cfg.IOTimeout, "io-timeout", 2*time.Second, "explicit bounded I/O timeout")
	flags.StringVar(&nativeRelease, "native-release", "", "explicit qualified native release")
	flags.StringVar(&workspace, "workspace", "", "absolute admitted workspace for protocol adapter")
	flags.DurationVar(&cfg.PollInterval, "poll-interval", 25*time.Millisecond, "explicit protocol output poll interval")
	if withRunner {
		flags.StringVar(&planPath, "plan", "", "path to runner launch plan JSON (defaults to stdin)")
		flags.StringVar(&stopSignal, "stop-signal", "term", "owned-child stop signal: none or term")
	}
	flags.Parse(args)
	if flags.NArg() != 0 {
		fail("unexpected_arguments", 2)
	}
	if adapter == "codex" && cfg.NoticeMode == "" {
		cfg.NoticeMode = sessionhost.SyntheticNotice
	}
	if (cfg.NoticeMode != "" && cfg.NoticeMode != sessionhost.SyntheticNotice && cfg.NoticeMode != sessionhost.WorkReference) || (cfg.NoticeMode == sessionhost.WorkReference && adapter != "codex") {
		fail("unsupported_notice_mode", 2)
	}
	if (cfg.NoticeMode == sessionhost.WorkReference && codexPolicy != codexadapter.YoloPolicy) || (cfg.NoticeMode != sessionhost.WorkReference && codexPolicy != "") {
		fail("unsupported_codex_policy", 2)
	}
	switch adapter {
	case "json-fixture":
		cfg.Adapter = fixtureadapters.JSON{}
	case "line-fixture":
		cfg.Adapter = fixtureadapters.Lines{}
	case "codex":
		if inputState != "" {
			fail("synthetic_input_state_not_allowed", 2)
		}
		cfg.ProtocolName = "codex"
		cfg.ProtocolFactory = func(saved []byte) (ap.Driver, uint64, error) {
			return codexadapter.OpenDriverWithOptions(ap.Config{NativeRelease: nativeRelease, Lifecycle: ap.Create, Selection: ap.Selection{Provider: cfg.Selection.Vendor, Model: cfg.Selection.Model, Effort: cfg.Selection.Reasoning}, Workspace: workspace}, codexadapter.DriverOptions{NoticeMode: cfg.NoticeMode, PermissionPolicy: codexPolicy}, saved)
		}
	case "claude", claudedriver.DriverName:
		if inputState != "" {
			fail("synthetic_input_state_not_allowed", 2)
		}
		cfg.ProtocolName = claudedriver.DriverName
		cfg.ProtocolFactory = func(saved []byte) (ap.Driver, uint64, error) {
			return claudedriver.OpenDriver(ap.Config{NativeRelease: nativeRelease, Lifecycle: ap.Create, Selection: ap.Selection{Provider: cfg.Selection.Vendor, Model: cfg.Selection.Model, Effort: cfg.Selection.Reasoning}, Workspace: workspace}, saved)
		}
	default:
		fail("unsupported_adapter", 2)
	}
	if cfg.Adapter != nil {
		cfg.Adapter = fixtureadapters.Gated{NoticeAdapter: cfg.Adapter, State: sessionhost.InputState(inputState)}
	}
	listener, err := localipc.Listen(socket)
	if err != nil {
		fmt.Fprintln(os.Stderr, "host_control_unavailable")
		return 1
	}
	defer listener.Close()

	if withRunner {
		var plan runner.Plan
		in := os.Stdin
		if planPath != "" {
			f, err := os.Open(planPath)
			if err != nil {
				fmt.Fprintln(os.Stderr, "invalid_fixture_plan")
				return 2
			}
			defer f.Close()
			in = f
		}
		if localipc.Decode(in, &plan) != nil {
			fmt.Fprintln(os.Stderr, "invalid_fixture_plan")
			return 2
		}
		srv, err := runner.Start(runner.Config{
			Socket:     cfg.Socket,
			Execution:  cfg.Execution,
			Plan:       plan,
			IOTimeout:  cfg.IOTimeout,
			StopSignal: stopSignal,
		})
		if err != nil {
			fmt.Fprintln(os.Stderr, "fixture_runner_start_failed")
			return 1
		}
		defer srv.Close()
	}

	host, err := sessionhost.Open(cfg)
	if err != nil {
		fmt.Fprintln(os.Stderr, err.Error())
		return 1
	}
	defer host.Close()
	ctx, cancel := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer cancel()
	if err := sessionhost.ServeListener(ctx, listener, host, cfg.IOTimeout); err != nil {
		fmt.Fprintln(os.Stderr, "host_control_unavailable")
		return 1
	}
	return 0
}

func cliCall(args []string, op string) {
	flags := flag.NewFlagSet(op, flag.ExitOnError)
	var socket, id, ref string
	var offset int
	var timeout time.Duration
	flags.StringVar(&socket, "socket", "", "absolute host socket")
	flags.DurationVar(&timeout, "timeout", 5*time.Second, "explicit request deadline")
	if op == "enqueue" {
		flags.StringVar(&id, "id", "", "notice identifier")
		flags.StringVar(&ref, "ref", "", "notice reference")
	}
	if op == "observe" {
		flags.IntVar(&offset, "offset", 0, "runner output byte offset")
	}
	flags.Parse(args)
	if flags.NArg() != 0 || socket == "" || timeout <= 0 || timeout > time.Minute {
		fail("invalid_request", 2)
	}
	ctx, cancel := context.WithTimeout(context.Background(), timeout)
	defer cancel()
	req := sessionhost.Request{Op: sessionhost.ControlOperation(op), Offset: offset}
	if op == "enqueue" || op == "stop" {
		statusResp, err := sessionhost.Call(ctx, socket, sessionhost.Request{Op: "status"})
		if err != nil {
			fail(err.Error(), 1)
		}
		req.Execution = statusResp.State.Execution
		req.Epoch = statusResp.State.Epoch
		if op == "enqueue" {
			req.Notice = sessionhost.Notice{ID: id, Reference: ref}
		}
	}
	resp, err := sessionhost.Call(ctx, socket, req)
	if err != nil {
		fail(err.Error(), 1)
	}
	json.NewEncoder(os.Stdout).Encode(resp)
	if resp.Code != "ok" {
		os.Exit(1)
	}
}

func request(args []string) {
	flags := flag.NewFlagSet("request", flag.ExitOnError)
	var socket string
	var timeout time.Duration
	flags.StringVar(&socket, "socket", "", "absolute host socket")
	flags.DurationVar(&timeout, "timeout", 0, "explicit request deadline")
	flags.Parse(args)
	var req sessionhost.Request
	if flags.NArg() != 0 || timeout <= 0 || timeout > time.Minute || localipc.Decode(os.Stdin, &req) != nil {
		fail("invalid_request", 2)
	}
	ctx, cancel := context.WithTimeout(context.Background(), timeout)
	defer cancel()
	response, err := sessionhost.Call(ctx, socket, req)
	if err != nil {
		fail(err.Error(), 1)
	}
	json.NewEncoder(os.Stdout).Encode(response)
	if response.Code != "ok" {
		os.Exit(1)
	}
}
