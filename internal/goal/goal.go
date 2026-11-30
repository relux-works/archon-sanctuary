package goal

import (
	"context"
	"errors"
	"fmt"
	"slices"
	"strings"
	"sync"
	"time"
)

const (
	StatusInactive  = "inactive"
	StatusActive    = "active"
	StatusSatisfied = "satisfied"
	StatusCompleted = "completed"
	StatusExhausted = "exhausted"

	StepPending   = "pending"
	StepActive    = "active"
	StepSatisfied = "satisfied"
)

type GoalStep struct {
	ID           string `json:"id,omitempty"`
	Objective    string `json:"objective"`
	CheckCmd     string `json:"check_cmd,omitempty"`
	AxiloomStory string `json:"axiloom_story,omitempty"`
	State        string `json:"state,omitempty"`
}

type Spec struct {
	ID           string     `json:"id,omitempty"`
	Objective    string     `json:"objective,omitempty"`
	CheckCmd     string     `json:"check_cmd,omitempty"`
	AxiloomStory string     `json:"axiloom_story,omitempty"`
	Steps        []GoalStep `json:"steps,omitempty"`
	GraceMs      int64      `json:"grace_ms,omitempty"`
	MaxNudges    int        `json:"max_nudges,omitempty"`
	SelfGoal     bool       `json:"self_goal,omitempty"`
}

type Status struct {
	Spec                 Spec       `json:"spec"`
	Steps                []GoalStep `json:"steps,omitempty"`
	CurrentIndex         int        `json:"current_index"`
	State                string     `json:"state"`
	Completed            bool       `json:"completed,omitempty"`
	NudgesSent           int        `json:"nudges_sent"`
	ActiveBackgroundWork int        `json:"active_background_work"`
	PredicateSatisfied   bool       `json:"predicate_satisfied"`
	LastReason           string     `json:"last_reason,omitempty"`
	IdleSince            time.Time  `json:"idle_since,omitempty"`
	LastNudgeAt          time.Time  `json:"last_nudge_at,omitempty"`
}

type Observation struct {
	InputIdle bool
	RunnerPID int
	WorkDir   string
	Now       time.Time
}

type Controller struct {
	mu              sync.Mutex
	status          Status
	registeredTasks int
	procCounter     func(int) int
	predicateEval   func(context.Context, Spec, string) (bool, string)
}

func NewController() *Controller {
	return &Controller{
		status:        Status{State: StatusInactive},
		procCounter:   CountDescendantProcesses,
		predicateEval: EvalPredicate,
	}
}

func (c *Controller) SetProcessCounter(fn func(int) int) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if fn != nil {
		c.procCounter = fn
	}
}

func (c *Controller) SetPredicateEvaluator(fn func(context.Context, Spec, string) (bool, string)) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if fn != nil {
		c.predicateEval = fn
	}
}

func (c *Controller) AddBackgroundTask(delta int) int {
	c.mu.Lock()
	defer c.mu.Unlock()
	prev := c.registeredTasks
	c.registeredTasks += delta
	if c.registeredTasks < 0 {
		c.registeredTasks = 0
	}
	if prev > 0 && c.registeredTasks == 0 && c.status.State == StatusActive && c.status.IdleSince.IsZero() {
		c.status.IdleSince = time.Now()
	}
	return c.registeredTasks
}

func normalizeSteps(spec *Spec) ([]GoalStep, error) {
	steps := slices.Clone(spec.Steps)
	if len(steps) == 0 {
		if strings.TrimSpace(spec.Objective) == "" {
			return nil, errors.New("invalid_goal_objective")
		}
		steps = []GoalStep{{
			ID:           "step-1",
			Objective:    spec.Objective,
			CheckCmd:     spec.CheckCmd,
			AxiloomStory: spec.AxiloomStory,
		}}
	}
	for i := range steps {
		if strings.TrimSpace(steps[i].Objective) == "" {
			return nil, errors.New("invalid_goal_objective")
		}
		if steps[i].ID == "" {
			steps[i].ID = fmt.Sprintf("step-%d", i+1)
		}
		if i == 0 {
			steps[i].State = StepActive
		} else {
			steps[i].State = StepPending
		}
	}
	spec.Objective = steps[0].Objective
	spec.CheckCmd = steps[0].CheckCmd
	spec.AxiloomStory = steps[0].AxiloomStory
	spec.Steps = slices.Clone(steps)
	return steps, nil
}

func (c *Controller) Set(spec Spec) (Status, error) {
	steps, err := normalizeSteps(&spec)
	if err != nil {
		return Status{}, err
	}
	if spec.GraceMs <= 0 {
		spec.GraceMs = 500
	}
	if spec.MaxNudges <= 0 {
		spec.MaxNudges = 10
	}
	if spec.ID == "" {
		spec.ID = fmt.Sprintf("goal-%d", time.Now().UnixNano())
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	c.status = Status{
		Spec:         spec,
		Steps:        steps,
		CurrentIndex: 0,
		State:        StatusActive,
		LastReason:   "goal_set",
	}
	return cloneStatus(c.status), nil
}

func (c *Controller) Restore(st Status) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if st.State == "" {
		st.State = StatusInactive
	}
	c.status = cloneStatus(st)
}

func (c *Controller) Clear() Status {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.status = Status{State: StatusInactive, LastReason: "goal_cleared"}
	return cloneStatus(c.status)
}

func (c *Controller) Snapshot() Status {
	c.mu.Lock()
	defer c.mu.Unlock()
	return cloneStatus(c.status)
}

func cloneStatus(st Status) Status {
	st.Steps = slices.Clone(st.Steps)
	st.Spec.Steps = slices.Clone(st.Spec.Steps)
	return st
}

// Advance explicitly completes or advances the current step in the GoalChain
// (verifying its external predicate if one is configured).
func (c *Controller) Advance(ctx context.Context, workDir string) (string, bool, Status, error) {
	c.mu.Lock()
	if c.status.State != StatusActive || len(c.status.Steps) == 0 {
		st := cloneStatus(c.status)
		c.mu.Unlock()
		return "", false, st, errors.New("goal_not_active")
	}
	idx := c.status.CurrentIndex
	curStep := c.status.Steps[idx]
	predFn := c.predicateEval
	c.mu.Unlock()

	if predFn != nil && (curStep.CheckCmd != "" || curStep.AxiloomStory != "") {
		stepSpec := Spec{Objective: curStep.Objective, CheckCmd: curStep.CheckCmd, AxiloomStory: curStep.AxiloomStory}
		ok, reason := predFn(ctx, stepSpec, workDir)
		if !ok {
			return "", false, c.Snapshot(), errors.New("goal_predicate_unmet:" + reason)
		}
	}

	c.mu.Lock()
	defer c.mu.Unlock()
	if c.status.State != StatusActive || c.status.CurrentIndex != idx {
		return "", false, cloneStatus(c.status), nil
	}
	c.status.Steps[idx].State = StepSatisfied
	if idx+1 < len(c.status.Steps) {
		c.status.CurrentIndex = idx + 1
		nextStep := &c.status.Steps[c.status.CurrentIndex]
		nextStep.State = StepActive
		c.status.Spec.Objective = nextStep.Objective
		c.status.Spec.CheckCmd = nextStep.CheckCmd
		c.status.Spec.AxiloomStory = nextStep.AxiloomStory
		c.status.NudgesSent = 0
		c.status.IdleSince = time.Time{}
		c.status.LastReason = fmt.Sprintf("advanced_to_step_%d", c.status.CurrentIndex+1)
		prompt := fmt.Sprintf("[Goal Chain Step %d/%d] Objective: %s. Begin working on this step.",
			c.status.CurrentIndex+1, len(c.status.Steps), nextStep.Objective)
		return prompt, true, cloneStatus(c.status), nil
	}
	c.status.State = StatusSatisfied
	c.status.Completed = true
	c.status.PredicateSatisfied = true
	c.status.LastReason = "goal_chain_completed"
	return "", false, cloneStatus(c.status), nil
}

// Step evaluates True Quiescence on the active step in the GoalChain and returns
// (nudgePrompt, shouldNudge, updatedStatus).
func (c *Controller) Step(ctx context.Context, obs Observation) (string, bool, Status) {
	c.mu.Lock()
	if c.status.State != StatusActive {
		st := cloneStatus(c.status)
		c.mu.Unlock()
		return "", false, st
	}
	spec := c.status.Spec
	idx := c.status.CurrentIndex
	var curStep GoalStep
	if idx >= 0 && idx < len(c.status.Steps) {
		curStep = c.status.Steps[idx]
	} else {
		curStep = GoalStep{Objective: spec.Objective, CheckCmd: spec.CheckCmd, AxiloomStory: spec.AxiloomStory}
	}
	regTasks := c.registeredTasks
	procFn := c.procCounter
	predFn := c.predicateEval
	c.mu.Unlock()

	now := obs.Now
	if now.IsZero() {
		now = time.Now()
	}

	// Condition 2: ActiveBackgroundWork == 0 (OS process tree + registered tasks)
	bgProcs := 0
	if procFn != nil && obs.RunnerPID > 0 {
		bgProcs = procFn(obs.RunnerPID)
	}
	bgWork := bgProcs + regTasks

	// Condition 3: External zero-token GoalPredicate check for current step
	satisfied, predReason := false, "no_external_predicate"
	stepSpec := Spec{Objective: curStep.Objective, CheckCmd: curStep.CheckCmd, AxiloomStory: curStep.AxiloomStory}
	if predFn != nil && (stepSpec.CheckCmd != "" || stepSpec.AxiloomStory != "") {
		satisfied, predReason = predFn(ctx, stepSpec, obs.WorkDir)
	}

	c.mu.Lock()
	defer c.mu.Unlock()
	if c.status.State != StatusActive || c.status.Spec.ID != spec.ID || c.status.CurrentIndex != idx {
		return "", false, cloneStatus(c.status)
	}
	c.status.ActiveBackgroundWork = bgWork

	if satisfied {
		// If more steps remain in the chain, advance to the next step only on True Quiescence!
		if idx+1 < len(c.status.Steps) {
			if !obs.InputIdle || bgWork > 0 {
				c.status.LastReason = "step_satisfied_waiting_quiescence"
				return "", false, cloneStatus(c.status)
			}
			c.status.Steps[idx].State = StepSatisfied
			c.status.CurrentIndex = idx + 1
			nextStep := &c.status.Steps[c.status.CurrentIndex]
			nextStep.State = StepActive
			c.status.Spec.Objective = nextStep.Objective
			c.status.Spec.CheckCmd = nextStep.CheckCmd
			c.status.Spec.AxiloomStory = nextStep.AxiloomStory
			c.status.NudgesSent = 1
			c.status.LastNudgeAt = now
			c.status.IdleSince = time.Time{}
			c.status.LastReason = fmt.Sprintf("advanced_to_step_%d", c.status.CurrentIndex+1)
			prompt := fmt.Sprintf("[Goal Chain Step %d/%d] Previous step completed (%s). Next Objective: %s",
				c.status.CurrentIndex+1, len(c.status.Steps), predReason, nextStep.Objective)
			return prompt, true, cloneStatus(c.status)
		}
		if len(c.status.Steps) > idx {
			c.status.Steps[idx].State = StepSatisfied
		}
		c.status.PredicateSatisfied = true
		c.status.Completed = true
		c.status.State = StatusSatisfied
		c.status.LastReason = predReason
		return "", false, cloneStatus(c.status)
	}

	// Condition 1: InputState == InputIdle AND Condition 2: ActiveBackgroundWork == 0
	if !obs.InputIdle || bgWork > 0 {
		c.status.IdleSince = time.Time{}
		if !obs.InputIdle {
			c.status.LastReason = "input_busy"
		} else {
			c.status.LastReason = fmt.Sprintf("background_work_active(%d)", bgWork)
		}
		return "", false, cloneStatus(c.status)
	}

	if c.status.IdleSince.IsZero() {
		c.status.IdleSince = now
	}
	grace := time.Duration(spec.GraceMs) * time.Millisecond
	if now.Sub(c.status.IdleSince) < grace {
		c.status.LastReason = "waiting_grace_period"
		return "", false, cloneStatus(c.status)
	}
	if !c.status.LastNudgeAt.IsZero() && now.Sub(c.status.LastNudgeAt) < grace {
		c.status.LastReason = "nudge_cooldown"
		return "", false, cloneStatus(c.status)
	}
	if c.status.NudgesSent >= spec.MaxNudges {
		c.status.State = StatusExhausted
		c.status.LastReason = "max_nudges_exhausted"
		return "", false, cloneStatus(c.status)
	}

	c.status.NudgesSent++
	c.status.LastNudgeAt = now
	c.status.IdleSince = time.Time{}
	c.status.LastReason = fmt.Sprintf("nudged_%d_of_%d", c.status.NudgesSent, spec.MaxNudges)
	stepPrefix := ""
	if len(c.status.Steps) > 1 {
		stepPrefix = fmt.Sprintf("[Step %d/%d] ", idx+1, len(c.status.Steps))
	}
	prompt := fmt.Sprintf("[Goal Continuation %d/%d] %sObjective: %s (status: %s). Continue executing until the objective is complete.",
		c.status.NudgesSent, spec.MaxNudges, stepPrefix, curStep.Objective, predReason)
	return prompt, true, cloneStatus(c.status)
}
