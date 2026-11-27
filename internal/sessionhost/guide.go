package sessionhost

import (
	"fmt"
	"strings"

	"github.com/relux-works/archon-sanctuary/internal/goal"
)

const ExecutionEnv = "CURATOR_SESSION_EXECUTION"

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
	fmt.Fprintf(&b, "# Archon Sanctuary Session Host Operating Guide (`%s`)\n\n", execID)
	fmt.Fprintf(&b, "- **Adapter / Harness**: `%s`\n", st.Adapter)
	fmt.Fprintf(&b, "- **Execution Mode**: `%s`", mode)
	if mode == ModeInteractive && st.TmuxSession != "" {
		fmt.Fprintf(&b, " (tmux session: `%s`)", st.TmuxSession)
	}
	b.WriteByte('\n')
	fmt.Fprintf(&b, "- **Access Mode**: `%s`\n", access)
	fmt.Fprintf(&b, "- **Auto-Unstuck**: `%v` (events triggered: %d)\n", feat.AutoUnstuck, len(st.UnstuckEvents))
	fmt.Fprintf(&b, "- **WakeHooks**: `%v` (registered: %d)\n", feat.WakeHooks, len(st.WakeHooks))
	fmt.Fprintf(&b, "- **Input State**: `%s` | **Background Children**: `%d`\n\n", st.InputState, st.BackgroundWork)

	b.WriteString("## GoalChain & Self-Goal Directives\n\n")
	if feat.GoalChain && feat.AgentSelfGoals {
		b.WriteString("- **Agent Self-Goals (`ENABLED`)**: You are authorized to define, inspect, and advance your own multi-step `GoalChain` inside this session using your injected `CURATOR_SESSION_SELF_TOKEN`.\n")
		b.WriteString("- **Commands**:\n")
		b.WriteString("  - Set a multi-step goal chain: `archon-sanctuary goal set --step \"<step 1 objective>[::<check-cmd>]\" --step \"<step 2 objective>[::<check-cmd>]\"`\n")
		b.WriteString("  - Check active goal status: `archon-sanctuary goal status`\n")
		b.WriteString("  - Advance current step on completion: `archon-sanctuary goal advance`\n")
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
