package unstuck

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
	"time"
)

type ruleFile struct {
	Rules []Rule `json:"rules"`
}

func (e *Engine) reloadLocked(force bool) error {
	var custom []Rule
	if e.configPath != "" {
		info, err := os.Stat(e.configPath)
		if err != nil {
			if !os.IsNotExist(err) {
				return err
			}
			if !force && e.compiled != nil && e.lastModTime.IsZero() {
				return nil
			}
			e.lastModTime = time.Time{}
			e.lastSize = 0
		} else {
			if !force && e.compiled != nil && info.ModTime().Equal(e.lastModTime) && info.Size() == e.lastSize {
				return nil
			}
			raw, err := os.ReadFile(e.configPath)
			if err != nil {
				return err
			}
			custom, err = parseRules(e.configPath, raw)
			if err != nil {
				return err
			}
			e.lastModTime = info.ModTime()
			e.lastSize = info.Size()
		}
	} else if !force && e.compiled != nil {
		return nil
	}

	merged := mergeRules(BuiltinRules(), custom)
	compiled := make([]compiledRule, 0, len(merged))
	for _, r := range merged {
		if err := ValidateRule(r); err != nil {
			return err
		}
		re, err := regexp.Compile(r.Match)
		if err != nil {
			return err
		}
		compiled = append(compiled, compiledRule{rule: r, re: re})
	}
	e.compiled = compiled
	return nil
}

func mergeRules(builtins, custom []Rule) []Rule {
	out := make([]Rule, 0, len(builtins)+len(custom))
	indexByID := make(map[string]int, len(builtins)+len(custom))
	for _, r := range builtins {
		indexByID[r.ID] = len(out)
		out = append(out, r)
	}
	for _, r := range custom {
		r.Builtin = false
		if idx, ok := indexByID[r.ID]; ok {
			out[idx] = r
		} else {
			indexByID[r.ID] = len(out)
			out = append(out, r)
		}
	}
	return out
}

func parseRules(path string, raw []byte) ([]Rule, error) {
	trimmed := bytes.TrimSpace(raw)
	if len(trimmed) == 0 {
		return nil, nil
	}
	isJSON := strings.HasSuffix(strings.ToLower(path), ".json") || trimmed[0] == '{' || (trimmed[0] == '[' && !bytes.HasPrefix(trimmed, []byte("[[")))
	if isJSON {
		if trimmed[0] == '[' {
			var rules []Rule
			if err := json.Unmarshal(trimmed, &rules); err != nil {
				return nil, err
			}
			return rules, nil
		}
		var rf ruleFile
		if err := json.Unmarshal(trimmed, &rf); err != nil {
			return nil, err
		}
		return rf.Rules, nil
	}
	return parseTOML(string(trimmed))
}

func parseTOML(src string) ([]Rule, error) {
	var rules []Rule
	var cur *Rule
	for _, rawLine := range strings.Split(src, "\n") {
		line := strings.TrimSpace(rawLine)
		if line == "" || strings.HasPrefix(line, "#") {
			continue
		}
		if line == "[[rules]]" {
			if cur != nil {
				rules = append(rules, *cur)
			}
			cur = &Rule{}
			continue
		}
		if cur == nil {
			continue
		}
		eq := strings.IndexByte(line, '=')
		if eq < 0 {
			return nil, errors.New("invalid_toml_line")
		}
		key := strings.TrimSpace(line[:eq])
		val := strings.TrimSpace(line[eq+1:])
		switch key {
		case "id":
			s, err := unquoteTOML(val)
			if err != nil {
				return nil, err
			}
			cur.ID = s
		case "harness":
			s, err := unquoteTOML(val)
			if err != nil {
				return nil, err
			}
			cur.Harness = s
		case "match":
			s, err := unquoteTOML(val)
			if err != nil {
				return nil, err
			}
			cur.Match = s
		case "action":
			s, err := unquoteTOML(val)
			if err != nil {
				return nil, err
			}
			cur.Action = s
		case "payload":
			s, err := unquoteTOML(val)
			if err != nil {
				return nil, err
			}
			cur.Payload = s
		case "cooldown_ms":
			n, err := strconv.ParseInt(val, 10, 64)
			if err != nil {
				return nil, err
			}
			cur.CooldownMs = n
		case "max_retries":
			n, err := strconv.Atoi(val)
			if err != nil {
				return nil, err
			}
			cur.MaxRetries = n
		case "notify_supervisor":
			b, err := strconv.ParseBool(val)
			if err != nil {
				return nil, err
			}
			cur.NotifySupervisor = b
		case "match_when_modal":
			b, err := strconv.ParseBool(val)
			if err != nil {
				return nil, err
			}
			cur.MatchWhenModal = b
		case "suggested_action":
			s, err := unquoteTOML(val)
			if err != nil {
				return nil, err
			}
			cur.SuggestedAction = s
		}
	}
	if cur != nil {
		rules = append(rules, *cur)
	}
	return rules, nil
}

func unquoteTOML(v string) (string, error) {
	if len(v) >= 2 && v[0] == '\'' && v[len(v)-1] == '\'' {
		return v[1 : len(v)-1], nil
	}
	if len(v) >= 2 && v[0] == '"' && v[len(v)-1] == '"' {
		return strconv.Unquote(v)
	}
	return v, nil
}

func formatTOML(rules []Rule) []byte {
	var b strings.Builder
	for i, r := range rules {
		if i > 0 {
			b.WriteByte('\n')
		}
		b.WriteString("[[rules]]\n")
		fmt.Fprintf(&b, "id = %s\n", strconv.Quote(r.ID))
		fmt.Fprintf(&b, "harness = %s\n", strconv.Quote(r.Harness))
		fmt.Fprintf(&b, "match = %s\n", strconv.Quote(r.Match))
		fmt.Fprintf(&b, "action = %s\n", strconv.Quote(r.Action))
		fmt.Fprintf(&b, "payload = %s\n", strconv.Quote(r.Payload))
		fmt.Fprintf(&b, "cooldown_ms = %d\n", r.CooldownMs)
		fmt.Fprintf(&b, "max_retries = %d\n", r.MaxRetries)
		if r.NotifySupervisor {
			b.WriteString("notify_supervisor = true\n")
		}
		if r.MatchWhenModal {
			b.WriteString("match_when_modal = true\n")
		}
		if r.SuggestedAction != "" {
			fmt.Fprintf(&b, "suggested_action = %s\n", strconv.Quote(r.SuggestedAction))
		}
	}
	return []byte(b.String())
}

func AddRule(path string, r Rule) error {
	if path == "" {
		path = DefaultConfigPath()
	}
	if path == "" {
		return errors.New("missing_unstuck_config_path")
	}
	if err := ValidateRule(r); err != nil {
		return err
	}
	var existing []Rule
	if raw, err := os.ReadFile(path); err == nil {
		existing, err = parseRules(path, raw)
		if err != nil {
			return err
		}
	} else if !os.IsNotExist(err) {
		return err
	}
	replaced := false
	for i := range existing {
		if existing[i].ID == r.ID {
			existing[i] = r
			replaced = true
			break
		}
	}
	if !replaced {
		existing = append(existing, r)
	}
	if err := os.MkdirAll(filepath.Dir(path), 0700); err != nil {
		return err
	}
	var out []byte
	if strings.HasSuffix(strings.ToLower(path), ".json") {
		var err error
		out, err = json.MarshalIndent(ruleFile{Rules: existing}, "", "  ")
		if err != nil {
			return err
		}
		out = append(out, '\n')
	} else {
		out = formatTOML(existing)
	}
	return os.WriteFile(path, out, 0600)
}
