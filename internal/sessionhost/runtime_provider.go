package sessionhost

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"time"
	"unicode"
	"unicode/utf8"

	ap "github.com/relux-works/haligward-sanctuary/internal/sessiondriver"
)

const (
	RuntimeProviderProtocol          = "runtime-provider/v1"
	RuntimeProviderEnvVar            = "HALIGWARD_RUNTIME_PROVIDER"
	DefaultRuntimeProviderExecutable = "haligward-pantheon"

	// Well-known protocol driver identifiers and bounds exchanged across the
	// runtime-provider/v1 subprocess boundary.
	ClaudeDriverName     = "claude-stream-json"
	CodexYoloPolicy      = "yolo"
	CodexObservedRelease = "0.167.0"
	CodexMaxFrame        = 64 * 1024

	maxRuntimeProviderResponseBytes = 1024 * 1024 // 1 MiB bounded response cap
	defaultRuntimeProviderTimeout   = 30 * time.Second
)

// CapabilityDriftSeverity classifies a capability-drift finding returned by a
// runtime-provider/v1 executable.
type CapabilityDriftSeverity string

const (
	CapabilityDriftOK    CapabilityDriftSeverity = "ok"
	CapabilityDriftWarn  CapabilityDriftSeverity = "warn"
	CapabilityDriftError CapabilityDriftSeverity = "error"
)

// CapabilityVersionWindow describes one harness's sliding release window.
type CapabilityVersionWindow struct {
	System              string `json:"system"`
	CurrentRelease      string `json:"current_release"`
	MinWindowRelease    string `json:"min_window_release"`
	FeatureFloorRelease string `json:"feature_floor_release"`
	MaxReleaseExclusive string `json:"max_release_exclusive"`
}

// CapabilityDriftFinding describes a specific version, flag, subcommand, or schema drift.
type CapabilityDriftFinding struct {
	Code     string                  `json:"code"`
	Severity CapabilityDriftSeverity `json:"severity"`
	Detail   string                  `json:"detail"`
	Hint     string                  `json:"hint,omitempty"`
}

// CapabilityHarnessReport records the capability-drift probe outcome for one harness CLI.
type CapabilityHarnessReport struct {
	System          string                   `json:"system"`
	Installed       bool                     `json:"installed"`
	Binary          string                   `json:"binary,omitempty"`
	DetectedRelease string                   `json:"detected_release,omitempty"`
	Window          CapabilityVersionWindow  `json:"window"`
	Status          CapabilityDriftSeverity  `json:"status"`
	CheckedFlags    []string                 `json:"checked_flags,omitempty"`
	CheckedSubcmds  []string                 `json:"checked_subcommands,omitempty"`
	MissingFlags    []string                 `json:"missing_flags,omitempty"`
	Findings        []CapabilityDriftFinding `json:"findings"`
}

// CapabilityDriftReport aggregates capability-drift checks across one or more harnesses.
type CapabilityDriftReport struct {
	CheckedAt  string                    `json:"checked_at"`
	Healthy    bool                      `json:"healthy"`
	ErrorCount int                       `json:"error_count"`
	WarnCount  int                       `json:"warn_count"`
	Harnesses  []CapabilityHarnessReport `json:"harnesses"`
}

// RenderCapabilityDriftReport formats a concise human-readable capability-drift report.
func RenderCapabilityDriftReport(rep CapabilityDriftReport) string {
	var b strings.Builder
	state := "OK"
	if rep.ErrorCount > 0 {
		state = "DRIFT"
	} else if rep.WarnCount > 0 {
		state = "WARN"
	}
	fmt.Fprintf(&b, "Pantheon CLI Capability Doctor: %s (errors=%d warnings=%d)\n", state, rep.ErrorCount, rep.WarnCount)
	for _, hr := range rep.Harnesses {
		if !hr.Installed {
			fmt.Fprintf(&b, "  [SKIP] %-12s not installed on PATH (window [%s..%s], <%s)\n",
				hr.System, hr.Window.MinWindowRelease, hr.Window.CurrentRelease, hr.Window.MaxReleaseExclusive)
			continue
		}
		tag := strings.ToUpper(string(hr.Status))
		fmt.Fprintf(&b, "  [%s] %-12s release=%s binary=%s flags_checked=%d (window [%s..%s], <%s)\n",
			tag, hr.System, hr.DetectedRelease, hr.Binary, len(hr.CheckedFlags),
			hr.Window.MinWindowRelease, hr.Window.CurrentRelease, hr.Window.MaxReleaseExclusive)
		for _, f := range hr.Findings {
			fmt.Fprintf(&b, "         [%s] %s: %s\n", strings.ToUpper(string(f.Severity)), f.Code, f.Detail)
			if f.Hint != "" {
				fmt.Fprintf(&b, "           hint: %s\n", f.Hint)
			}
		}
	}
	return b.String()
}

// RuntimeProviderError is a typed fail-closed error from the runtime-provider/v1 boundary.
type RuntimeProviderError struct {
	Code    string
	Message string
	Err     error
}

func (e *RuntimeProviderError) Error() string {
	if e.Message != "" && e.Message != e.Code {
		return e.Code + ": " + e.Message
	}
	return e.Code
}

func (e *RuntimeProviderError) Unwrap() error { return e.Err }

func runtimeProviderErrorCode(err error) string {
	var pe *RuntimeProviderError
	if errors.As(err, &pe) && pe.Code != "" {
		return pe.Code
	}
	return "runtime_provider_exec_failed"
}

type haligwardProviderConfig struct {
	Executable     string            `json:"executable"`
	Args           []string          `json:"args,omitempty"`
	TimeoutSeconds int               `json:"timeout_seconds,omitempty"`
	Env            map[string]string `json:"env,omitempty"`
	Enabled        *bool             `json:"enabled,omitempty"`
}

type resolvedRuntimeProvider struct {
	Executable string
	Args       []string
	Timeout    time.Duration
	Env        map[string]string
}

// RuntimeProvider invokes an external runtime-provider/v1 executable across a
// closed subprocess boundary (zero shell interpolation, bounded 1 MiB I/O).
type RuntimeProvider struct {
	ExecutableOverride string
	Timeout            time.Duration
}

// NewRuntimeProvider constructs a RuntimeProvider with an optional explicit
// executable path/name override.
func NewRuntimeProvider(executableOverride string) *RuntimeProvider {
	return &RuntimeProvider{ExecutableOverride: strings.TrimSpace(executableOverride)}
}

func lookupEnvSliceOrOS(env []string, key string) (string, bool) {
	prefix := key + "="
	for i := len(env) - 1; i >= 0; i-- {
		if strings.HasPrefix(env[i], prefix) {
			return strings.TrimPrefix(env[i], prefix), true
		}
	}
	return os.LookupEnv(key)
}

func resolveHaligwardConfigPath(env []string) string {
	for _, key := range []string{"HALIGWARD_CONFIG", "ARCHON_CONFIG", "CURATOR_CONFIG"} {
		if v, ok := lookupEnvSliceOrOS(env, key); ok && strings.TrimSpace(v) != "" {
			return strings.TrimSpace(v)
		}
	}
	for _, key := range []string{"HALIGWARD_HOME", "ARCHON_HOME", "CURATOR_HOME"} {
		if v, ok := lookupEnvSliceOrOS(env, key); ok && strings.TrimSpace(v) != "" {
			return filepath.Join(strings.TrimSpace(v), "config.json")
		}
	}
	home, ok := lookupEnvSliceOrOS(env, "HOME")
	if !ok || strings.TrimSpace(home) == "" {
		home, _ = os.UserHomeDir()
	}
	if strings.TrimSpace(home) == "" {
		return ""
	}
	primary := filepath.Join(home, ".haligward", "config.json")
	if _, err := os.Stat(primary); err == nil {
		return primary
	}
	for _, legacy := range []string{".archon", ".curator"} {
		cand := filepath.Join(home, legacy, "config.json")
		if _, err := os.Stat(cand); err == nil {
			return cand
		}
	}
	return primary
}

func loadRuntimeProviderConfig(env []string) (haligwardProviderConfig, bool, error) {
	cfgPath := resolveHaligwardConfigPath(env)
	if cfgPath == "" {
		return haligwardProviderConfig{}, false, nil
	}
	raw, err := os.ReadFile(cfgPath)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return haligwardProviderConfig{}, false, nil
		}
		return haligwardProviderConfig{}, false, err
	}
	var doc struct {
		Providers map[string]haligwardProviderConfig `json:"providers"`
	}
	if err := json.Unmarshal(raw, &doc); err != nil {
		return haligwardProviderConfig{}, false, err
	}
	pc, ok := doc.Providers["runtime_provider"]
	return pc, ok, nil
}

func validateRuntimeProviderExecutable(exe string) error {
	if !utf8.ValidString(exe) || exe == "" || strings.TrimSpace(exe) != exe || utf8.RuneCountInString(exe) > 512 {
		return errors.New("executable must be a non-empty trimmed path or command name")
	}
	for _, r := range exe {
		if r == 0 || unicode.IsControl(r) {
			return errors.New("control characters are forbidden in executable")
		}
		if strings.ContainsRune(";&|`$<>\"'*?[]{}()!\n\r", r) {
			return errors.New("shell metacharacters are forbidden in executable")
		}
	}
	for _, seg := range strings.Split(filepath.ToSlash(exe), "/") {
		if seg == ".." {
			return errors.New("parent directory traversal (..) is forbidden in executable")
		}
	}
	return nil
}

func resolveExecutableBinary(exe string, env []string) (string, error) {
	if strings.ContainsRune(exe, os.PathSeparator) || filepath.IsAbs(exe) {
		info, err := os.Stat(exe)
		if err != nil {
			return "", err
		}
		if info.IsDir() || info.Mode()&0o111 == 0 {
			return "", fmt.Errorf("%s is not executable", exe)
		}
		return exe, nil
	}
	if found, err := exec.LookPath(exe); err == nil && found != "" {
		return found, nil
	}
	home, ok := lookupEnvSliceOrOS(env, "HOME")
	if !ok || strings.TrimSpace(home) == "" {
		home, _ = os.UserHomeDir()
	}
	if strings.TrimSpace(home) != "" {
		cand := filepath.Join(home, ".local", "bin", exe)
		if info, err := os.Stat(cand); err == nil && !info.IsDir() && info.Mode()&0o111 != 0 {
			return cand, nil
		}
	}
	return "", exec.ErrNotFound
}

func (p *RuntimeProvider) resolve(env []string) (resolvedRuntimeProvider, error) {
	exe := DefaultRuntimeProviderExecutable
	timeout := defaultRuntimeProviderTimeout
	if p != nil && p.Timeout > 0 {
		timeout = p.Timeout
	}
	var prefixArgs []string
	var envMap map[string]string

	override := ""
	if p != nil {
		override = strings.TrimSpace(p.ExecutableOverride)
	}
	envOverride, _ := lookupEnvSliceOrOS(env, RuntimeProviderEnvVar)
	envOverride = strings.TrimSpace(envOverride)

	pc, hasCfg, cfgErr := loadRuntimeProviderConfig(env)
	if cfgErr == nil && hasCfg {
		if pc.Enabled != nil && !*pc.Enabled && override == "" && envOverride == "" {
			return resolvedRuntimeProvider{}, &RuntimeProviderError{
				Code:    "runtime_provider_disabled",
				Message: "runtime_provider is disabled in haligward configuration",
			}
		}
		if strings.TrimSpace(pc.Executable) != "" {
			exe = strings.TrimSpace(pc.Executable)
		}
		prefixArgs = slices.Clone(pc.Args)
		if (p == nil || p.Timeout <= 0) && pc.TimeoutSeconds > 0 && pc.TimeoutSeconds <= 300 {
			timeout = time.Duration(pc.TimeoutSeconds) * time.Second
		}
		if len(pc.Env) > 0 {
			envMap = make(map[string]string, len(pc.Env))
			for k, v := range pc.Env {
				envMap[k] = v
			}
		}
	}

	if envOverride != "" {
		exe = envOverride
		prefixArgs = nil
	}
	if override != "" {
		exe = override
		prefixArgs = nil
	}
	if err := validateRuntimeProviderExecutable(exe); err != nil {
		return resolvedRuntimeProvider{}, &RuntimeProviderError{
			Code:    "runtime_provider_unavailable",
			Message: err.Error(),
			Err:     err,
		}
	}
	binPath, err := resolveExecutableBinary(exe, env)
	if err != nil {
		return resolvedRuntimeProvider{}, &RuntimeProviderError{
			Code:    "runtime_provider_unavailable",
			Message: fmt.Sprintf("runtime provider executable %q not found", exe),
			Err:     err,
		}
	}
	return resolvedRuntimeProvider{
		Executable: binPath,
		Args:       prefixArgs,
		Timeout:    timeout,
		Env:        envMap,
	}, nil
}

type boundedBuffer struct {
	buf   bytes.Buffer
	limit int
}

func (b *boundedBuffer) Write(p []byte) (int, error) {
	rem := b.limit - b.buf.Len()
	if rem <= 0 {
		return len(p), nil
	}
	if len(p) > rem {
		_, _ = b.buf.Write(p[:rem])
		return len(p), nil
	}
	return b.buf.Write(p)
}

func (b *boundedBuffer) Bytes() []byte { return b.buf.Bytes() }

// Drift invokes `<provider> drift [--harness <h>] [--strict]` and returns the
// decoded CapabilityDriftReport. Fails closed on unavailable/disabled provider,
// non-JSON output, or protocol mismatch.
func (p *RuntimeProvider) Drift(ctx context.Context, harness string, strict bool, env []string) (CapabilityDriftReport, error) {
	if ctx == nil {
		ctx = context.Background()
	}
	resolved, err := p.resolve(env)
	if err != nil {
		return CapabilityDriftReport{}, err
	}
	cctx, cancel := context.WithTimeout(ctx, resolved.Timeout)
	defer cancel()

	argv := make([]string, 0, len(resolved.Args)+4)
	argv = append(argv, resolved.Args...)
	argv = append(argv, "drift")
	if h := strings.TrimSpace(harness); h != "" {
		argv = append(argv, "--harness", h)
	}
	if strict {
		argv = append(argv, "--strict")
	}

	cmd := exec.CommandContext(cctx, resolved.Executable, argv...) // #nosec G204 -- explicit validated argv without shell
	cmdEnv := slices.Clone(env)
	if len(cmdEnv) == 0 {
		cmdEnv = os.Environ()
	}
	for k, v := range resolved.Env {
		cmdEnv = append(cmdEnv, k+"="+v)
	}
	cmd.Env = cmdEnv

	var outBuf, errBuf boundedBuffer
	outBuf.limit = maxRuntimeProviderResponseBytes
	errBuf.limit = maxRuntimeProviderResponseBytes
	cmd.Stdout = &outBuf
	cmd.Stderr = &errBuf

	runErr := cmd.Run()
	if runErr != nil && errors.Is(cctx.Err(), context.DeadlineExceeded) {
		return CapabilityDriftReport{}, &RuntimeProviderError{
			Code:    "runtime_provider_timeout",
			Message: fmt.Sprintf("drift timed out after %s", resolved.Timeout),
			Err:     runErr,
		}
	}

	rawOut := bytes.TrimSpace(outBuf.Bytes())
	if len(rawOut) == 0 {
		if runErr != nil {
			msg := strings.TrimSpace(string(errBuf.Bytes()))
			if msg == "" {
				msg = runErr.Error()
			}
			return CapabilityDriftReport{}, &RuntimeProviderError{
				Code:    "runtime_provider_exec_failed",
				Message: msg,
				Err:     runErr,
			}
		}
		return CapabilityDriftReport{}, &RuntimeProviderError{
			Code:    "runtime_provider_invalid_response",
			Message: "empty drift stdout",
		}
	}

	var envResp struct {
		Protocol string                 `json:"protocol"`
		Provider string                 `json:"provider"`
		Report   *CapabilityDriftReport `json:"report"`
		Error    *struct {
			Code    string `json:"code"`
			Message string `json:"message"`
		} `json:"error"`
	}
	if uerr := json.Unmarshal(rawOut, &envResp); uerr != nil {
		return CapabilityDriftReport{}, &RuntimeProviderError{
			Code:    "runtime_provider_invalid_response",
			Message: fmt.Sprintf("malformed drift JSON: %v", uerr),
			Err:     uerr,
		}
	}
	if envResp.Protocol != RuntimeProviderProtocol {
		return CapabilityDriftReport{}, &RuntimeProviderError{
			Code:    "runtime_provider_invalid_response",
			Message: fmt.Sprintf("unexpected protocol %q (want %q)", envResp.Protocol, RuntimeProviderProtocol),
		}
	}
	if envResp.Error != nil && envResp.Error.Code != "" {
		return CapabilityDriftReport{}, &RuntimeProviderError{
			Code:    envResp.Error.Code,
			Message: envResp.Error.Message,
			Err:     runErr,
		}
	}
	if envResp.Report == nil {
		return CapabilityDriftReport{}, &RuntimeProviderError{
			Code:    "runtime_provider_invalid_response",
			Message: "drift response missing report",
		}
	}
	if runErr != nil {
		if strict && !envResp.Report.Healthy {
			return *envResp.Report, &RuntimeProviderError{
				Code:    "capability_drift_strict_failed",
				Message: "capability drift detected under strict mode",
				Err:     runErr,
			}
		}
		return *envResp.Report, &RuntimeProviderError{
			Code:    "runtime_provider_exec_failed",
			Message: runErr.Error(),
			Err:     runErr,
		}
	}
	return *envResp.Report, nil
}

type driverWireError struct {
	Code    string `json:"code"`
	Message string `json:"message"`
}

type driverWireRequest struct {
	Op    string    `json:"op"`
	Input *ap.Input `json:"input,omitempty"`
	Chunk *ap.Chunk `json:"chunk,omitempty"`
}

type driverWireResponse struct {
	OK          bool              `json:"ok"`
	Descriptor  *ap.Descriptor    `json:"descriptor,omitempty"`
	Transition  *ap.Transition    `json:"transition,omitempty"`
	DebugEvents []json.RawMessage `json:"debug_events,omitempty"`
	Error       *driverWireError  `json:"error,omitempty"`
}

// RuntimeDriver proxies sessiondriver.Driver operations over a long-lived
// runtime-provider/v1 NDJSON subprocess (`<provider> driver --driver <name> ...`).
type RuntimeDriver struct {
	mu             sync.Mutex
	cmd            *exec.Cmd
	cancel         context.CancelFunc
	stdin          io.WriteCloser
	scanner        *bufio.Scanner
	timeout        time.Duration
	descriptor     ap.Descriptor
	noticeMode     string
	lastTransition ap.Transition
	debugObserver  func([]byte)
	pendingLine    []byte
	closed         bool
}

var (
	_ ap.Driver = (*RuntimeDriver)(nil)
	_ io.Closer = (*RuntimeDriver)(nil)
)

// OpenRuntimeDriver spawns `<provider> driver --driver <driverName> ...` across
// the closed runtime-provider/v1 NDJSON subprocess contract and returns a
// sessiondriver.Driver (implementing io.Closer, SetDebugObserver, and
// NoticeMode) plus the driver's safe resume offset.
func OpenRuntimeDriver(providerOverride, driverName, noticeMode, permPolicy string, cfg ap.Config, saved []byte) (*RuntimeDriver, uint64, error) {
	resolved, err := NewRuntimeProvider(providerOverride).resolve(nil)
	if err != nil {
		return nil, 0, err
	}
	cfgBytes, err := json.Marshal(cfg)
	if err != nil {
		return nil, 0, err
	}

	argv := make([]string, 0, len(resolved.Args)+12)
	argv = append(argv, resolved.Args...)
	argv = append(argv, "driver", "--driver", strings.TrimSpace(driverName))
	if nm := strings.TrimSpace(noticeMode); nm != "" {
		argv = append(argv, "--notice-mode", nm)
	}
	if pp := strings.TrimSpace(permPolicy); pp != "" {
		argv = append(argv, "--permission-policy", pp)
	}
	argv = append(argv, "--config", string(cfgBytes))
	if len(saved) > 0 {
		argv = append(argv, "--checkpoint", string(saved))
	}

	ctx, cancel := context.WithCancel(context.Background())
	cmd := exec.CommandContext(ctx, resolved.Executable, argv...) // #nosec G204 -- explicit validated argv without shell
	cmdEnv := os.Environ()
	for k, v := range resolved.Env {
		cmdEnv = append(cmdEnv, k+"="+v)
	}
	cmd.Env = cmdEnv

	stdin, err := cmd.StdinPipe()
	if err != nil {
		cancel()
		return nil, 0, &RuntimeProviderError{Code: "runtime_provider_exec_failed", Message: err.Error(), Err: err}
	}
	stdout, err := cmd.StdoutPipe()
	if err != nil {
		_ = stdin.Close()
		cancel()
		return nil, 0, &RuntimeProviderError{Code: "runtime_provider_exec_failed", Message: err.Error(), Err: err}
	}
	var errBuf boundedBuffer
	errBuf.limit = 64 * 1024
	cmd.Stderr = &errBuf

	if err := cmd.Start(); err != nil {
		_ = stdin.Close()
		cancel()
		return nil, 0, &RuntimeProviderError{Code: "runtime_provider_unavailable", Message: err.Error(), Err: err}
	}

	cleanupProc := func() {
		_ = stdin.Close()
		cancel()
		_ = cmd.Wait()
	}

	scanner := bufio.NewScanner(stdout)
	scanner.Buffer(make([]byte, 0, 16*1024), maxRuntimeProviderResponseBytes)

	timer := time.AfterFunc(resolved.Timeout, cancel)
	scanned := scanner.Scan()
	timer.Stop()
	if !scanned {
		scanErr := scanner.Err()
		cleanupProc()
		if errors.Is(ctx.Err(), context.Canceled) && scanErr == nil {
			return nil, 0, &RuntimeProviderError{Code: "runtime_provider_timeout", Message: "driver ready handshake timed out"}
		}
		if scanErr != nil {
			return nil, 0, &RuntimeProviderError{Code: "runtime_provider_invalid_response", Message: scanErr.Error(), Err: scanErr}
		}
		msg := strings.TrimSpace(string(errBuf.Bytes()))
		if msg == "" {
			msg = "driver exited before ready handshake"
		}
		return nil, 0, &RuntimeProviderError{Code: "runtime_provider_exec_failed", Message: msg}
	}

	var ready struct {
		Protocol     string           `json:"protocol"`
		Op           string           `json:"op"`
		Descriptor   ap.Descriptor    `json:"descriptor"`
		ResumeOffset uint64           `json:"resume_offset"`
		Error        *driverWireError `json:"error"`
	}
	if uerr := json.Unmarshal(bytes.TrimSpace(scanner.Bytes()), &ready); uerr != nil {
		cleanupProc()
		return nil, 0, &RuntimeProviderError{Code: "runtime_provider_invalid_response", Message: fmt.Sprintf("malformed driver ready JSON: %v", uerr), Err: uerr}
	}
	if ready.Protocol != RuntimeProviderProtocol {
		cleanupProc()
		return nil, 0, &RuntimeProviderError{Code: "runtime_provider_invalid_response", Message: fmt.Sprintf("unexpected driver protocol %q (want %q)", ready.Protocol, RuntimeProviderProtocol)}
	}
	if ready.Error != nil && ready.Error.Code != "" {
		cleanupProc()
		return nil, 0, mapDriverWireError(ready.Error)
	}
	if ready.Op != "ready" {
		cleanupProc()
		return nil, 0, &RuntimeProviderError{Code: "runtime_provider_invalid_response", Message: fmt.Sprintf("unexpected driver handshake op %q", ready.Op)}
	}

	effMode := strings.TrimSpace(noticeMode)
	if effMode == "" {
		effMode = SyntheticNotice
	}
	d := &RuntimeDriver{
		cmd:        cmd,
		cancel:     cancel,
		stdin:      stdin,
		scanner:    scanner,
		timeout:    resolved.Timeout,
		descriptor: ready.Descriptor,
		noticeMode: effMode,
	}
	return d, ready.ResumeOffset, nil
}

func mapDriverWireError(we *driverWireError) error {
	if we == nil || we.Code == "" {
		return &RuntimeProviderError{Code: "driver_error", Message: "unspecified driver error"}
	}
	if we.Code == ap.ErrUnsupported.Error() {
		return ap.ErrUnsupported
	}
	return &RuntimeProviderError{Code: we.Code, Message: we.Message}
}

func isProtocolConsumeFailure(code string) bool {
	switch code {
	case "stream_protocol_refused", "work_item_refused", "work_item_identity_conflict", "unsupported_work_item":
		return true
	}
	return false
}

func (d *RuntimeDriver) Descriptor() ap.Descriptor {
	return d.descriptor
}

func (d *RuntimeDriver) NoticeMode() string {
	return d.noticeMode
}

func (d *RuntimeDriver) SetDebugObserver(observe func([]byte)) {
	d.mu.Lock()
	defer d.mu.Unlock()
	d.debugObserver = observe
}

func (d *RuntimeDriver) roundTripLocked(req driverWireRequest) (driverWireResponse, error) {
	if d.closed {
		return driverWireResponse{}, &RuntimeProviderError{Code: "runtime_provider_closed", Message: "runtime driver is closed"}
	}
	payload, err := json.Marshal(req)
	if err != nil {
		return driverWireResponse{}, err
	}
	payload = append(payload, '\n')
	if _, err := d.stdin.Write(payload); err != nil {
		return driverWireResponse{}, &RuntimeProviderError{Code: "runtime_provider_exec_failed", Message: err.Error(), Err: err}
	}
	timer := time.AfterFunc(d.timeout, d.cancel)
	scanned := d.scanner.Scan()
	timer.Stop()
	if !scanned {
		if serr := d.scanner.Err(); serr != nil {
			return driverWireResponse{}, &RuntimeProviderError{Code: "runtime_provider_invalid_response", Message: serr.Error(), Err: serr}
		}
		return driverWireResponse{}, &RuntimeProviderError{Code: "runtime_provider_exec_failed", Message: "runtime driver closed stdout unexpectedly"}
	}
	var resp driverWireResponse
	if uerr := json.Unmarshal(bytes.TrimSpace(d.scanner.Bytes()), &resp); uerr != nil {
		return driverWireResponse{}, &RuntimeProviderError{Code: "runtime_provider_invalid_response", Message: fmt.Sprintf("malformed driver response JSON: %v", uerr), Err: uerr}
	}
	return resp, nil
}

func (d *RuntimeDriver) snapshotLocked() ap.Transition {
	resp, err := d.roundTripLocked(driverWireRequest{Op: "snapshot"})
	if err == nil && resp.OK && resp.Transition != nil {
		d.lastTransition = *resp.Transition
		return *resp.Transition
	}
	return d.lastTransition
}

func (d *RuntimeDriver) Snapshot() ap.Transition {
	d.mu.Lock()
	defer d.mu.Unlock()
	return d.snapshotLocked()
}

func (d *RuntimeDriver) Begin() (ap.Transition, error) {
	d.mu.Lock()
	defer d.mu.Unlock()
	resp, err := d.roundTripLocked(driverWireRequest{Op: "begin"})
	if err != nil {
		return d.lastTransition, err
	}
	if !resp.OK {
		tr := d.lastTransition
		if resp.Transition != nil {
			tr = *resp.Transition
		} else {
			tr = d.snapshotLocked()
		}
		return tr, mapDriverWireError(resp.Error)
	}
	if resp.Transition == nil {
		return d.lastTransition, &RuntimeProviderError{Code: "runtime_provider_invalid_response", Message: "begin response missing transition"}
	}
	d.lastTransition = *resp.Transition
	return *resp.Transition, nil
}

func (d *RuntimeDriver) Prepare(in ap.Input) (ap.Transition, error) {
	d.mu.Lock()
	defer d.mu.Unlock()
	inCopy := in
	resp, err := d.roundTripLocked(driverWireRequest{Op: "prepare", Input: &inCopy})
	if err != nil {
		return d.lastTransition, err
	}
	if !resp.OK {
		tr := d.lastTransition
		if resp.Transition != nil {
			tr = *resp.Transition
		} else {
			tr = d.snapshotLocked()
		}
		return tr, mapDriverWireError(resp.Error)
	}
	if resp.Transition == nil {
		return d.lastTransition, &RuntimeProviderError{Code: "runtime_provider_invalid_response", Message: "prepare response missing transition"}
	}
	d.lastTransition = *resp.Transition
	return *resp.Transition, nil
}

func (d *RuntimeDriver) extractChunkLinesLocked(data []byte) [][]byte {
	if len(data) == 0 || len(data) > CodexMaxFrame {
		return nil
	}
	var lines [][]byte
	rest := data
	for len(rest) > 0 {
		nl := bytes.IndexByte(rest, '\n')
		take := len(rest)
		if nl >= 0 {
			take = nl
		}
		if len(d.pendingLine)+take > CodexMaxFrame {
			d.pendingLine = nil
			return nil
		}
		d.pendingLine = append(d.pendingLine, rest[:take]...)
		if nl < 0 {
			break
		}
		cp := make([]byte, len(d.pendingLine))
		copy(cp, d.pendingLine)
		lines = append(lines, cp)
		d.pendingLine = nil
		rest = rest[take+1:]
	}
	return lines
}

func (d *RuntimeDriver) Observe(chunk ap.Chunk) (ap.Transition, error) {
	d.mu.Lock()
	obs := d.debugObserver
	var completedLines [][]byte
	if obs != nil {
		completedLines = d.extractChunkLinesLocked(chunk.Bytes)
	}
	chunkCopy := chunk
	resp, err := d.roundTripLocked(driverWireRequest{Op: "observe", Chunk: &chunkCopy})
	if err != nil {
		d.pendingLine = nil
		tr := d.lastTransition
		d.mu.Unlock()
		return tr, err
	}

	var eventsToEmit [][]byte
	if obs != nil {
		if len(resp.DebugEvents) > 0 {
			eventsToEmit = make([][]byte, 0, len(resp.DebugEvents))
			for _, raw := range resp.DebugEvents {
				cp := make([]byte, len(raw))
				copy(cp, raw)
				eventsToEmit = append(eventsToEmit, cp)
			}
		} else if !resp.OK && resp.Error != nil && isProtocolConsumeFailure(resp.Error.Code) && len(completedLines) > 0 {
			eventsToEmit = completedLines
		}
	}

	if !resp.OK {
		d.pendingLine = nil
		var tr ap.Transition
		if resp.Transition != nil {
			tr = *resp.Transition
			d.lastTransition = tr
		} else {
			tr = d.snapshotLocked()
		}
		d.mu.Unlock()
		for _, ev := range eventsToEmit {
			obs(ev)
		}
		return tr, mapDriverWireError(resp.Error)
	}

	if resp.Transition == nil {
		tr := d.lastTransition
		d.mu.Unlock()
		return tr, &RuntimeProviderError{Code: "runtime_provider_invalid_response", Message: "observe response missing transition"}
	}
	if chunk.EOF {
		d.pendingLine = nil
	}
	tr := *resp.Transition
	d.lastTransition = tr
	d.mu.Unlock()
	for _, ev := range eventsToEmit {
		obs(ev)
	}
	return tr, nil
}

// Close gracefully terminates the underlying runtime-provider driver subprocess
// and waits for it to exit so zero child processes are leaked.
func (d *RuntimeDriver) Close() error {
	if d == nil {
		return nil
	}
	d.mu.Lock()
	defer d.mu.Unlock()
	if d.closed {
		return nil
	}
	d.closed = true
	if d.stdin != nil {
		timer := time.AfterFunc(2*time.Second, d.cancel)
		_, _ = d.stdin.Write([]byte("{\"op\":\"close\"}\n"))
		_ = d.scanner.Scan()
		timer.Stop()
		_ = d.stdin.Close()
	}
	d.cancel()
	if d.cmd != nil && d.cmd.Process != nil {
		_ = d.cmd.Wait()
	}
	return nil
}
