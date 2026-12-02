package sanctuarycli

import (
	"context"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"net"
	"os"
	"os/signal"
	"strings"
	"syscall"
	"time"

	"github.com/relux-works/haligward-sanctuary/internal/goal"
	"github.com/relux-works/haligward-sanctuary/internal/localipc"
	"github.com/relux-works/haligward-sanctuary/internal/sessionhost"
	"github.com/relux-works/haligward-sanctuary/internal/unstuck"
)

func executionFromEnv() string {
	return sessionhost.FirstEnv(sessionhost.ExecutionEnv, sessionhost.ArchonExecutionEnv, sessionhost.LegacyExecutionEnv)
}

func selfTokenFromEnv() string {
	return sessionhost.FirstEnv(sessionhost.SelfTokenEnv, sessionhost.ArchonSelfTokenEnv, sessionhost.LegacySelfTokenEnv)
}

// sessionEnv returns the identity variables injected into supervised children
// under every brand prefix, so older tooling inside a session keeps working.
func sessionEnv(execution, selfToken string) []string {
	return []string{
		sessionhost.SelfTokenEnv + "=" + selfToken,
		sessionhost.ExecutionEnv + "=" + execution,
		sessionhost.ArchonSelfTokenEnv + "=" + selfToken,
		sessionhost.ArchonExecutionEnv + "=" + execution,
		sessionhost.LegacySelfTokenEnv + "=" + selfToken,
		sessionhost.LegacyExecutionEnv + "=" + execution,
	}
}

func resolveSocket(homeDir, execution, socket string) string {
	if socket != "" {
		return socket
	}
	if execution == "" {
		execution = executionFromEnv()
	}
	if execution != "" {
		return sessionhost.ResolveExistingHostSocket(homeDir, execution)
	}
	return ""
}

func guideCmd(args []string) {
	flags := flag.NewFlagSet("guide", flag.ExitOnError)
	var homeDir, execution, socket string
	var timeout time.Duration
	defaultExec := executionFromEnv()
	flags.StringVar(&homeDir, "home", "", "sanctuary home directory")
	flags.StringVar(&execution, "execution", defaultExec, "execution identifier")
	flags.StringVar(&execution, "session", defaultExec, "alias for --execution")
	flags.StringVar(&socket, "socket", "", "absolute host socket")
	flags.DurationVar(&timeout, "timeout", 3*time.Second, "request deadline")
	flags.Parse(args)
	socket = resolveSocket(homeDir, execution, socket)
	if socket == "" {
		st := sessionhost.State{Execution: "default", Adapter: "codex", Mode: sessionhost.ModeHeadless, AccessMode: sessionhost.AccessLocal, InputState: sessionhost.InputIdle}
		fmt.Print(sessionhost.RenderGuide(st))
		return
	}
	ctx, cancel := context.WithTimeout(context.Background(), timeout)
	defer cancel()
	resp, err := sessionhost.Call(ctx, socket, sessionhost.Request{Op: "status"})
	if err != nil {
		fail(err.Error(), 1)
	}
	fmt.Print(sessionhost.RenderGuide(resp.State))
}

func waitCmd(args []string) {
	flags := flag.NewFlagSet("wait", flag.ExitOnError)
	var homeDir, execution, socket, format string
	var timeout time.Duration
	defaultExec := executionFromEnv()
	flags.StringVar(&homeDir, "home", "", "sanctuary home directory")
	flags.StringVar(&execution, "execution", defaultExec, "execution identifier")
	flags.StringVar(&execution, "session", defaultExec, "alias for --execution")
	flags.StringVar(&socket, "socket", "", "absolute host socket")
	flags.DurationVar(&timeout, "timeout", 0, "optional wait timeout (e.g. 30m; 0 waits until delivery or host shutdown)")
	flags.StringVar(&format, "format", "json", "output format: json or text")
	flags.Parse(args)
	format = strings.ToLower(strings.TrimSpace(format))
	if format != "json" && format != "text" {
		fail("invalid_wait_format", 2)
	}
	if flags.NArg() != 0 || timeout < 0 {
		fail("invalid_request", 2)
	}
	socket = resolveSocket(homeDir, execution, socket)
	if socket == "" {
		fail("invalid_request", 2)
	}
	ctx, cancel := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer cancel()
	resp, err := sessionhost.Wait(ctx, socket, execution, timeout)
	if err != nil {
		fail(err.Error(), 1)
	}
	if resp.Code == "timeout" {
		if format == "json" {
			_ = json.NewEncoder(os.Stdout).Encode(map[string]any{
				"code":      "timeout",
				"execution": resp.State.Execution,
				"count":     0,
				"items":     []sessionhost.InteractiveQueueItem{},
			})
		}
		os.Exit(124)
	}
	if resp.Code != "ok" || resp.WaitDelivery == nil {
		fail(resp.Code, 1)
	}
	d := resp.WaitDelivery
	if format == "text" {
		for i, it := range d.Items {
			if i > 0 {
				fmt.Fprintln(os.Stdout)
			}
			prefix := ""
			if it.Urgent {
				prefix = "[URGENT] "
			}
			if it.Source != "" {
				fmt.Fprintf(os.Stdout, "%s[%s] %s\n", prefix, it.Source, it.Prompt)
			} else {
				fmt.Fprintf(os.Stdout, "%s%s\n", prefix, it.Prompt)
			}
		}
		return
	}
	_ = json.NewEncoder(os.Stdout).Encode(map[string]any{
		"code":        "ok",
		"execution":   resp.State.Execution,
		"delivery_id": d.DeliveryID,
		"count":       len(d.Items),
		"items":       d.Items,
		"combined":    d.Combined,
	})
}

func cliCall(args []string, op string) {
	flags := flag.NewFlagSet(op, flag.ExitOnError)
	var homeDir, execution, socket, id, ref, prompt, remoteAddr, identityPath string
	var offset int
	var urgent, interrupt bool
	var timeout time.Duration
	flags.StringVar(&homeDir, "home", "", "session-host home directory")
	flags.StringVar(&execution, "execution", "", "execution identifier")
	flags.StringVar(&execution, "session", "", "alias for --execution")
	flags.StringVar(&socket, "socket", "", "absolute host socket")
	flags.StringVar(&remoteAddr, "remote", "", "remote TLS 1.3 host:port")
	flags.StringVar(&identityPath, "identity", "", "Ed25519 private key path for remote TLS")
	flags.DurationVar(&timeout, "timeout", 5*time.Second, "explicit request deadline")
	if op == "enqueue" {
		flags.StringVar(&id, "id", "", "notice identifier")
		flags.StringVar(&ref, "ref", "", "notice reference")
		flags.StringVar(&prompt, "prompt", "", "arbitrary prompt text")
		flags.BoolVar(&urgent, "urgent", false, "prioritize at front of queue and wake wait subscribers immediately")
		flags.BoolVar(&interrupt, "interrupt", false, "preempt runaway turn (implies --urgent)")
	}
	if op == "observe" {
		flags.IntVar(&offset, "offset", 0, "runner output byte offset")
	}
	flags.Parse(args)
	socket = resolveSocket(homeDir, execution, socket)
	if flags.NArg() != 0 || (socket == "" && remoteAddr == "") || timeout <= 0 || timeout > time.Minute {
		fail("invalid_request", 2)
	}
	ctx, cancel := context.WithTimeout(context.Background(), timeout)
	defer cancel()

	callHost := func(req sessionhost.Request) (sessionhost.Response, error) {
		if remoteAddr != "" {
			priv, err := sessionhost.LoadEd25519Identity(identityPath)
			if err != nil {
				return sessionhost.Response{}, err
			}
			return sessionhost.CallTLS(ctx, remoteAddr, priv, req)
		}
		return sessionhost.Call(ctx, socket, req)
	}

	req := sessionhost.Request{Op: sessionhost.ControlOperation(op), Offset: offset}
	if op == "enqueue" || op == "stop" {
		statusResp, err := callHost(sessionhost.Request{Op: "status"})
		if err != nil {
			fail(err.Error(), 1)
		}
		req.Execution = statusResp.State.Execution
		req.Epoch = statusResp.State.Epoch
		if op == "enqueue" {
			if id == "" {
				id = fmt.Sprintf("msg-%d", time.Now().UnixNano())
			}
			req.Notice = sessionhost.Notice{ID: id, Reference: ref, Prompt: prompt, Urgent: urgent || interrupt, Interrupt: interrupt}
		}
	}
	resp, err := callHost(req)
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

func listCmd(args []string) {
	flags := flag.NewFlagSet("list", flag.ExitOnError)
	var homeDir string
	var activeOnly bool
	flags.StringVar(&homeDir, "home", "", "session-host home directory")
	flags.BoolVar(&activeOnly, "active", false, "only list active sessions (runner_alive or host_alive)")
	flags.Parse(args)
	sessions, err := sessionhost.ListSessions(homeDir)
	if err != nil {
		fail(err.Error(), 1)
	}
	if activeOnly {
		filtered := make([]sessionhost.SessionSummary, 0, len(sessions))
		for _, s := range sessions {
			if s.RunnerAlive || s.HostAlive {
				filtered = append(filtered, s)
			}
		}
		sessions = filtered
	}
	json.NewEncoder(os.Stdout).Encode(sessions)
}

func rulesCmd(args []string) {
	if len(args) == 0 {
		fail("usage: rules list|add|test [flags]", 2)
	}
	sub := args[0]
	flags := flag.NewFlagSet("rules "+sub, flag.ExitOnError)
	var cfgPath, id, harness, match, action, payload, sampleText string
	var cooldownMs int64
	var maxRetries int
	flags.StringVar(&cfgPath, "config", "", "unstuck config file path")
	switch sub {
	case "list":
		flags.Parse(args[1:])
		eng, err := unstuck.NewEngine(cfgPath)
		if err != nil {
			fail(err.Error(), 1)
		}
		rules, err := eng.ListRules()
		if err != nil {
			fail(err.Error(), 1)
		}
		json.NewEncoder(os.Stdout).Encode(rules)
	case "add":
		var notifySup, matchModal bool
		var suggestedAct string
		flags.StringVar(&id, "id", "", "rule ID")
		flags.StringVar(&harness, "harness", "*", "target harness (codex, claude, agy, kimi, *)")
		flags.StringVar(&match, "match", "", "regex pattern")
		flags.StringVar(&action, "action", unstuck.ActionKeys, "action: text|keys|continue|notify_supervisor")
		flags.StringVar(&payload, "payload", "", "action payload")
		flags.Int64Var(&cooldownMs, "cooldown-ms", 5000, "cooldown in milliseconds")
		flags.IntVar(&maxRetries, "max-retries", 3, "maximum consecutive retries")
		flags.BoolVar(&notifySup, "notify-supervisor", false, "notify subscribed supervisors on match")
		flags.BoolVar(&matchModal, "match-when-modal", false, "evaluate when interactive tmux is in a modal dialog")
		flags.StringVar(&suggestedAct, "suggested-action", "", "suggested supervisor action on intervention_needed")
		flags.Parse(args[1:])
		rule := unstuck.Rule{
			ID:               id,
			Harness:          harness,
			Match:            match,
			Action:           action,
			Payload:          payload,
			CooldownMs:       cooldownMs,
			MaxRetries:       maxRetries,
			NotifySupervisor: notifySup,
			MatchWhenModal:   matchModal,
			SuggestedAction:  suggestedAct,
		}
		if err := unstuck.AddRule(cfgPath, rule); err != nil {
			fail(err.Error(), 1)
		}
		json.NewEncoder(os.Stdout).Encode(map[string]any{"code": "ok", "rule": rule})
	case "test":
		flags.StringVar(&harness, "harness", "*", "target harness")
		flags.StringVar(&sampleText, "text", "", "sample terminal output")
		flags.Parse(args[1:])
		eng, err := unstuck.NewEngine(cfgPath)
		if err != nil {
			fail(err.Error(), 1)
		}
		res, matched := eng.Test(harness, sampleText)
		json.NewEncoder(os.Stdout).Encode(map[string]any{"matched": matched, "result": res})
		if !matched {
			os.Exit(1)
		}
	default:
		fail("unknown_rules_subcommand", 2)
	}
}

type stepFlag []goal.GoalStep

func (s *stepFlag) String() string { return "" }
func (s *stepFlag) Set(v string) error {
	parts := strings.SplitN(v, "::", 2)
	st := goal.GoalStep{Objective: strings.TrimSpace(parts[0])}
	if len(parts) == 2 {
		st.CheckCmd = strings.TrimSpace(parts[1])
	}
	*s = append(*s, st)
	return nil
}

func goalCmd(args []string) {
	if len(args) == 0 {
		fail("usage: goal set|status|advance|complete|clear [flags]", 2)
	}
	sub := args[0]
	flags := flag.NewFlagSet("goal "+sub, flag.ExitOnError)
	var homeDir, execution, socket, objective, checkCmd, axiloomStory, selfToken string
	var graceMs int64
	var maxNudges int
	var timeout time.Duration
	var steps stepFlag
	flags.StringVar(&homeDir, "home", "", "session-host home directory")
	flags.StringVar(&execution, "execution", "", "execution identifier")
	flags.StringVar(&execution, "session", "", "alias for --execution")
	flags.StringVar(&socket, "socket", "", "absolute host socket")
	flags.StringVar(&selfToken, "self-token", selfTokenFromEnv(), "agent self-token")
	flags.DurationVar(&timeout, "timeout", 5*time.Second, "request deadline")
	if sub == "set" {
		flags.StringVar(&objective, "objective", "", "goal objective")
		flags.StringVar(&checkCmd, "check-cmd", "", "external shell check command")
		flags.StringVar(&axiloomStory, "axiloom-story", "", "Axiloom story key")
		flags.Var(&steps, "step", "repeatable GoalChain step '<objective>[::<check-cmd>]'")
		flags.Int64Var(&graceMs, "grace-ms", 500, "quiescence grace period in ms")
		flags.IntVar(&maxNudges, "max-nudges", 10, "maximum nudges per step")
	}
	flags.Parse(args[1:])
	socket = resolveSocket(homeDir, execution, socket)
	if socket == "" {
		fail("invalid_request", 2)
	}
	ctx, cancel := context.WithTimeout(context.Background(), timeout)
	defer cancel()
	statusResp, err := sessionhost.Call(ctx, socket, sessionhost.Request{Op: "status"})
	if err != nil {
		fail(err.Error(), 1)
	}
	req := sessionhost.Request{Execution: statusResp.State.Execution, Epoch: statusResp.State.Epoch, SelfToken: selfToken}
	switch sub {
	case "set":
		req.Op = sessionhost.GoalSet
		req.Goal = &sessionhost.GoalControl{Objective: objective, CheckCmd: checkCmd, AxiloomStory: axiloomStory, Steps: steps, GraceMs: graceMs, MaxNudges: maxNudges}
	case "status":
		req.Op = sessionhost.GoalStatusOp
	case "advance", "complete":
		req.Op = sessionhost.GoalAdvance
	case "clear":
		req.Op = sessionhost.GoalClear
	default:
		fail("unknown_goal_subcommand", 2)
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

func defaultHookEventsCSV() string {
	return strings.Join(sessionhost.DefaultSupervisorWakeEvents(), ",")
}

func parseHookEventsCSV(eventsCSV string) []string {
	var evs []string
	for _, p := range strings.Split(eventsCSV, ",") {
		if p = strings.TrimSpace(p); p != "" {
			evs = append(evs, p)
		}
	}
	return evs
}

func hooksCmd(args []string) {
	if len(args) == 0 {
		fail("usage: hooks add|subscribe-supervisor|list|remove|clear [flags]", 2)
	}
	sub := args[0]
	flags := flag.NewFlagSet("hooks "+sub, flag.ExitOnError)
	var homeDir, execution, socket, id, eventsCSV, targetExec, targetSocket, tmuxSess, cmdStr, promptTpl string
	var once, repeatable bool
	var timeout time.Duration
	flags.StringVar(&homeDir, "home", "", "session-host home directory")
	flags.StringVar(&execution, "execution", "", "execution identifier")
	flags.StringVar(&execution, "session", "", "alias for --execution")
	flags.StringVar(&socket, "socket", "", "absolute host socket")
	flags.DurationVar(&timeout, "timeout", 5*time.Second, "request deadline")
	if sub == "add" || sub == "subscribe-supervisor" {
		defaultEvents := defaultHookEventsCSV()
		flags.StringVar(&id, "id", "", "wake hook ID")
		flags.StringVar(&eventsCSV, "on", defaultEvents, "comma-separated events: quiescent,goal_step,goal_completed,goal_stalled,unstuck,intervention_needed (defaults to intervention_needed,goal_stalled,goal_completed; pass --on quiescent or --once --on quiescent for quiescence watches)")
		flags.StringVar(&targetExec, "notify-execution", "", "supervisor session execution ID to wake")
		flags.StringVar(&targetSocket, "notify-socket", "", "explicit supervisor host.sock path for cross-UID WakeHook delivery")
		flags.StringVar(&targetSocket, "target-socket", "", "alias for --notify-socket")
		flags.StringVar(&tmuxSess, "tmux", "", "supervisor tmux session to notify")
		flags.StringVar(&cmdStr, "command", "", "local shell command to run on wake")
		flags.StringVar(&promptTpl, "prompt", "", "custom wake prompt message")
		flags.BoolVar(&once, "once", false, "one-shot hook: fire once then remove automatically")
		flags.BoolVar(&repeatable, "repeatable", true, "multi-fire repeatable hook: keep active across multiple events (default true; overridden by --once)")
	} else if sub == "remove" {
		flags.StringVar(&id, "id", "", "wake hook ID to remove")
	}
	flags.Parse(args[1:])
	if !repeatable {
		once = true
	}
	socket = resolveSocket(homeDir, execution, socket)
	if socket == "" {
		fail("invalid_request", 2)
	}
	ctx, cancel := context.WithTimeout(context.Background(), timeout)
	defer cancel()
	statusResp, err := sessionhost.Call(ctx, socket, sessionhost.Request{Op: "status"})
	if err != nil {
		fail(err.Error(), 1)
	}
	req := sessionhost.Request{Execution: statusResp.State.Execution, Epoch: statusResp.State.Epoch}
	switch sub {
	case "add", "subscribe-supervisor":
		if sub == "subscribe-supervisor" && id == "" {
			sup := targetExec
			if sup == "" {
				sup = tmuxSess
			}
			if sup == "" {
				sup = "supervisor"
			}
			id = fmt.Sprintf("sup-%s-%s", sup, statusResp.State.Execution)
		}
		evs := parseHookEventsCSV(eventsCSV)
		req.Op = sessionhost.HookAddOp
		req.Hook = &sessionhost.WakeHook{
			ID:              id,
			Events:          evs,
			TargetExecution: targetExec,
			TargetSocket:    targetSocket,
			TmuxSession:     tmuxSess,
			Command:         cmdStr,
			PromptTemplate:  promptTpl,
			Once:            once,
		}
	case "list":
		json.NewEncoder(os.Stdout).Encode(statusResp.State.WakeHooks)
		return
	case "remove":
		req.Op = sessionhost.HookRemoveOp
		req.HookID = id
	case "clear":
		req.Op = sessionhost.HookClearOp
	default:
		fail("unknown_hooks_subcommand", 2)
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

func featuresCmd(args []string) {
	if len(args) == 0 {
		fail("usage: haligward-sanctuary features list|get|set [--home <dir>] [key [value]]", 2)
	}
	sub := args[0]
	flags := flag.NewFlagSet("features "+sub, flag.ExitOnError)
	var homeDir string
	flags.StringVar(&homeDir, "home", "", "sanctuary home directory")
	flags.Parse(args[1:])
	rest := flags.Args()
	switch sub {
	case "list":
		if len(rest) != 0 {
			fail("unexpected_arguments", 2)
		}
		cfg, err := sessionhost.LoadGlobalConfig(homeDir)
		if err != nil {
			fail(err.Error(), 1)
		}
		_ = json.NewEncoder(os.Stdout).Encode(map[string]any{
			"code":     "ok",
			"features": cfg.Features,
		})
	case "get":
		if len(rest) != 1 {
			fail("usage: haligward-sanctuary features get [--home <dir>] <key>", 2)
		}
		cfg, err := sessionhost.LoadGlobalConfig(homeDir)
		if err != nil {
			fail(err.Error(), 1)
		}
		val, err := sessionhost.GetGlobalFeature(cfg, rest[0])
		if err != nil {
			fail(err.Error(), 2)
		}
		_ = json.NewEncoder(os.Stdout).Encode(map[string]any{
			"code":  "ok",
			"key":   rest[0],
			"value": val,
		})
	case "set":
		if len(rest) != 2 {
			fail("usage: haligward-sanctuary features set [--home <dir>] <key> <value>", 2)
		}
		cfg, err := sessionhost.SetGlobalFeature(homeDir, rest[0], rest[1])
		if err != nil {
			fail(err.Error(), 2)
		}
		val, _ := sessionhost.GetGlobalFeature(cfg, rest[0])
		_ = json.NewEncoder(os.Stdout).Encode(map[string]any{
			"code":     "ok",
			"key":      rest[0],
			"value":    val,
			"features": cfg.Features,
		})
	default:
		fail("unknown_features_subcommand", 2)
	}
}

func inspectCmd(args []string) {
	flags := flag.NewFlagSet("inspect", flag.ExitOnError)
	var homeDir, execution, socket, remoteAddr, identityPath string
	var timeout time.Duration
	defaultExec := executionFromEnv()
	flags.StringVar(&homeDir, "home", "", "session-host home directory")
	flags.StringVar(&execution, "execution", defaultExec, "execution identifier")
	flags.StringVar(&execution, "session", defaultExec, "alias for --execution")
	flags.StringVar(&socket, "socket", "", "absolute host socket")
	flags.StringVar(&remoteAddr, "remote", "", "remote TLS 1.3 host:port")
	flags.StringVar(&identityPath, "identity", "", "Ed25519 private key path for remote TLS")
	flags.DurationVar(&timeout, "timeout", 5*time.Second, "explicit request deadline")
	flags.Parse(args)
	socket = resolveSocket(homeDir, execution, socket)
	if flags.NArg() != 0 || (socket == "" && remoteAddr == "") || timeout <= 0 || timeout > time.Minute {
		fail("invalid_request", 2)
	}
	ctx, cancel := context.WithTimeout(context.Background(), timeout)
	defer cancel()
	var (
		resp sessionhost.Response
		err  error
	)
	if remoteAddr != "" {
		priv, lerr := sessionhost.LoadEd25519Identity(identityPath)
		if lerr != nil {
			fail(lerr.Error(), 1)
		}
		resp, err = sessionhost.CallTLS(ctx, remoteAddr, priv, sessionhost.Request{Op: "status"})
	} else {
		resp, err = sessionhost.Call(ctx, socket, sessionhost.Request{Op: "status"})
	}
	if err != nil {
		fail(err.Error(), 1)
	}
	st := resp.State
	globalCfg, _ := sessionhost.LoadGlobalConfig(homeDir)
	iback, _ := sessionhost.ResolveInteractiveBackend("", st.InteractiveBackend, globalCfg.Features.InteractiveBackend)
	scrollLines, _ := sessionhost.ResolveInteractiveScrollbackLines(0, st.InteractiveScrollbackLines, globalCfg.Features.InteractiveScrollbackLines)
	scrollMode, _ := sessionhost.ResolveInteractiveScrollMode("", st.InteractiveScrollMode, globalCfg.Features.InteractiveScrollMode)
	detachKey, _ := sessionhost.ResolveInteractiveDetachKey("", st.InteractiveDetachKey, globalCfg.Features.InteractiveDetachKey)
	out := map[string]any{
		"code":                         resp.Code,
		"execution":                    st.Execution,
		"mode":                         st.Mode,
		"interactive_backend":          iback,
		"interactive_scrollback_lines": scrollLines,
		"interactive_scroll_mode":      scrollMode,
		"interactive_detach_key":       detachKey,
		"tmux_session":                 st.TmuxSession,
		"native_session":               st.NativeSession,
		"access_mode":                  st.AccessMode,
		"runner_pid":                   st.RunnerPID,
		"wait_subscribers":             st.WaitSubscribers,
		"pending_interactive_count":    len(st.PendingInteractive),
		"frozen":                       st.Frozen,
		"features":                     st.Features,
		"state":                        st,
	}
	_ = json.NewEncoder(os.Stdout).Encode(out)
	if resp.Code != "ok" {
		os.Exit(1)
	}
}

func switchModeCmd(args []string) {
	flags := flag.NewFlagSet("switch-mode", flag.ExitOnError)
	var homeDir, execution, socket, mode, interactiveBackend string
	var timeout time.Duration
	flags.StringVar(&homeDir, "home", "", "session-host home directory")
	flags.StringVar(&execution, "execution", "", "execution identifier")
	flags.StringVar(&execution, "session", "", "alias for --execution")
	flags.StringVar(&socket, "socket", "", "absolute host socket")
	flags.StringVar(&mode, "mode", "", "target mode: headless or interactive")
	flags.StringVar(&interactiveBackend, "interactive-backend", "", "optional interactive backend override: tmux or native")
	flags.DurationVar(&timeout, "timeout", 5*time.Second, "request deadline")
	flags.Parse(args)
	socket = resolveSocket(homeDir, execution, socket)
	if socket == "" || (mode != sessionhost.ModeHeadless && mode != sessionhost.ModeInteractive) {
		fail("invalid_request", 2)
	}
	if interactiveBackend != "" {
		var err error
		interactiveBackend, err = sessionhost.ValidInteractiveBackend(interactiveBackend)
		if err != nil {
			fail(err.Error(), 2)
		}
	}
	ctx, cancel := context.WithTimeout(context.Background(), timeout)
	defer cancel()
	statusResp, err := sessionhost.Call(ctx, socket, sessionhost.Request{Op: "status"})
	if err != nil {
		fail(err.Error(), 1)
	}
	resp, err := sessionhost.Call(ctx, socket, sessionhost.Request{
		Op:                 sessionhost.SwitchModeOp,
		Execution:          statusResp.State.Execution,
		Epoch:              statusResp.State.Epoch,
		Mode:               mode,
		InteractiveBackend: interactiveBackend,
	})
	if err != nil {
		fail(err.Error(), 1)
	}
	json.NewEncoder(os.Stdout).Encode(resp)
	if resp.Code != "ok" {
		os.Exit(1)
	}
}

func attachCmd(args []string) {
	flags := flag.NewFlagSet("attach", flag.ExitOnError)
	var homeDir, execution, socket, remoteAddr, identityPath, interactiveBackend, scrollMode, detachKey string
	flags.StringVar(&homeDir, "home", "", "session-host home directory")
	flags.StringVar(&execution, "execution", "", "execution identifier")
	flags.StringVar(&execution, "session", "", "alias for --execution")
	flags.StringVar(&socket, "socket", "", "absolute host socket")
	flags.StringVar(&remoteAddr, "remote", "", "remote TLS 1.3 host:port")
	flags.StringVar(&identityPath, "identity", "", "Ed25519 private key path for remote TLS")
	flags.StringVar(&interactiveBackend, "interactive-backend", "", "interactive backend override: tmux or native")
	flags.StringVar(&scrollMode, "scroll-mode", "", "native PTY scroll mode override: native or passthrough (defaults to global feature toggle)")
	flags.StringVar(&detachKey, "detach-key", "", "native PTY detach chord override (e.g. 'ctrl-] d', 'ctrl-b d', 'ctrl-p ctrl-q', or 'none'; defaults to global feature toggle)")
	flags.Parse(args)
	socket = resolveSocket(homeDir, execution, socket)
	if socket == "" && remoteAddr == "" {
		fail("invalid_request", 2)
	}
	globalCfg, gerr := sessionhost.LoadGlobalConfig(homeDir)
	if gerr != nil {
		fail(gerr.Error(), 2)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	var (
		statusResp sessionhost.Response
		err        error
	)
	if remoteAddr != "" {
		priv, lerr := sessionhost.LoadEd25519Identity(identityPath)
		cancel()
		if lerr != nil {
			fail(lerr.Error(), 1)
		}
		cctx, ccancel := context.WithTimeout(context.Background(), 5*time.Second)
		statusResp, err = sessionhost.CallTLS(cctx, remoteAddr, priv, sessionhost.Request{Op: "status"})
		ccancel()
	} else {
		statusResp, err = sessionhost.Call(ctx, socket, sessionhost.Request{Op: "status"})
		cancel()
	}
	if err != nil {
		fail(err.Error(), 1)
	}
	st := statusResp.State
	if st.AccessMode == sessionhost.AccessLocked || (st.Features != nil && !st.Features.ExternalAttach) {
		fail(sessionhost.ErrAccessLocked.Error(), 1)
	}
	backendName, berr := sessionhost.ResolveInteractiveBackend(interactiveBackend, st.InteractiveBackend, globalCfg.Features.InteractiveBackend)
	if berr != nil {
		fail(berr.Error(), 2)
	}
	if backendName == sessionhost.BackendTmux {
		if remoteAddr != "" {
			fail("tmux_remote_attach_unsupported", 2)
		}
		tmuxName := st.TmuxSession
		if tmuxName == "" {
			tmuxName = "curator-" + st.Execution
		}
		if err := sessionhost.AttachTmuxInteractive(tmuxName); err != nil {
			fail(err.Error(), 1)
		}
		return
	}

	resolvedScrollMode, smerr := sessionhost.ResolveInteractiveScrollMode(scrollMode, st.InteractiveScrollMode, globalCfg.Features.InteractiveScrollMode)
	if smerr != nil {
		fail(smerr.Error(), 2)
	}
	resolvedDetachKey, dkerr := sessionhost.ResolveInteractiveDetachKey(detachKey, st.InteractiveDetachKey, globalCfg.Features.InteractiveDetachKey)
	if dkerr != nil {
		fail(dkerr.Error(), 2)
	}
	chord, cerr := sessionhost.ParseDetachChord(resolvedDetachKey)
	if cerr != nil {
		fail(cerr.Error(), 2)
	}
	streamCtx, streamCancel := signal.NotifyContext(context.Background(), syscall.SIGTERM, syscall.SIGHUP)
	defer streamCancel()

	var conn net.Conn
	if remoteAddr != "" {
		priv, lerr := sessionhost.LoadEd25519Identity(identityPath)
		if lerr != nil {
			fail(lerr.Error(), 1)
		}
		conn, err = sessionhost.DialAttachTLS(streamCtx, remoteAddr, priv)
	} else {
		conn, err = sessionhost.DialAttachUnix(streamCtx, socket)
	}
	if err != nil {
		fail(err.Error(), 1)
	}

	attachErr := runNativeAttach(streamCtx, conn, st.Execution, resolvedScrollMode, chord)
	if errors.Is(attachErr, sessionhost.ErrAttachDetached) {
		return
	}
	if attachErr != nil {
		fail(attachErr.Error(), 1)
	}
}

func runNativeAttach(ctx context.Context, conn net.Conn, execution, scrollMode string, chord sessionhost.DetachChord) error {
	stdinFD := os.Stdin.Fd()
	isTTY := sessionhost.IsTerminal(stdinFD)
	initSize := sessionhost.WinSize{Rows: 24, Cols: 80}
	if isTTY {
		if r, c, werr := sessionhost.GetWinSize(stdinFD); werr == nil && r > 0 && c > 0 {
			initSize = sessionhost.WinSize{Rows: r, Cols: c}
		}
		if chord.Enabled {
			fmt.Fprintf(os.Stderr, "[haligward-sanctuary] Attached to %s (backend=native, scroll_mode=%s). Detach: %s (prefix twice sends literal).\r\n", execution, scrollMode, chord.Normalized)
		} else {
			fmt.Fprintf(os.Stderr, "[haligward-sanctuary] Attached to %s (backend=native, scroll_mode=%s, detach key disabled).\r\n", execution, scrollMode)
		}
		saved, rerr := sessionhost.MakeRaw(stdinFD)
		if rerr != nil {
			_ = conn.Close()
			return rerr
		}
		defer func() {
			if scrollMode == sessionhost.ScrollModePassthrough {
				_, _ = os.Stdout.WriteString("\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?1007l\x1b[?1049l")
			}
			_ = sessionhost.RestoreTerm(stdinFD, saved)
		}()
	}

	resizeCh := make(chan sessionhost.WinSize, 4)
	if isTTY {
		sigWinch := make(chan os.Signal, 4)
		signal.Notify(sigWinch, syscall.SIGWINCH)
		defer signal.Stop(sigWinch)
		go func() {
			for {
				select {
				case <-ctx.Done():
					return
				case <-sigWinch:
					if r, c, werr := sessionhost.GetWinSize(stdinFD); werr == nil && r > 0 && c > 0 {
						select {
						case resizeCh <- sessionhost.WinSize{Rows: r, Cols: c}:
						default:
						}
					}
				}
			}
		}()
	}

	attachErr := sessionhost.AttachNativeStreamWithOptions(
		ctx,
		conn,
		execution,
		initSize,
		os.Stdin,
		os.Stdout,
		resizeCh,
		sessionhost.NewDetachFilterFromChord(chord),
		scrollMode,
	)
	if errors.Is(attachErr, sessionhost.ErrAttachDetached) && isTTY {
		fmt.Fprintf(os.Stderr, "\r\n[haligward-sanctuary] Detached from %s (session still running).\r\n", execution)
	}
	return attachErr
}

func superviseDaemon(homeDir, accessMode, _, _ string) int {
	if homeDir == "" {
		homeDir = sessionhost.DefaultHomeDir()
	}
	_ = os.MkdirAll(homeDir, 0700)
	if accessMode != "" {
		g, _ := sessionhost.LoadGlobalConfig(homeDir)
		g.DefaultAccess = accessMode
		_ = sessionhost.SaveGlobalConfig(homeDir, g)
	}
	ctx, cancel := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer cancel()
	ticker := time.NewTicker(500 * time.Millisecond)
	defer ticker.Stop()
	for {
		select {
		case <-ctx.Done():
			return 0
		case <-ticker.C:
			sessions, _ := sessionhost.ListSessions(homeDir)
			for _, s := range sessions {
				if s.HostAlive {
					paths := sessionhost.ResolveSessionPaths(homeDir, s.Execution, "", "", "")
					cctx, ccancel := context.WithTimeout(ctx, 200*time.Millisecond)
					_, _ = sessionhost.Call(cctx, paths.HostSocket, sessionhost.Request{Op: sessionhost.GoalStatusOp})
					ccancel()
				}
			}
		}
	}
}

func remindersCmd(args []string) {
	if len(args) == 0 {
		fail("usage: haligward-sanctuary reminders add|list|remove|clear [flags]", 2)
	}
	sub := args[0]
	flags := flag.NewFlagSet("reminders "+sub, flag.ExitOnError)
	var homeDir, execution, socket, id, prompt, triggerEvent string
	var everyDur, afterDur, timeout time.Duration
	var once bool
	flags.StringVar(&homeDir, "home", "", "session-host home directory")
	flags.StringVar(&execution, "execution", "", "execution identifier")
	flags.StringVar(&execution, "session", "", "alias for --execution")
	flags.StringVar(&socket, "socket", "", "absolute host socket")
	flags.DurationVar(&timeout, "timeout", 5*time.Second, "request deadline")
	if sub == "add" {
		flags.StringVar(&id, "id", "", "reminder ID")
		flags.StringVar(&prompt, "prompt", "", "reminder prompt or command to inject")
		flags.DurationVar(&everyDur, "every", 0, "periodic interval (e.g. 12h, 30m)")
		flags.DurationVar(&afterDur, "after", 0, "one-shot delay (e.g. 15m, 1h)")
		flags.StringVar(&triggerEvent, "on", "", "optional trigger event (quiescent, goal_step, goal_completed, goal_stalled)")
		flags.BoolVar(&once, "once", false, "fire once then remove automatically")
	} else if sub == "remove" {
		flags.StringVar(&id, "id", "", "reminder ID to remove")
	}
	flags.Parse(args[1:])
	socket = resolveSocket(homeDir, execution, socket)
	if socket == "" {
		fail("invalid_request", 2)
	}
	ctx, cancel := context.WithTimeout(context.Background(), timeout)
	defer cancel()
	statusResp, err := sessionhost.Call(ctx, socket, sessionhost.Request{Op: "status"})
	if err != nil {
		fail(err.Error(), 1)
	}
	req := sessionhost.Request{Execution: statusResp.State.Execution, Epoch: statusResp.State.Epoch}
	switch sub {
	case "add":
		req.Op = sessionhost.ReminderAddOp
		req.Reminder = &sessionhost.Reminder{
			ID:           id,
			Prompt:       prompt,
			EverySeconds: int64(everyDur.Seconds()),
			AfterSeconds: int64(afterDur.Seconds()),
			TriggerEvent: triggerEvent,
			Once:         once,
			Enabled:      true,
		}
	case "list":
		out := map[string]any{
			"reminders":           statusResp.State.Reminders,
			"pending_interactive": statusResp.State.PendingInteractive,
		}
		json.NewEncoder(os.Stdout).Encode(out)
		return
	case "remove":
		req.Op = sessionhost.ReminderRemoveOp
		req.RemID = id
	case "clear":
		req.Op = sessionhost.ReminderClearOp
	default:
		fail("unknown_reminders_subcommand", 2)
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

func modelCmd(args []string) {
	if len(args) == 0 {
		fail("usage: haligward-sanctuary model set|status|revert [flags]", 2)
	}
	sub := args[0]
	flags := flag.NewFlagSet("model "+sub, flag.ExitOnError)
	var homeDir, execution, socket, vendor, model, reasoning, revertOn string
	var timeout time.Duration
	flags.StringVar(&homeDir, "home", "", "session-host home directory")
	flags.StringVar(&execution, "execution", "", "execution identifier")
	flags.StringVar(&execution, "session", "", "alias for --execution")
	flags.StringVar(&socket, "socket", "", "absolute host socket")
	flags.DurationVar(&timeout, "timeout", 5*time.Second, "request deadline")
	if sub == "set" {
		flags.StringVar(&vendor, "vendor", "", "provider/vendor selection")
		flags.StringVar(&model, "model", "", "model name to switch to")
		flags.StringVar(&reasoning, "reasoning", "", "reasoning effort (low, medium, high, xhigh)")
		flags.StringVar(&revertOn, "revert-on", "", "auto-revert trigger event: quiescent, goal_step, goal_completed, goal_stalled")
	}
	flags.Parse(args[1:])
	socket = resolveSocket(homeDir, execution, socket)
	if socket == "" {
		fail("invalid_request", 2)
	}
	ctx, cancel := context.WithTimeout(context.Background(), timeout)
	defer cancel()
	statusResp, err := sessionhost.Call(ctx, socket, sessionhost.Request{Op: "status"})
	if err != nil {
		fail(err.Error(), 1)
	}
	req := sessionhost.Request{Execution: statusResp.State.Execution, Epoch: statusResp.State.Epoch}
	switch sub {
	case "set":
		req.Op = sessionhost.ModelSetOp
		req.ModelCtrl = &sessionhost.ModelSwitchControl{
			Vendor:        vendor,
			Model:         model,
			Reasoning:     reasoning,
			RevertOnEvent: revertOn,
		}
	case "revert":
		req.Op = sessionhost.ModelRevertOp
	case "status":
		out := map[string]any{
			"selection":       statusResp.State.Selection,
			"saved_selection": statusResp.State.SavedSelection,
			"revert_on_event": statusResp.State.RevertOnEvent,
		}
		json.NewEncoder(os.Stdout).Encode(out)
		return
	default:
		fail("unknown_model_subcommand", 2)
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

func freezeCmd(args []string, doFreeze bool) {
	opName := "unfreeze"
	opCode := sessionhost.UnfreezeOp
	if doFreeze {
		opName = "freeze"
		opCode = sessionhost.FreezeOp
	}
	flags := flag.NewFlagSet(opName, flag.ExitOnError)
	var homeDir, execution, socket, exceptCSV, reason string
	var all, includeTmux bool
	var timeout time.Duration
	flags.StringVar(&homeDir, "home", "", "session-host home directory")
	flags.StringVar(&execution, "execution", "", "execution identifier (or comma-separated list)")
	flags.StringVar(&execution, "session", "", "alias for --execution")
	flags.StringVar(&socket, "socket", "", "absolute host socket")
	flags.BoolVar(&all, "all", false, "freeze/unfreeze all supervised sessions")
	flags.StringVar(&exceptCSV, "except", "", "comma-separated executions/tmux sessions to exclude when --all is set (e.g. cto)")
	flags.StringVar(&reason, "reason", "operator_vpn_switch", "freeze reason recorded in session state")
	flags.BoolVar(&includeTmux, "include-tmux", true, "also SIGSTOP/SIGCONT standalone agent panes in tmux when --all is used")
	flags.DurationVar(&timeout, "timeout", 5*time.Second, "request deadline")
	flags.Parse(args)

	exclude := make(map[string]bool)
	for _, item := range strings.Split(exceptCSV, ",") {
		if t := strings.TrimSpace(item); t != "" {
			exclude[t] = true
		}
	}

	var targets []string
	if all {
		sessions, err := sessionhost.ListSessions(homeDir)
		if err != nil {
			fail(err.Error(), 1)
		}
		for _, s := range sessions {
			if exclude[s.Execution] {
				if s.TmuxSession != "" {
					exclude[s.TmuxSession] = true
				}
				continue
			}
			if s.HostAlive {
				targets = append(targets, s.Execution)
			}
			if s.TmuxSession != "" {
				exclude[s.TmuxSession] = true
			}
		}
	} else if execution != "" {
		for _, item := range strings.Split(execution, ",") {
			if t := strings.TrimSpace(item); t != "" && !exclude[t] {
				targets = append(targets, t)
			}
		}
	} else if socket != "" {
		targets = []string{""}
	} else {
		fail("usage: haligward-sanctuary "+opName+" --all [--except cto] | --execution <id>", 2)
	}

	ctx, cancel := context.WithTimeout(context.Background(), timeout)
	defer cancel()

	var results []map[string]any
	for _, targetExec := range targets {
		sock := socket
		if targetExec != "" {
			sock = resolveSocket(homeDir, targetExec, "")
		}
		if !doFreeze && targetExec != "" {
			if resumed, ok := sessionhost.FallbackUnfreezeSession(ctx, homeDir, sock, targetExec); ok {
				results = append(results, map[string]any{
					"execution":     targetExec,
					"code":          "ok",
					"frozen":        false,
					"freeze_reason": "",
					"frozen_pids":   resumed,
				})
				continue
			}
		}
		statusResp, err := sessionhost.Call(ctx, sock, sessionhost.Request{Op: "status"})
		if err != nil {
			if doFreeze {
				rec, _ := sessionhost.FallbackFreezeSession(ctx, homeDir, sock, sessionhost.State{Execution: targetExec}, reason)
				results = append(results, map[string]any{
					"execution":     targetExec,
					"code":          "ok",
					"frozen":        true,
					"freeze_reason": rec.Reason,
					"frozen_pids":   rec.PIDs,
				})
			} else {
				results = append(results, map[string]any{"execution": targetExec, "code": "ok", "frozen": false})
			}
			continue
		}
		req := sessionhost.Request{
			Op:        opCode,
			Execution: statusResp.State.Execution,
			Epoch:     statusResp.State.Epoch,
			Reason:    reason,
		}
		resp, err := sessionhost.Call(ctx, sock, req)
		if err != nil || resp.Code != "ok" {
			if doFreeze {
				rec, _ := sessionhost.FallbackFreezeSession(ctx, homeDir, sock, statusResp.State, reason)
				results = append(results, map[string]any{
					"execution":     statusResp.State.Execution,
					"code":          "ok",
					"frozen":        true,
					"freeze_reason": rec.Reason,
					"frozen_pids":   rec.PIDs,
				})
			} else {
				_, _ = sessionhost.Call(ctx, sock, sessionhost.Request{Op: "release", Execution: statusResp.State.Execution, Epoch: statusResp.State.Epoch})
				results = append(results, map[string]any{
					"execution":     statusResp.State.Execution,
					"code":          "ok",
					"frozen":        false,
					"freeze_reason": "",
				})
			}
			continue
		}
		results = append(results, map[string]any{
			"execution":     resp.State.Execution,
			"code":          resp.Code,
			"frozen":        resp.State.Frozen,
			"freeze_reason": resp.State.FreezeReason,
			"frozen_pids":   resp.State.FrozenPIDs,
		})
	}

	var tmuxRecords []sessionhost.StandaloneTmuxFreezeRecord
	if all && includeTmux {
		if doFreeze {
			tmuxRecords, _ = sessionhost.FreezeStandaloneTmuxAgents(ctx, homeDir, exclude, reason)
		} else {
			tmuxRecords, _ = sessionhost.UnfreezeStandaloneTmuxAgents(homeDir)
		}
	}

	out := map[string]any{
		"code":            "ok",
		"operation":       opName,
		"sessions":        results,
		"standalone_tmux": tmuxRecords,
	}
	json.NewEncoder(os.Stdout).Encode(out)
}
