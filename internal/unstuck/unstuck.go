// Package unstuck implements the hot-reloadable, config-driven Auto-Unstuck
// rule engine for agent CLI harnesses (codex, claude, agy, kimi, *).
package unstuck

import (
	"errors"
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"sync"
	"time"
)

const (
	ActionText     = "text"
	ActionKeys     = "keys"
	ActionContinue = "continue"
)

type Rule struct {
	ID         string `json:"id"`
	Harness    string `json:"harness"`
	Match      string `json:"match"`
	Action     string `json:"action"`
	Payload    string `json:"payload"`
	CooldownMs int64  `json:"cooldown_ms"`
	MaxRetries int    `json:"max_retries"`
	Builtin    bool   `json:"builtin,omitempty"`
}

type MatchResult struct {
	RuleID      string `json:"rule_id"`
	Harness     string `json:"harness"`
	Action      string `json:"action"`
	Payload     string `json:"payload"`
	MatchedText string `json:"matched_text"`
	Attempt     int    `json:"attempt"`
}

type compiledRule struct {
	rule Rule
	re   *regexp.Regexp
}

type retryState struct {
	count    int
	lastFire time.Time
}

type Engine struct {
	mu          sync.Mutex
	configPath  string
	lastModTime time.Time
	lastSize    int64
	compiled    []compiledRule
	retries     map[string]retryState
}

func DefaultConfigPath() string {
	if env := strings.TrimSpace(os.Getenv("CURATOR_UNSTUCK_CONFIG")); env != "" {
		return env
	}
	home, err := os.UserHomeDir()
	if err != nil || home == "" {
		return ""
	}
	jsonPath := filepath.Join(home, ".curator", "unstuck.json")
	if _, err := os.Stat(jsonPath); err == nil {
		return jsonPath
	}
	return filepath.Join(home, ".curator", "unstuck.toml")
}

func BuiltinRules() []Rule {
	return []Rule{
		{
			ID:         "codex-stay-on-model",
			Harness:    "codex",
			Match:      `(?i)(switch to a faster model|stay on current model|continue on a faster model)`,
			Action:     ActionKeys,
			Payload:    "2\n",
			CooldownMs: 2000,
			MaxRetries: 5,
			Builtin:    true,
		},
		{
			ID:         "workspace-trust-confirm",
			Harness:    "*",
			Match:      `(?i)(do you trust the files in this folder|yes, i trust this folder|trust this workspace)`,
			Action:     ActionKeys,
			Payload:    "y\n",
			CooldownMs: 2000,
			MaxRetries: 3,
			Builtin:    true,
		},
		{
			ID:         "transient-stream-drop-retry",
			Harness:    "*",
			Match:      `(?i)(tls: bad record MAC|stream disconnected|connection reset by peer|There was a network issue connecting to the server|Error ID: [0-9a-f-]+)`,
			Action:     ActionContinue,
			Payload:    "continue",
			CooldownMs: 5000,
			MaxRetries: 3,
			Builtin:    true,
		},
	}
}

func ValidateRule(r Rule) error {
	if strings.TrimSpace(r.ID) == "" || strings.TrimSpace(r.Harness) == "" || strings.TrimSpace(r.Match) == "" {
		return errors.New("invalid_unstuck_rule")
	}
	switch r.Action {
	case ActionText, ActionKeys, ActionContinue:
	default:
		return errors.New("invalid_unstuck_action")
	}
	if _, err := regexp.Compile(r.Match); err != nil {
		return errors.New("invalid_unstuck_regex")
	}
	if r.CooldownMs < 0 || r.MaxRetries < 0 {
		return errors.New("invalid_unstuck_limits")
	}
	return nil
}

func NewEngine(configPath string) (*Engine, error) {
	if configPath == "" {
		configPath = DefaultConfigPath()
	}
	e := &Engine{
		configPath: configPath,
		retries:    make(map[string]retryState),
	}
	if err := e.reloadLocked(true); err != nil {
		return nil, err
	}
	return e, nil
}
