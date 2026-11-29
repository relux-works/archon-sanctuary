package sessionhost

import (
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"strings"
)

const (
	SelfTokenEnv       = "ARCHON_SESSION_SELF_TOKEN"
	LegacySelfTokenEnv = "CURATOR_SESSION_SELF_TOKEN"
)

var ErrAccessLocked = errors.New("access_locked")

type Features struct {
	AutoUnstuck        bool `json:"auto_unstuck"`
	AutoSupervisorHook bool `json:"auto_supervisor_hook"`
	GoalChain          bool `json:"goal_chain"`
	AgentSelfGoals     bool `json:"agent_self_goals"`
	WakeHooks          bool `json:"wake_hooks"`
	Reminders          bool `json:"reminders"`
	ModelSwitch        bool `json:"model_switch"`
	LiveModeSwitch     bool `json:"live_mode_switch"`
	ExternalAttach     bool `json:"external_attach"`
	ExternalPrompt     bool `json:"external_prompt"`
	ExternalGoals      bool `json:"external_goals"`
}

type GlobalConfig struct {
	DefaultAccess string   `json:"default_access"`
	MaxAccess     string   `json:"max_access"`
	Features      Features `json:"features"`
}

func DefaultFeaturesForAccess(access string) Features {
	if access == AccessLocked {
		return Features{
			AutoUnstuck:        true,
			AutoSupervisorHook: true,
			GoalChain:          true,
			AgentSelfGoals:     true,
			WakeHooks:          true,
			Reminders:          true,
			ModelSwitch:        true,
			LiveModeSwitch:     false,
			ExternalAttach:     false,
			ExternalPrompt:     false,
			ExternalGoals:      false,
		}
	}
	return Features{
		AutoUnstuck:        true,
		AutoSupervisorHook: true,
		GoalChain:          true,
		AgentSelfGoals:     true,
		WakeHooks:          true,
		Reminders:          true,
		ModelSwitch:        true,
		LiveModeSwitch:     true,
		ExternalAttach:     true,
		ExternalPrompt:     true,
		ExternalGoals:      true,
	}
}

func DefaultGlobalConfig() GlobalConfig {
	return GlobalConfig{
		DefaultAccess: AccessLocal,
		MaxAccess:     AccessRemote,
		Features:      DefaultFeaturesForAccess(AccessLocal),
	}
}

func LoadGlobalConfig(homeDir string) (GlobalConfig, error) {
	if homeDir == "" {
		homeDir = DefaultHomeDir()
	}
	cfg := DefaultGlobalConfig()
	path := filepath.Join(homeDir, "config.json")
	raw, err := os.ReadFile(path)
	if err != nil {
		if os.IsNotExist(err) {
			return cfg, nil
		}
		return cfg, err
	}
	if err := json.Unmarshal(raw, &cfg); err != nil {
		return cfg, err
	}
	if cfg.DefaultAccess == "" {
		cfg.DefaultAccess = AccessLocal
	}
	if cfg.MaxAccess == "" {
		cfg.MaxAccess = AccessRemote
	}
	return cfg, nil
}

func SaveGlobalConfig(homeDir string, cfg GlobalConfig) error {
	if homeDir == "" {
		homeDir = DefaultHomeDir()
	}
	if err := os.MkdirAll(homeDir, 0700); err != nil {
		return err
	}
	raw, err := json.MarshalIndent(cfg, "", "  ")
	if err != nil {
		return err
	}
	return os.WriteFile(filepath.Join(homeDir, "config.json"), append(raw, '\n'), 0600)
}

func accessRank(mode string) int {
	switch strings.ToLower(strings.TrimSpace(mode)) {
	case AccessLocked:
		return 1
	case "", AccessLocal:
		return 2
	case AccessRemote:
		return 3
	default:
		return -1
	}
}

// ResolveAccessAndFeatures merges the 2-level configuration (Global defaults + MaxAccess
// ceiling + per-session overrides) and enforces immutable lockdown restrictions.
func ResolveAccessAndFeatures(global GlobalConfig, requestedAccess string, override *Features) (string, Features, error) {
	if global.MaxAccess == "" {
		global.MaxAccess = AccessRemote
	}
	if global.DefaultAccess == "" {
		global.DefaultAccess = AccessLocal
	}
	mode := strings.ToLower(strings.TrimSpace(requestedAccess))
	if mode == "" {
		mode = global.DefaultAccess
	}
	rRank := accessRank(mode)
	mRank := accessRank(global.MaxAccess)
	if rRank < 0 || mRank < 0 {
		return "", Features{}, errors.New("unsupported_access_mode")
	}
	if rRank > mRank {
		return "", Features{}, errors.New("access_exceeds_global_ceiling")
	}
	feat := global.Features
	if (feat == Features{}) {
		feat = DefaultFeaturesForAccess(mode)
	}
	if override != nil {
		feat = *override
	}
	if mode == AccessLocked {
		feat.LiveModeSwitch = false
		feat.ExternalAttach = false
		feat.ExternalPrompt = false
		feat.ExternalGoals = false
		if override == nil {
			feat.AutoUnstuck = true
			feat.GoalChain = true
			feat.AgentSelfGoals = true
		}
	}
	return mode, feat, nil
}

func GenerateSelfToken() string {
	b := make([]byte, 16)
	_, _ = rand.Read(b)
	return hex.EncodeToString(b)
}
