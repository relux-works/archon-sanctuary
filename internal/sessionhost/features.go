package sessionhost

import (
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"strconv"
	"strings"
)

const (
	SelfTokenEnv       = "HALIGWARD_SESSION_SELF_TOKEN"
	ArchonSelfTokenEnv = "ARCHON_SESSION_SELF_TOKEN"
	LegacySelfTokenEnv = "CURATOR_SESSION_SELF_TOKEN"
)

var ErrAccessLocked = errors.New("access_locked")

type Features struct {
	AutoUnstuck                bool   `json:"auto_unstuck"`
	AutoSupervisorHook         bool   `json:"auto_supervisor_hook"`
	GoalChain                  bool   `json:"goal_chain"`
	AgentSelfGoals             bool   `json:"agent_self_goals"`
	WakeHooks                  bool   `json:"wake_hooks"`
	Reminders                  bool   `json:"reminders"`
	ModelSwitch                bool   `json:"model_switch"`
	LiveModeSwitch             bool   `json:"live_mode_switch"`
	ExternalAttach             bool   `json:"external_attach"`
	ExternalPrompt             bool   `json:"external_prompt"`
	ExternalGoals              bool   `json:"external_goals"`
	InteractiveBackend         string `json:"interactive_backend,omitempty"`
	InteractiveScrollbackLines int    `json:"interactive_scrollback_lines,omitempty"`
	InteractiveScrollMode      string `json:"interactive_scroll_mode,omitempty"`
	InteractiveDetachKey       string `json:"interactive_detach_key,omitempty"`
}

type GlobalConfig struct {
	DefaultAccess string   `json:"default_access"`
	MaxAccess     string   `json:"max_access"`
	Features      Features `json:"features"`
}

func DefaultFeaturesForAccess(access string) Features {
	if access == AccessLocked {
		return Features{
			AutoUnstuck:                true,
			AutoSupervisorHook:         true,
			GoalChain:                  true,
			AgentSelfGoals:             true,
			WakeHooks:                  true,
			Reminders:                  true,
			ModelSwitch:                true,
			LiveModeSwitch:             false,
			ExternalAttach:             false,
			ExternalPrompt:             false,
			ExternalGoals:              false,
			InteractiveBackend:         BackendNative,
			InteractiveScrollbackLines: DefaultInteractiveScrollbackLines,
			InteractiveScrollMode:      ScrollModeNative,
			InteractiveDetachKey:       DefaultInteractiveDetachKey,
		}
	}
	return Features{
		AutoUnstuck:                true,
		AutoSupervisorHook:         true,
		GoalChain:                  true,
		AgentSelfGoals:             true,
		WakeHooks:                  true,
		Reminders:                  true,
		ModelSwitch:                true,
		LiveModeSwitch:             true,
		ExternalAttach:             true,
		ExternalPrompt:             true,
		ExternalGoals:              true,
		InteractiveBackend:         BackendNative,
		InteractiveScrollbackLines: DefaultInteractiveScrollbackLines,
		InteractiveScrollMode:      ScrollModeNative,
		InteractiveDetachKey:       DefaultInteractiveDetachKey,
	}
}

func normalizeInteractiveFeatures(f *Features) error {
	if b, err := ValidInteractiveBackend(f.InteractiveBackend); err != nil {
		return err
	} else {
		f.InteractiveBackend = b
	}
	if lines, err := ValidInteractiveScrollbackLines(f.InteractiveScrollbackLines); err != nil {
		return err
	} else {
		f.InteractiveScrollbackLines = lines
	}
	if mode, err := ValidInteractiveScrollMode(f.InteractiveScrollMode); err != nil {
		return err
	} else {
		f.InteractiveScrollMode = mode
	}
	if key, err := ValidInteractiveDetachKey(f.InteractiveDetachKey); err != nil {
		return err
	} else {
		f.InteractiveDetachKey = key
	}
	return nil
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
	if err := normalizeInteractiveFeatures(&cfg.Features); err != nil {
		return cfg, err
	}
	return cfg, nil
}

// GetGlobalFeature returns the value of a named feature key in GlobalConfig.
func GetGlobalFeature(cfg GlobalConfig, key string) (any, error) {
	switch strings.ToLower(strings.TrimSpace(key)) {
	case "interactive_backend":
		return ValidInteractiveBackend(cfg.Features.InteractiveBackend)
	case "interactive_scrollback_lines":
		return ValidInteractiveScrollbackLines(cfg.Features.InteractiveScrollbackLines)
	case "interactive_scroll_mode":
		return ValidInteractiveScrollMode(cfg.Features.InteractiveScrollMode)
	case "interactive_detach_key":
		return ValidInteractiveDetachKey(cfg.Features.InteractiveDetachKey)
	case "auto_unstuck":
		return cfg.Features.AutoUnstuck, nil
	case "auto_supervisor_hook":
		return cfg.Features.AutoSupervisorHook, nil
	case "goal_chain":
		return cfg.Features.GoalChain, nil
	case "agent_self_goals":
		return cfg.Features.AgentSelfGoals, nil
	case "wake_hooks":
		return cfg.Features.WakeHooks, nil
	case "reminders":
		return cfg.Features.Reminders, nil
	case "model_switch":
		return cfg.Features.ModelSwitch, nil
	case "live_mode_switch":
		return cfg.Features.LiveModeSwitch, nil
	case "external_attach":
		return cfg.Features.ExternalAttach, nil
	case "external_prompt":
		return cfg.Features.ExternalPrompt, nil
	case "external_goals":
		return cfg.Features.ExternalGoals, nil
	default:
		return nil, errors.New("unsupported_feature_key")
	}
}

// SetGlobalFeature validates and persists a declarative feature toggle in
// `<homeDir>/config.json`. Invalid keys or values fail closed.
func SetGlobalFeature(homeDir, key, value string) (GlobalConfig, error) {
	cfg, err := LoadGlobalConfig(homeDir)
	if err != nil {
		return GlobalConfig{}, err
	}
	k := strings.ToLower(strings.TrimSpace(key))
	v := strings.TrimSpace(value)
	switch k {
	case "interactive_backend":
		if v == "" {
			return GlobalConfig{}, errors.New("unsupported_interactive_backend")
		}
		norm, err := ValidInteractiveBackend(v)
		if err != nil {
			return GlobalConfig{}, err
		}
		cfg.Features.InteractiveBackend = norm
	case "interactive_scrollback_lines":
		n, err := strconv.Atoi(v)
		if err != nil || n <= 0 {
			return GlobalConfig{}, errors.New("unsupported_interactive_scrollback_lines")
		}
		norm, err := ValidInteractiveScrollbackLines(n)
		if err != nil {
			return GlobalConfig{}, err
		}
		cfg.Features.InteractiveScrollbackLines = norm
	case "interactive_scroll_mode":
		if v == "" {
			return GlobalConfig{}, errors.New("unsupported_interactive_scroll_mode")
		}
		norm, err := ValidInteractiveScrollMode(v)
		if err != nil {
			return GlobalConfig{}, err
		}
		cfg.Features.InteractiveScrollMode = norm
	case "interactive_detach_key":
		if v == "" {
			return GlobalConfig{}, errors.New("invalid_detach_key")
		}
		norm, err := ValidInteractiveDetachKey(v)
		if err != nil {
			return GlobalConfig{}, err
		}
		cfg.Features.InteractiveDetachKey = norm
	default:
		b, err := strconv.ParseBool(v)
		if err != nil {
			return GlobalConfig{}, errors.New("invalid_feature_value")
		}
		switch k {
		case "auto_unstuck":
			cfg.Features.AutoUnstuck = b
		case "auto_supervisor_hook":
			cfg.Features.AutoSupervisorHook = b
		case "goal_chain":
			cfg.Features.GoalChain = b
		case "agent_self_goals":
			cfg.Features.AgentSelfGoals = b
		case "wake_hooks":
			cfg.Features.WakeHooks = b
		case "reminders":
			cfg.Features.Reminders = b
		case "model_switch":
			cfg.Features.ModelSwitch = b
		case "live_mode_switch":
			cfg.Features.LiveModeSwitch = b
		case "external_attach":
			cfg.Features.ExternalAttach = b
		case "external_prompt":
			cfg.Features.ExternalPrompt = b
		case "external_goals":
			cfg.Features.ExternalGoals = b
		default:
			return GlobalConfig{}, errors.New("unsupported_feature_key")
		}
	}
	if err := SaveGlobalConfig(homeDir, cfg); err != nil {
		return GlobalConfig{}, err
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
		prevBackend := feat.InteractiveBackend
		prevLines := feat.InteractiveScrollbackLines
		prevScroll := feat.InteractiveScrollMode
		prevDetach := feat.InteractiveDetachKey
		feat = *override
		if feat.InteractiveBackend == "" {
			feat.InteractiveBackend = prevBackend
		}
		if feat.InteractiveScrollbackLines == 0 {
			feat.InteractiveScrollbackLines = prevLines
		}
		if feat.InteractiveScrollMode == "" {
			feat.InteractiveScrollMode = prevScroll
		}
		if feat.InteractiveDetachKey == "" {
			feat.InteractiveDetachKey = prevDetach
		}
	}
	if err := normalizeInteractiveFeatures(&feat); err != nil {
		return "", Features{}, err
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
