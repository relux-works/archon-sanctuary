package sessionhost

import "github.com/relux-works/curator-session-host/internal/goal"

// ControlOperation defines host control socket operations.
type ControlOperation string

const (
	GoalSet      ControlOperation = "goal.set"
	GoalClear    ControlOperation = "goal.clear"
	GoalStatusOp ControlOperation = "goal.status"
	GoalAdvance  ControlOperation = "goal.advance"
	SwitchModeOp ControlOperation = "switch_mode"
)

// CapabilityName is a declaration, never a grant or caller authentication.
type CapabilityName string

const GoalProvider CapabilityName = "goal-provider"

// GoalControl carries quiescence-aware GoalChain configuration over the control socket.
type GoalControl struct {
	Reference    string          `json:"reference,omitempty"`
	Objective    string          `json:"objective,omitempty"`
	CheckCmd     string          `json:"check_cmd,omitempty"`
	AxiloomStory string          `json:"axiloom_story,omitempty"`
	Steps        []goal.GoalStep `json:"steps,omitempty"`
	GraceMs      int64           `json:"grace_ms,omitempty"`
	MaxNudges    int             `json:"max_nudges,omitempty"`
	SelfGoal     bool            `json:"self_goal,omitempty"`
}
