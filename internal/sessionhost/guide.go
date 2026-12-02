package sessionhost

import (
	"fmt"
	"os"
	"strings"

	"github.com/relux-works/haligward-sanctuary/internal/goal"
)

const (
	ExecutionEnv       = "HALIGWARD_SESSION_EXECUTION"
	ArchonExecutionEnv = "ARCHON_SESSION_EXECUTION"
	LegacyExecutionEnv = "CURATOR_SESSION_EXECUTION"
)

// FirstEnv returns the first non-empty, whitespace-trimmed value among keys.
func FirstEnv(keys ...string) string {
	for _, key := range keys {
		if value := strings.TrimSpace(os.Getenv(key)); value != "" {
			return value
		}
	}
	return ""
}

// RenderGuide dynamically synthesizes session operating instructions tailored
// to the session's resolved Features, AccessMode, Mode, and active GoalChain.
func RenderGuide(st State) string {
	execID := st.Execution
	if execID == "" {
		execID = "default"
	}
	mode := st.Mode
	if mode == "" {
		mode = ModeHeadless
	}
	access := st.AccessMode
	if access == "" {
		access = AccessLocal
	}
	feat := DefaultFeaturesForAccess(access)
	if st.Features != nil {
		feat = *st.Features
	}

	var b strings.Builder
	fmt.Fprintf(&b, "# Haligward Sanctuary Session Host Operating Guide (`%s`)\n\n", execID)
	fmt.Fprintf(&b, "- **Adapter / Harness**: `%s`\n", st.Adapter)
	fmt.Fprintf(&b, "- **Selection**: vendor=`%s` model=`%s` reasoning=`%s`", st.Selection.Vendor, st.Selection.Model, st.Selection.Reasoning)
	if st.SavedSelection != nil && st.RevertOnEvent != "" {
		fmt.Fprintf(&b, " (auto-revert to `%s/%s` on `%s`)", st.SavedSelection.Model, st.SavedSelection.Reasoning, st.RevertOnEvent)
	}
	b.WriteByte('\n')
	iback := st.InteractiveBackend
	if iback == "" {
		iback = feat.InteractiveBackend
	}
	if iback == "" {
		if st.TmuxSession != "" {
			iback = BackendTmux
		} else {
			iback = BackendNative
		}
	}
	scrollLines := st.InteractiveScrollbackLines
	if scrollLines == 0 {
		scrollLines = feat.InteractiveScrollbackLines
	}
	if scrollLines == 0 {
		scrollLines = DefaultInteractiveScrollbackLines
	}
	scrollMode := st.InteractiveScrollMode
	if scrollMode == "" {
		scrollMode = feat.InteractiveScrollMode
	}
	if scrollMode == "" {
		scrollMode = ScrollModeNative
	}
	detachKey := st.InteractiveDetachKey
	if detachKey == "" {
		detachKey = feat.InteractiveDetachKey
	}
	if detachKey == "" {
		detachKey = DefaultInteractiveDetachKey
	}
	fmt.Fprintf(&b, "- **Execution Mode**: `%s` | **Interactive Backend**: `%s`", mode, iback)
	if mode == ModeInteractive && iback == BackendTmux && st.TmuxSession != "" {
		fmt.Fprintf(&b, " (tmux session: `%s`)", st.TmuxSession)
	}
	if iback == BackendNative || mode == ModeInteractive {
		fmt.Fprintf(&b, " | **Scrollback**: `%d` lines | **Scroll Mode**: `%s` | **Detach Key**: `%s`", scrollLines, scrollMode, detachKey)
	}
	b.WriteByte('\n')
	fmt.Fprintf(&b, "- **Access Mode**: `%s`\n", access)
	fmt.Fprintf(&b, "- **Auto-Unstuck**: `%v` (events triggered: %d)\n", feat.AutoUnstuck, len(st.UnstuckEvents))
	fmt.Fprintf(&b, "- **WakeHooks**: `%v` (registered: %d)\n", feat.WakeHooks, len(st.WakeHooks))
	fmt.Fprintf(&b, "- **Reminders**: `%v` (active: %d) | **ModelSwitch**: `%v` | **Pending Interactive Queue**: `%d` | **Wait Subscribers**: `%d`\n", feat.Reminders, len(st.Reminders), feat.ModelSwitch, len(st.PendingInteractive), st.WaitSubscribers)
	fmt.Fprintf(&b, "- **Input State**: `%s` | **Background Children**: `%d` | **Frozen**: `%v`\n\n", st.InputState, st.BackgroundWork, st.Frozen)

	b.WriteString("## Two-Tier Notice Delivery & Out-of-Band Reactive Wait (`haligward-sanctuary wait`)\n\n")
	b.WriteString("- **Tier 1 (Primary — Out-of-Band Socket Channel, Zero TUI Intrusion)**: Start a background shell task running `haligward-sanctuary wait` so notices, WakeHooks, and reminders wake you via native background-task reactive messaging without ever touching your TUI prompt box:\n")
	b.WriteString("  - `haligward-sanctuary wait --execution " + execID + " --timeout 30m --format text` (or `--format json`)\n")
	b.WriteString("  - While `>= 1` live `wait` subscriber is connected to `host.sock`, delivery uses the socket exclusively with two-phase atomic ACK and NEVER invokes `tmux`.\n")
	b.WriteString("  - On delivery + ACK, `wait` prints the dequeued notices to stdout and exits `0` (re-arm `wait` when ready for the next wake); on timeout it exits `124` without mutating the queue.\n")
	b.WriteString("- **Tier 2 (Fallback for bare TUIs without a live `wait` subscriber)**: Checks the Empty-Input Draft Guard (`>` / `❯` / `›`) via `CaptureScreen`, defers if human draft text or active generation is present, and delivers atomically via the active `interactive_backend` (`tmux load-buffer`/`paste-buffer -d -p` on `tmux`, or direct PTY bracketed paste `\\x1b[200~...\\x1b[201~` + `\\r` on `native`).\n")
	b.WriteString("- **Interactive Terminal Backend Toggle (`tmux` vs `native` PTY Multiplexer)**:\n")
	b.WriteString("  - Flip global default: `haligward-sanctuary features set interactive_backend native` (or `tmux`)\n")
	b.WriteString("  - Native UX tuning (`features set` or CLI overrides `--scrollback-lines`, `--scroll-mode`, `--detach-key`):\n")
	b.WriteString("    - `interactive_scrollback_lines` (default `50000`, up to 16 MiB ring)\n")
	b.WriteString("    - `interactive_scroll_mode` (`native` [default: trackpad/mouse wheel scrolls output, Up/Down arrows stay prompt history] | `passthrough`)\n")
	b.WriteString("    - `interactive_detach_key` (default `ctrl-] d`, e.g. `ctrl-b d`, `ctrl-p ctrl-q`, or `none`)\n")
	b.WriteString("  - Per-command override: `--interactive-backend native|tmux` on `start`, `switch-mode`, and `attach`\n")
	b.WriteString("  - Attach to a `native` PTY session (preserves native terminal scrollback, `SIGWINCH` resize, clean detach, works over `host.sock` & TLS 1.3): `haligward-sanctuary attach --execution " + execID + "`\n")
	b.WriteString("- **Priority & Urgent Preemption (`--urgent` / `--interrupt`)**:\n")
	b.WriteString("  - Front-of-queue + immediate `wait` wakeup: `haligward-sanctuary enqueue --execution <id> --urgent --prompt \"<message>\"`\n")
	b.WriteString("  - Preempt a runaway busy turn (`URGENT STOP`): `haligward-sanctuary enqueue --execution <id> --urgent --interrupt --prompt \"URGENT STOP: <reason>\"`\n\n")

	b.WriteString("## Declarative Seats (`up`), Fleet Freeze & Diagnostics (`doctor`)\n\n")
	b.WriteString("- Start or revive declarative seats from `<home>/sessions/<seat>/launch.json` (default `native` PTY backend, preserving `GoalChain`, `Reminders`, `WakeHooks`, and isolated `ANTIGRAVITY_APP_DATA_DIR`):\n")
	b.WriteString("  - `haligward-sanctuary up <seat>` | `haligward-sanctuary up --all [--tag <tag>] [--backend native|tmux] [--restart] [--dry-run] [--json]`\n")
	b.WriteString("- Audit active `host.sock` liveness, WakeHook reachability/errors, broken session symlinks, and installed CLI version/capability drift:\n")
	b.WriteString("  - `haligward-sanctuary doctor [--active-only] [--execution <id>] [--check-clis=true|false] [--json] [--strict]`\n")
	b.WriteString("- Freeze all supervised sessions (and standalone tmux agent panes) except CTO before switching VPNs so zero API requests, WakeHooks, or reminders fire:\n")
	b.WriteString("  - `haligward-sanctuary freeze --all --except cto --reason \"vpn_switch\"`\n")
	b.WriteString("  - `haligward-sanctuary freeze --all` (or `--execution <id>`)\n")
	b.WriteString("- Resume all frozen sessions and flush queued WakeHooks/reminders after VPN switch completes:\n")
	b.WriteString("  - `haligward-sanctuary unfreeze --all` (or `--execution <id>`)\n\n")

	b.WriteString("## Two-Tier Fleet Model Hierarchy & Per-Session `ANTIGRAVITY_APP_DATA_DIR` Isolation\n\n")
	b.WriteString("- **Tech Leads (`*-lead`) on Neon (`gemini-4-neon-xhigh`, `effort: xhigh`)**: Every concurrent `agy` session uses an isolated per-session `ANTIGRAVITY_APP_DATA_DIR=\"<session_dir>/agy-app-data\"` (auto-provisioned by `haligward-sanctuary start`) so parallel Neon leads never contend on a shared session lock.\n")
	b.WriteString("- **Padawan Workers (`*-worker-*`) on Latest Claude & Codex Only**:\n")
	b.WriteString("  - **Claude Code (`claude`)**: `claude-opus-5-5`, `claude-sonnet-5-5`, `claude-fable-5-2` (never legacy 4.x models).\n")
	b.WriteString("  - **Codex (`codex`)**: `gpt-6-luna`, `gpt-6.1-terra`, `gpt-6.1-sol`, `gpt-6-astra`.\n")
	b.WriteString("  - The Neon Tech Lead adversarially reviews every padawan diff/PR (`git diff` / `gh pr diff`) and verifies `-race` tests before landing.\n\n")

	if feat.Reminders {
		b.WriteString("## Self-Reminders & Input-Safe Interactive Delivery (`ENABLED`)\n\n")
		b.WriteString("- Schedule periodic (`--every 6h`), one-shot (`--after 15m`), or event-triggered (`--on quiescent`) self-reminders:\n")
		b.WriteString("  - `haligward-sanctuary reminders add --execution " + execID + " --id <id> [--every 6h|--after 15m|--on quiescent] --prompt \"<message>\"`\n")
		b.WriteString("  - `haligward-sanctuary reminders list --execution " + execID + "` | `remove --id <id>` | `clear`\n")
		b.WriteString("- In `interactive` (`tmux`) mode, all reminders, WakeHooks, and nudges wait in `PendingInteractive` while the operator is typing (`>` / `❯`) or while a turn is generating, flushing only when the input box is empty.\n\n")
	}

	if feat.WakeHooks {
		b.WriteString("## Supervisor WakeHooks & Policy-Refusal Escalation (`ENABLED`)\n\n")
		b.WriteString("- **Sanctuary-First Worker Launching**: Launch all Claude/Codex padawan workers through `haligward-sanctuary start` by default unless the operator explicitly requests a bare run.\n")
		if feat.AutoSupervisorHook {
			b.WriteString("- **Auto-Attached Repeatable Supervisor Hook (`auto_supervisor_hook: ENABLED`)**: When you spawn a child worker from inside a supervised lead session (`HALIGWARD_SESSION_EXECUTION` set (or the compat `ARCHON_SESSION_EXECUTION` / `CURATOR_SESSION_EXECUTION`), or `--supervisor <lead>`), `haligward-sanctuary start` automatically attaches a **repeatable (`Once: false`)** supervisor `WakeHook` (`sup-<lead>-<worker>`) on `intervention_needed,goal_stalled,goal_completed` (`quiescent` is excluded by default to avoid routine reminder false wakeups).\n")
		}
		b.WriteString("- **Repeatable (`--repeatable`, default) vs. One-Shot (`--once`)**:\n")
		b.WriteString("  - Repeatable hooks (`Once: false`, default) fire on **every** distinct occurrence of `intervention_needed` (e.g. policy/safety refusal reframe), `goal_stalled`, or `goal_completed` without being removed.\n")
		b.WriteString("  - One-shot hooks (`--once`, `Once: true`) fire once and auto-remove (use `--once --on quiescent` for one-shot quiescence watches).\n")
		b.WriteString("  - Manual subscription: `haligward-sanctuary hooks subscribe-supervisor --execution <worker> --notify-execution " + execID + " [--repeatable|--once] [--on <events>]`\n\n")
	}

	if feat.ModelSwitch {
		b.WriteString("## Dynamic Model & Reasoning Self-Switch (`ENABLED`)\n\n")
		b.WriteString("- **Token & Latency Economy**: For mechanical tasks (worktree cleanups, boilerplate edits, test runs), switch reasoning effort down to `low` or `medium` (or a lighter model) and arm `--revert-on goal_step` or `--revert-on quiescent` so Sanctuary automatically restores your primary `high` selection when the step/turn finishes:\n")
		b.WriteString("  - `haligward-sanctuary model set --execution " + execID + " [--model <model>] --reasoning low --revert-on goal_step`\n")
		b.WriteString("  - `haligward-sanctuary model status --execution " + execID + "` | `haligward-sanctuary model revert --execution " + execID + "`\n\n")
	}

	b.WriteString("## GoalChain & Self-Goal Directives\n\n")
	if feat.GoalChain && feat.AgentSelfGoals {
		b.WriteString("- **Agent Self-Goals (`ENABLED`)**: You are authorized to define, inspect, and advance your own multi-step `GoalChain` inside this session using your injected `HALIGWARD_SESSION_SELF_TOKEN` (compat fallback: `ARCHON_SESSION_SELF_TOKEN`, `CURATOR_SESSION_SELF_TOKEN`).\n")
		b.WriteString("- **Commands**:\n")
		b.WriteString("  - Set a multi-step goal chain: `haligward-sanctuary goal set --step \"<step 1 objective>[::<check-cmd>]\" --step \"<step 2 objective>[::<check-cmd>]\"`\n")
		b.WriteString("  - Check active goal status: `haligward-sanctuary goal status`\n")
		b.WriteString("  - Advance current step on completion: `haligward-sanctuary goal advance`\n")
	} else {
		b.WriteString("- **Agent Self-Goals (`DISABLED`)**: Do NOT attempt to create or mutate self-goals (`goal set` / `goal clear` from inside the session are disabled by policy).\n")
	}

	if st.Goal != nil && st.Goal.State != "" && st.Goal.State != goal.StatusInactive {
		b.WriteString("\n### Active GoalChain Status\n")
		total := len(st.Goal.Steps)
		curIdx := st.Goal.CurrentIndex
		if total > 0 && curIdx >= 0 && curIdx < total {
			curStep := st.Goal.Steps[curIdx]
			fmt.Fprintf(&b, "- **Chain State**: `%s` (Step %d/%d)\n", st.Goal.State, curIdx+1, total)
			fmt.Fprintf(&b, "- **Current Active Step (%d/%d)**: %s\n", curIdx+1, total, curStep.Objective)
			if curStep.CheckCmd != "" {
				fmt.Fprintf(&b, "- **Verification Gate**: `%s`\n", curStep.CheckCmd)
			}
			if curStep.AxiloomStory != "" {
				fmt.Fprintf(&b, "- **Axiloom Story Gate**: `%s`\n", curStep.AxiloomStory)
			}
		} else {
			fmt.Fprintf(&b, "- **Goal State**: `%s` — Objective: %s\n", st.Goal.State, st.Goal.Spec.Objective)
		}
	}
	return b.String()
}
