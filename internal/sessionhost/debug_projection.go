package sessionhost

import (
	"bytes"
	"encoding/json"
	"io"
)

// DebugPayloadEnvelope validates that frame is a single JSON object within
// CodexMaxFrame bytes with unique object keys, a non-empty method, and neither
// result nor error fields.
func DebugPayloadEnvelope(frame []byte) bool {
	if len(frame) == 0 || len(frame) > CodexMaxFrame || !json.Valid(frame) {
		return false
	}
	trimmed := bytes.TrimSpace(frame)
	if len(trimmed) == 0 || trimmed[0] != '{' || !jsonUniqueKeys(frame) {
		return false
	}
	var e struct {
		Method string          `json:"method"`
		Result json.RawMessage `json:"result"`
		Error  json.RawMessage `json:"error"`
	}
	return json.Unmarshal(frame, &e) == nil && e.Method != "" && len(e.Result) == 0 && len(e.Error) == 0
}

func jsonUniqueKeys(b []byte) bool {
	d := json.NewDecoder(bytes.NewReader(b))
	var value func(int) bool
	value = func(depth int) bool {
		if depth > 32 {
			return false
		}
		t, err := d.Token()
		if err != nil {
			return false
		}
		switch t {
		case json.Delim('{'):
			seen := make(map[string]bool)
			for d.More() {
				k, err := d.Token()
				if err != nil {
					return false
				}
				s, ok := k.(string)
				if !ok || seen[s] {
					return false
				}
				seen[s] = true
				if !value(depth + 1) {
					return false
				}
			}
			end, err := d.Token()
			return err == nil && end == json.Delim('}')
		case json.Delim('['):
			for d.More() {
				if !value(depth + 1) {
					return false
				}
			}
			end, err := d.Token()
			return err == nil && end == json.Delim(']')
		}
		_, delim := t.(json.Delim)
		return !delim
	}
	if !value(0) {
		return false
	}
	_, err := d.Token()
	return err == io.EOF
}

// These are presentation-only, fixture-qualified families. No field acquires
// native response authority. In particular, never retain a raw params/result,
// map, or unknown nested member, even on a recognized method.
type debugPayload struct {
	Method string             `json:"method"`
	ID     json.RawMessage    `json:"id,omitempty"`
	Params debugPayloadParams `json:"params"`
}
type debugPayloadParams struct {
	Thread    string            `json:"threadId"`
	Turn      string            `json:"turnId"`
	ItemID    string            `json:"itemId,omitempty"`
	Delta     *string           `json:"delta,omitempty"`
	Item      *debugPayloadItem `json:"item,omitempty"`
	Questions []debugQuestion   `json:"questions,omitempty"`
}
type debugPayloadItem struct {
	ID       string        `json:"id"`
	Type     string        `json:"type"`
	Text     *string       `json:"text,omitempty"`
	Command  *string       `json:"command,omitempty"`
	Output   *string       `json:"aggregatedOutput,omitempty"`
	ExitCode *int          `json:"exitCode,omitempty"`
	Changes  []debugChange `json:"changes,omitempty"`
}
type debugChange struct {
	Path string `json:"path"`
	Diff string `json:"diff"`
}
type debugQuestion struct {
	ID       string        `json:"id"`
	Header   string        `json:"header"`
	Question string        `json:"question"`
	Options  []debugOption `json:"options"`
}
type debugOption struct {
	Label       string `json:"label"`
	Description string `json:"description"`
}

func debugProject(frame []byte) (kind, thread, turn string, payload []byte) {
	diagnostic := func() (string, string, string, []byte) {
		return "diagnostic", "", "", []byte(`{"diagnostic":"unqualified_payload"}`)
	}
	if !DebugPayloadEnvelope(frame) {
		return diagnostic()
	}
	var in debugPayload
	if json.Unmarshal(frame, &in) != nil {
		return diagnostic()
	}
	p := in.Params
	if !scalar.MatchString(p.Thread) || !scalar.MatchString(p.Turn) {
		return diagnostic()
	}
	out := debugPayload{Method: in.Method, Params: debugPayloadParams{Thread: p.Thread, Turn: p.Turn}}
	kind = "structured_payload"
	switch in.Method {
	case "item/agentMessage/delta", "item/commandExecution/outputDelta", "item/fileChange/outputDelta":
		if len(in.ID) != 0 || !scalar.MatchString(p.ItemID) || p.Delta == nil {
			return diagnostic()
		}
		out.Params.ItemID, out.Params.Delta = p.ItemID, p.Delta
	case "item/started", "item/completed":
		if len(in.ID) != 0 || p.Item == nil || !scalar.MatchString(p.Item.ID) {
			return diagnostic()
		}
		item := &debugPayloadItem{ID: p.Item.ID, Type: p.Item.Type}
		switch item.Type {
		case "agentMessage":
			if p.Item.Text == nil {
				return diagnostic()
			}
			item.Text = p.Item.Text
		case "commandExecution":
			if p.Item.Command == nil {
				return diagnostic()
			}
			item.Command, item.Output, item.ExitCode = p.Item.Command, p.Item.Output, p.Item.ExitCode
		case "fileChange":
			if len(p.Item.Changes) == 0 || len(p.Item.Changes) > 64 {
				return diagnostic()
			}
			item.Changes = p.Item.Changes
		default:
			return diagnostic()
		}
		out.Params.Item = item
	case "item/tool/requestUserInput":
		var id uint64
		if json.Unmarshal(in.ID, &id) != nil || id == 0 || !scalar.MatchString(p.ItemID) || len(p.Questions) == 0 || len(p.Questions) > 16 {
			return diagnostic()
		}
		for _, q := range p.Questions {
			if !scalar.MatchString(q.ID) || q.Question == "" || len(q.Options) == 0 || len(q.Options) > 32 {
				return diagnostic()
			}
			for _, o := range q.Options {
				if o.Label == "" {
					return diagnostic()
				}
			}
		}
		// Re-encode the scalar ID; do not preserve even its original wire encoding.
		out.ID, _ = json.Marshal(id)
		out.Params.ItemID, out.Params.Questions = p.ItemID, p.Questions
		kind = "protocol_interaction"
	default:
		return diagnostic()
	}
	payload, err := json.Marshal(out)
	if err != nil {
		return diagnostic()
	}
	return kind, p.Thread, p.Turn, payload
}
