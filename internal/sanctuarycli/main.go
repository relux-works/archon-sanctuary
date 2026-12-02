// Package sanctuarycli implements the haligward-sanctuary command line. Every
// compatibility binary name calls Main directly.
package sanctuarycli

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"net"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"slices"
	"strings"
	"syscall"
	"time"

	claudedriver "github.com/relux-works/haligward-pantheon/pkg/agentic/systems/claude/sessiondriver"
	codexadapter "github.com/relux-works/haligward-pantheon/pkg/agentic/systems/codex/sessiondriver"
	ap "github.com/relux-works/haligward-pantheon/pkg/sessiondriver"
	"github.com/relux-works/haligward-pantheon/pkg/sessiondriver/fixtureadapters"
	"github.com/relux-works/haligward-sanctuary/internal/localipc"
	"github.com/relux-works/haligward-sanctuary/internal/runner"
	"github.com/relux-works/haligward-sanctuary/internal/sessionhost"
)

func fail(code string, exit int) {
	fmt.Fprintln(os.Stderr, code)
	os.Exit(exit)
}

// ensureIsolatedAgyAppData provisions a per-session ANTIGRAVITY_APP_DATA_DIR
// under <stateDir>/agy-app-data (linking oauth token, builtin, and bin from the
// base antigravity environment) so concurrent Neon (agy) sessions never collide
// on a shared app-data lock.
func ensureIsolatedAgyAppData(stateDir string, env []string) []string {
	if stateDir == "" {
		return env
	}
	for _, kv := range env {
		if strings.HasPrefix(kv, "ANTIGRAVITY_APP_DATA_DIR=") {
			return env
		}
	}
	isolatedDir := stateDir + "/agy-app-data"
	if err := os.MkdirAll(isolatedDir, 0700); err != nil {
		return env
	}
	home, _ := os.UserHomeDir()
	if home != "" {
		_ = os.Symlink(home+"/.gemini/antigravity-cli/antigravity-oauth-token", isolatedDir+"/antigravity-oauth-token")
		var baseEnv string
		for _, root := range []string{".haligward", ".archon", ".curator"} {
			baseEnv = home + "/" + root + "/environments/tech-lead/antigravity/antigravity-cli"
			if _, err := os.Stat(baseEnv); err == nil {
				break
			}
		}
		if _, err := os.Stat(baseEnv); err == nil {
			_ = os.Symlink(baseEnv+"/builtin", isolatedDir+"/builtin")
			_ = os.Symlink(baseEnv+"/bin", isolatedDir+"/bin")
			if b, err := os.ReadFile(baseEnv + "/settings.json"); err == nil {
				_ = os.WriteFile(isolatedDir+"/settings.json", b, 0600)
			}
			if b, err := os.ReadFile(baseEnv + "/installation_id"); err == nil {
				_ = os.WriteFile(isolatedDir+"/installation_id", b, 0644)
			}
		}
	}
	return append(slices.Clone(env), "ANTIGRAVITY_APP_DATA_DIR="+isolatedDir)
}

func runNopRunner() int {
	_, _ = os.Stdout.WriteString("{\"kind\":\"ready\"}\n")
	reader := bufio.NewReaderSize(os.Stdin, localipc.MaxFrame)
	for {
		line, err := reader.ReadSlice('\n')
		if errors.Is(err, io.EOF) && len(line) == 0 {
			return 0
		}
		if err != nil && !errors.Is(err, io.EOF) {
			return 0
		}
		line = bytes.TrimSuffix(bytes.TrimSuffix(line, []byte{'\n'}), []byte{'\r'})
		if len(line) > 0 {
			var env fixtureadapters.Envelope
			if fixtureadapters.DecodeLine(bytes.NewReader(line), &env) == nil && env.Kind == "notice" {
				env.Kind = "applied"
				_ = fixtureadapters.WriteLine(os.Stdout, env)
			}
		}
		if errors.Is(err, io.EOF) {
			return 0
		}
	}
}

func splitCommandArgs(s string) ([]string, error) {
	var out []string
	var cur strings.Builder
	var quote rune
	escaped := false
	inTok := false
	for _, r := range s {
		if escaped {
			cur.WriteRune(r)
			escaped = false
			inTok = true
			continue
		}
		if r == '\\' && quote != '\'' {
			escaped = true
			inTok = true
			continue
		}
		if quote != 0 {
			if r == quote {
				quote = 0
			} else {
				cur.WriteRune(r)
			}
			inTok = true
			continue
		}
		if r == '\'' || r == '"' {
			quote = r
			inTok = true
			continue
		}
		if r == ' ' || r == '\t' || r == '\n' {
			if inTok {
				out = append(out, cur.String())
				cur.Reset()
				inTok = false
			}
			continue
		}
		cur.WriteRune(r)
		inTok = true
	}
	if escaped || quote != 0 {
		return nil, errors.New("invalid_command_quoting")
	}
	if inTok {
		out = append(out, cur.String())
	}
	return out, nil
}

// Main runs the CLI against os.Args and exits the process on failure.
func Main() {
	if len(os.Args) < 2 {
		fail("usage: haligward-sanctuary start|serve|list|doctor|guide|status|inspect|features|wait|enqueue|send|observe|stop|request|rules|goal|hooks|reminders|model|freeze|unfreeze|switch-mode|attach [flags]", 2)
	}
	switch os.Args[1] {
	case "__nop-runner":
		os.Exit(runNopRunner())
	case "start":
		os.Exit(serve(os.Args[2:], true))
	case "serve":
		os.Exit(serve(os.Args[2:], false))
	case "up":
		upCmd(os.Args[2:])
	case "list":
		listCmd(os.Args[2:])
	case "doctor":
		doctorCmd(os.Args[2:])
	case "guide":
		guideCmd(os.Args[2:])
	case "status":
		cliCall(os.Args[2:], "status")
	case "inspect":
		inspectCmd(os.Args[2:])
	case "features":
		featuresCmd(os.Args[2:])
	case "wait":
		waitCmd(os.Args[2:])
	case "observe":
		cliCall(os.Args[2:], "observe")
	case "enqueue", "send":
		cliCall(os.Args[2:], "enqueue")
	case "stop":
		cliCall(os.Args[2:], "stop")
	case "request":
		request(os.Args[2:])
	case "rules":
		rulesCmd(os.Args[2:])
	case "goal":
		goalCmd(os.Args[2:])
	case "hooks":
		hooksCmd(os.Args[2:])
	case "reminders":
		remindersCmd(os.Args[2:])
	case "model":
		modelCmd(os.Args[2:])
	case "freeze":
		freezeCmd(os.Args[2:], true)
	case "unfreeze":
		freezeCmd(os.Args[2:], false)
	case "switch-mode":
		switchModeCmd(os.Args[2:])
	case "attach":
		attachCmd(os.Args[2:])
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
	var homeDir, socket, socketGroup, socketModeStr, adapter, inputState, workspace, nativeRelease, codexPolicy, planPath, stopSignal, listenAddr, supervisor, supervisorSocket, interactiveBackend, interactiveCmd, scrollMode, detachKey string
	var runnerPID, scrollbackLines int
	var autoSupHook, detach, fresh bool
	defaultSupervisor := executionFromEnv()
	flags.StringVar(&homeDir, "home", "", "sanctuary home directory (defaults to ~/.haligward/sanctuary, or an existing ~/.archon/sanctuary)")
	flags.StringVar(&socket, "socket", "", "absolute private host socket")
	flags.StringVar(&socketGroup, "socket-group", "", "optional POSIX group name for opt-in cross-UID 0660 host.sock (e.g. haligward-ipc; default empty keeps 0600 same-UID)")
	flags.StringVar(&socketModeStr, "socket-mode", "", "optional octal Unix socket mode: 0600 (default) or 0660 (requires --socket-group)")
	flags.StringVar(&cfg.Socket, "runner", "", "absolute runner socket")
	flags.StringVar(&cfg.StateDir, "state", "", "absolute private state directory")
	flags.StringVar(&cfg.Execution, "execution", "", "execution identifier")
	flags.StringVar(&cfg.Execution, "session", "", "alias for --execution")
	flags.StringVar(&supervisor, "supervisor", defaultSupervisor, "parent supervisor execution ID for auto-attached repeatable WakeHook (defaults to caller HALIGWARD_SESSION_EXECUTION)")
	flags.StringVar(&supervisorSocket, "supervisor-socket", "", "optional absolute supervisor host.sock path for cross-UID auto-attached WakeHook")
	flags.BoolVar(&autoSupHook, "auto-supervisor-hook", true, "automatically attach repeatable supervisor WakeHook on startup when --supervisor / parent HALIGWARD_SESSION_EXECUTION is present")
	flags.BoolVar(&detach, "detach", false, "detach session-host into a background setsid daemon and wait until host.sock is ready")
	flags.BoolVar(&fresh, "fresh", false, "remove stale state.json/host.lock/sockets in session directory before starting")
	flags.StringVar(&adapter, "adapter", "", "json-fixture, line-fixture, claude or codex")
	flags.StringVar(&cfg.Mode, "mode", "", "headless or interactive")
	flags.StringVar(&interactiveBackend, "interactive-backend", "", "interactive backend override: tmux or native (defaults to global feature toggle)")
	flags.IntVar(&scrollbackLines, "scrollback-lines", 0, "native PTY scrollback line buffer override (default 50000 via features)")
	flags.StringVar(&scrollMode, "scroll-mode", "", "native PTY attach scroll mode override: native or passthrough")
	flags.StringVar(&detachKey, "detach-key", "", "native PTY detach chord override (e.g. 'ctrl-] d', 'ctrl-b d', 'ctrl-p ctrl-q', or 'none')")
	flags.StringVar(&interactiveCmd, "cmd", "", "interactive command line to run in native PTY mode (e.g. 'agy' or 'zsh')")
	flags.StringVar(&cfg.TmuxSession, "tmux-session", "", "managed tmux session name for interactive mode")
	flags.IntVar(&runnerPID, "runner-pid", 0, "existing process PID to supervise in interactive mode")
	flags.StringVar(&cfg.AccessMode, "access", "", "locked, local or remote")
	flags.StringVar(&listenAddr, "listen", "", "TLS 1.3 listen address when --access remote")
	flags.StringVar(&cfg.UnstuckRulesPath, "unstuck-config", "", "hot-reloadable unstuck rules path")
	flags.StringVar(&cfg.NoticeMode, "notice-mode", "", "synthetic or opt-in work-reference (Codex only)")
	flags.StringVar(&codexPolicy, "codex-policy", "", "separately admitted yolo policy; required for work-reference")
	flags.StringVar(&inputState, "input-state", "", "explicit synthetic input state; idle permits delivery")
	flags.StringVar(&cfg.Selection.Vendor, "vendor", "default", "opaque selection")
	flags.StringVar(&cfg.Selection.Model, "model", "default", "opaque selection")
	flags.StringVar(&cfg.Selection.Reasoning, "reasoning", "default", "opaque selection")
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
	if !withRunner && cfg.Execution == "" && socket == "" && cfg.StateDir == "" {
		return superviseDaemon(homeDir, cfg.AccessMode, listenAddr, cfg.UnstuckRulesPath)
	}
	globalCfg, gerr := sessionhost.LoadGlobalConfig(homeDir)
	if gerr != nil {
		fail(gerr.Error(), 2)
	}
	if interactiveBackend == "" && strings.TrimSpace(cfg.TmuxSession) != "" {
		interactiveBackend = sessionhost.BackendTmux
	}
	resolvedBackend, berr := sessionhost.ResolveInteractiveBackend(interactiveBackend, "", globalCfg.Features.InteractiveBackend)
	if berr != nil {
		fail(berr.Error(), 2)
	}
	cfg.InteractiveBackend = resolvedBackend
	resolvedScrollback, sberr := sessionhost.ResolveInteractiveScrollbackLines(scrollbackLines, 0, globalCfg.Features.InteractiveScrollbackLines)
	if sberr != nil {
		fail(sberr.Error(), 2)
	}
	if cfg.Mode == sessionhost.ModeInteractive || scrollbackLines != 0 {
		cfg.InteractiveScrollbackLines = resolvedScrollback
	}
	if strings.TrimSpace(scrollMode) != "" {
		normSM, smerr := sessionhost.ValidInteractiveScrollMode(scrollMode)
		if smerr != nil {
			fail(smerr.Error(), 2)
		}
		cfg.InteractiveScrollMode = normSM
	}
	if strings.TrimSpace(detachKey) != "" {
		normDK, dkerr := sessionhost.ValidInteractiveDetachKey(detachKey)
		if dkerr != nil {
			fail(dkerr.Error(), 2)
		}
		cfg.InteractiveDetachKey = normDK
	}
	if cfg.Mode == sessionhost.ModeInteractive && resolvedBackend == sessionhost.BackendNative && interactiveCmd != "" {
		if adapter == "" {
			adapter = "json-fixture"
		}
		if inputState == "" {
			inputState = string(sessionhost.InputIdle)
		}
	}
	if workspace == "" {
		if cwd, err := os.Getwd(); err == nil {
			workspace = cwd
		}
	}
	socketMode, smodeErr := localipc.ParseSocketMode(socketModeStr)
	if smodeErr != nil {
		fail(smodeErr.Error(), 2)
	}
	socketGroup = strings.TrimSpace(socketGroup)
	if socketMode == 0o660 && socketGroup == "" {
		fail("socket_group_required", 2)
	}
	if cfg.Execution != "" && (socket == "" || cfg.Socket == "" || cfg.StateDir == "") {
		paths := sessionhost.ResolveSessionPaths(homeDir, cfg.Execution, cfg.StateDir, cfg.Socket, socket)
		_ = os.MkdirAll(paths.SessionDir, 0700)
		socket = paths.HostSocket
		cfg.Socket = paths.RunnerSocket
		cfg.StateDir = paths.StateDir
	}
	if socket != "" && socketGroup != "" {
		if _, derr := localipc.EnsureGroupSocketDir(filepath.Dir(socket), socketGroup); derr != nil {
			fail(derr.Error(), 1)
		}
	}
	if fresh {
		if cfg.StateDir != "" {
			for _, f := range []string{"state.json", "host.lock", "host.sock", "runner.sock"} {
				_ = os.Remove(filepath.Join(cfg.StateDir, f))
			}
		}
		if socket != "" {
			if info, err := os.Lstat(socket); err == nil && info.Mode()&os.ModeSocket != 0 {
				_ = os.Remove(socket)
			}
		}
	}
	if detach && sessionhost.FirstEnv("HALIGWARD_SANCTUARY_DETACHED", "ARCHON_SANCTUARY_DETACHED") != "1" {
		exe, err := os.Executable()
		if err != nil {
			fail("executable_lookup_failed", 1)
		}
		logPath := os.DevNull
		if cfg.StateDir != "" {
			logPath = filepath.Join(cfg.StateDir, "host.log")
		}
		logFile, err := os.OpenFile(logPath, os.O_CREATE|os.O_WRONLY|os.O_APPEND, 0600)
		if err != nil {
			fail("host_log_open_failed", 1)
		}
		devNull, _ := os.Open(os.DevNull)
		cmd := exec.Command(exe, append([]string{name}, args...)...)
		cmd.Env = append(os.Environ(), "HALIGWARD_SANCTUARY_DETACHED=1")
		cmd.Stdin = devNull
		cmd.Stdout = logFile
		cmd.Stderr = logFile
		cmd.SysProcAttr = &syscall.SysProcAttr{Setsid: true}
		if err := cmd.Start(); err != nil {
			_ = logFile.Close()
			if devNull != nil {
				_ = devNull.Close()
			}
			fail("detach_start_failed", 1)
		}
		_ = logFile.Close()
		if devNull != nil {
			_ = devNull.Close()
		}
		pid := cmd.Process.Pid
		_ = cmd.Process.Release()
		if socket != "" {
			deadline := time.Now().Add(3 * time.Second)
			for time.Now().Before(deadline) {
				cctx, ccancel := context.WithTimeout(context.Background(), 200*time.Millisecond)
				resp, cerr := sessionhost.Call(cctx, socket, sessionhost.Request{Op: "status"})
				ccancel()
				if cerr == nil && resp.Code == "ok" {
					break
				}
				time.Sleep(50 * time.Millisecond)
			}
		}
		_ = json.NewEncoder(os.Stdout).Encode(map[string]any{"code": "ok", "execution": cfg.Execution, "host_pid": pid, "detached": true, "interactive_backend": resolvedBackend, "socket": socket})
		return 0
	}
	cfg.Workspace = workspace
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
	listener, listenACL, err := localipc.ListenWithOptions(socket, localipc.ListenOptions{
		SocketGroup: socketGroup,
		SocketMode:  socketMode,
	})
	if err != nil {
		fmt.Fprintln(os.Stderr, "host_control_unavailable: "+err.Error())
		return 1
	}
	defer listener.Close()

	cfg.SelfToken = sessionhost.GenerateSelfToken()
	var nativeStartCmd []string
	var nativeStartEnv []string
	if withRunner {
		var plan runner.Plan
		useNopRunner := false
		if cfg.Mode == sessionhost.ModeInteractive && resolvedBackend == sessionhost.BackendNative && interactiveCmd != "" && planPath == "" {
			argv, serr := splitCommandArgs(interactiveCmd)
			if serr != nil || len(argv) == 0 {
				fmt.Fprintln(os.Stderr, "invalid_interactive_command")
				return 2
			}
			nativeStartCmd = argv
			nativeStartEnv = os.Environ()
			useNopRunner = true
		} else {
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
			if cfg.Mode == sessionhost.ModeInteractive && resolvedBackend == sessionhost.BackendNative {
				if interactiveCmd != "" {
					argv, serr := splitCommandArgs(interactiveCmd)
					if serr != nil || len(argv) == 0 {
						fmt.Fprintln(os.Stderr, "invalid_interactive_command")
						return 2
					}
					nativeStartCmd = argv
					nativeStartEnv = plan.Env
				} else if cfg.TmuxSession == "" && runnerPID == 0 {
					nativeStartCmd = append([]string{plan.Binary}, plan.Args...)
					nativeStartEnv = plan.Env
					useNopRunner = true
				}
			}
		}
		if useNopRunner {
			exe, err := os.Executable()
			if err != nil {
				fmt.Fprintln(os.Stderr, "executable_lookup_failed")
				return 1
			}
			cwd := workspace
			if !filepath.IsAbs(cwd) {
				cwd = "/"
			}
			plan = runner.Plan{
				Binary: exe,
				Args:   []string{"__nop-runner"},
				Cwd:    cwd,
				Env:    []string{},
			}
		}
		plan.Env = ensureIsolatedAgyAppData(cfg.StateDir, plan.Env)
		plan.Env = append(slices.Clone(plan.Env), sessionEnv(cfg.Execution, cfg.SelfToken)...)
		if len(nativeStartCmd) > 0 {
			if nativeStartEnv == nil {
				nativeStartEnv = os.Environ()
			}
			nativeStartEnv = ensureIsolatedAgyAppData(cfg.StateDir, nativeStartEnv)
			nativeStartEnv = append(slices.Clone(nativeStartEnv), sessionEnv(cfg.Execution, cfg.SelfToken)...)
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
	if len(nativeStartCmd) > 0 {
		sctx, scancel := context.WithTimeout(context.Background(), cfg.IOTimeout)
		_, serr := host.StartInteractive(sctx, sessionhost.InteractiveStartSpec{
			WorkDir:         workspace,
			Command:         nativeStartCmd,
			Env:             nativeStartEnv,
			ScrollbackLines: cfg.InteractiveScrollbackLines,
		})
		scancel()
		if serr != nil {
			fmt.Fprintln(os.Stderr, serr.Error())
			return 1
		}
	} else if runnerPID > 0 {
		host.SetRunnerPID(runnerPID)
	}
	if autoSupHook && (strings.TrimSpace(supervisor) != "" || strings.TrimSpace(supervisorSocket) != "") {
		host.EnsureAutoSupervisorHookWithSocket(supervisor, supervisorSocket)
	}
	ctx, cancel := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer cancel()
	if len(nativeStartCmd) > 0 {
		go func() {
			t := time.NewTicker(500 * time.Millisecond)
			defer t.Stop()
			sessID := host.InteractiveSessionID()
			for {
				select {
				case <-ctx.Done():
					return
				case <-t.C:
					if !host.InteractiveBackend().IsAlive(ctx, sessID) {
						cancel()
						return
					}
				}
			}
		}()
	} else if withRunner && cfg.Mode != sessionhost.ModeInteractive && cfg.Socket != "" {
		go func() {
			t := time.NewTicker(time.Second)
			defer t.Stop()
			for {
				select {
				case <-ctx.Done():
					return
				case <-t.C:
					rctx, rcancel := context.WithTimeout(ctx, 300*time.Millisecond)
					if rc, err := runner.Dial(rctx, cfg.Socket); err == nil {
						if rstat, err := rc.Call(rctx, runner.Request{Op: "status", Execution: cfg.Execution}); err == nil && rstat.Exited {
							rc.Close()
							rcancel()
							cancel()
							return
						}
						rc.Close()
					}
					rcancel()
				}
			}
		}()
	}
	if cfg.AccessMode == sessionhost.AccessRemote && listenAddr != "" {
		authPath := cfg.AuthorizedKeysPath
		if authPath == "" {
			hDir := homeDir
			if hDir == "" {
				hDir = sessionhost.DefaultHomeDir()
			}
			authPath = filepath.Join(hDir, "authorized_keys")
		}
		if tcpLn, err := net.Listen("tcp", listenAddr); err == nil {
			defer tcpLn.Close()
			go func() { _ = sessionhost.ServeTLS(ctx, tcpLn, host, authPath, cfg.IOTimeout) }()
		}
	}
	if err := sessionhost.ServeListenerWithACL(ctx, listener, host, cfg.IOTimeout, listenACL); err != nil {
		fmt.Fprintln(os.Stderr, "host_control_unavailable")
		return 1
	}
	return 0
}
