package unstuck

import (
	"fmt"
	"strings"
	"time"
)

func (e *Engine) ConfigPath() string {
	e.mu.Lock()
	defer e.mu.Unlock()
	return e.configPath
}

func (e *Engine) ListRules() ([]Rule, error) {
	e.mu.Lock()
	defer e.mu.Unlock()
	if err := e.reloadLocked(false); err != nil {
		return nil, err
	}
	out := make([]Rule, len(e.compiled))
	for i, c := range e.compiled {
		out[i] = c.rule
	}
	return out, nil
}

func (e *Engine) ResetRetries() {
	e.mu.Lock()
	defer e.mu.Unlock()
	clear(e.retries)
}

// Test evaluates rules statelessly (ignoring cooldown/retry counters) for CLI testing.
func (e *Engine) Test(harness, text string) (MatchResult, bool) {
	e.mu.Lock()
	defer e.mu.Unlock()
	_ = e.reloadLocked(false)
	for _, c := range e.compiled {
		if !harnessMatches(c.rule.Harness, harness) {
			continue
		}
		if loc := c.re.FindString(text); loc != "" {
			payload := c.rule.Payload
			if payload == "" && c.rule.Action == ActionContinue {
				payload = "continue"
			}
			return MatchResult{
				RuleID:           c.rule.ID,
				Harness:          c.rule.Harness,
				Action:           c.rule.Action,
				Payload:          payload,
				MatchedText:      loc,
				Attempt:          1,
				NotifySupervisor: c.rule.NotifySupervisor || c.rule.Action == ActionNotifySupervisor,
				MatchWhenModal:   c.rule.MatchWhenModal,
				SuggestedAction:  c.rule.SuggestedAction,
			}, true
		}
	}
	return MatchResult{}, false
}

// Evaluate checks hot-reloaded rules against text and enforces cooldown and max_retries.
func (e *Engine) Evaluate(harness, text string, now time.Time) (MatchResult, bool) {
	return e.evaluateInternal(harness, text, false, false, now)
}

// EvaluateSupervision evaluates rules for live session supervision, supporting modal-only
// scanning (when IsTmuxInputReady is false due to a system dialog) and one-time supervisor
// escalation when a rule exhausts max_retries without resolving the matched state.
func (e *Engine) EvaluateSupervision(harness, text string, onlyModal bool, now time.Time) (MatchResult, bool) {
	return e.evaluateInternal(harness, text, onlyModal, true, now)
}

func (e *Engine) evaluateInternal(harness, text string, onlyModal, escalateOnExhaust bool, now time.Time) (MatchResult, bool) {
	e.mu.Lock()
	defer e.mu.Unlock()
	_ = e.reloadLocked(false)
	if now.IsZero() {
		now = time.Now()
	}
	for _, c := range e.compiled {
		if !harnessMatches(c.rule.Harness, harness) {
			continue
		}
		if onlyModal && !c.rule.MatchWhenModal && c.rule.Action != ActionKeys && c.rule.Action != ActionNotifySupervisor {
			continue
		}
		loc := c.re.FindString(text)
		if loc == "" {
			continue
		}
		st := e.retries[c.rule.ID]
		if c.rule.CooldownMs > 0 && !st.lastFire.IsZero() {
			cooldown := time.Duration(c.rule.CooldownMs) * time.Millisecond
			if now.Sub(st.lastFire) < cooldown {
				continue
			}
		}
		if c.rule.MaxRetries > 0 && st.count >= c.rule.MaxRetries {
			if escalateOnExhaust && !st.escalated {
				st.escalated = true
				st.lastFire = now
				e.retries[c.rule.ID] = st
				suggested := c.rule.SuggestedAction
				if suggested == "" {
					suggested = fmt.Sprintf("Auto-unstuck rule %q exhausted max_retries (%d) without clearing state; inspect session and intervene.", c.rule.ID, c.rule.MaxRetries)
				}
				return MatchResult{
					RuleID:           c.rule.ID,
					Harness:          c.rule.Harness,
					Action:           ActionNotifySupervisor,
					MatchedText:      loc,
					Attempt:          st.count,
					NotifySupervisor: true,
					Exhausted:        true,
					MatchWhenModal:   c.rule.MatchWhenModal,
					SuggestedAction:  suggested,
				}, true
			}
			continue
		}
		st.count++
		st.lastFire = now
		e.retries[c.rule.ID] = st
		payload := c.rule.Payload
		if payload == "" && c.rule.Action == ActionContinue {
			payload = "continue"
		}
		return MatchResult{
			RuleID:           c.rule.ID,
			Harness:          c.rule.Harness,
			Action:           c.rule.Action,
			Payload:          payload,
			MatchedText:      loc,
			Attempt:          st.count,
			NotifySupervisor: c.rule.NotifySupervisor || c.rule.Action == ActionNotifySupervisor,
			MatchWhenModal:   c.rule.MatchWhenModal,
			SuggestedAction:  c.rule.SuggestedAction,
		}, true
	}
	return MatchResult{}, false
}

func harnessMatches(ruleHarness, target string) bool {
	rh := strings.ToLower(strings.TrimSpace(ruleHarness))
	th := strings.ToLower(strings.TrimSpace(target))
	if rh == "*" || rh == "" || rh == th {
		return true
	}
	if strings.HasPrefix(th, rh+"-") || strings.HasPrefix(rh, th+"-") {
		return true
	}
	return false
}
