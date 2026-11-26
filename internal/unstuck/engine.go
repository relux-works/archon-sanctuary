package unstuck

import (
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
				RuleID:      c.rule.ID,
				Harness:     c.rule.Harness,
				Action:      c.rule.Action,
				Payload:     payload,
				MatchedText: loc,
				Attempt:     1,
			}, true
		}
	}
	return MatchResult{}, false
}

// Evaluate checks hot-reloaded rules against text and enforces cooldown and max_retries.
func (e *Engine) Evaluate(harness, text string, now time.Time) (MatchResult, bool) {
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
		loc := c.re.FindString(text)
		if loc == "" {
			continue
		}
		st := e.retries[c.rule.ID]
		if c.rule.MaxRetries > 0 && st.count >= c.rule.MaxRetries {
			continue
		}
		if c.rule.CooldownMs > 0 && !st.lastFire.IsZero() {
			cooldown := time.Duration(c.rule.CooldownMs) * time.Millisecond
			if now.Sub(st.lastFire) < cooldown {
				continue
			}
		}
		st.count++
		st.lastFire = now
		e.retries[c.rule.ID] = st
		payload := c.rule.Payload
		if payload == "" && c.rule.Action == ActionContinue {
			payload = "continue"
		}
		return MatchResult{
			RuleID:      c.rule.ID,
			Harness:     c.rule.Harness,
			Action:      c.rule.Action,
			Payload:     payload,
			MatchedText: loc,
			Attempt:     st.count,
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
