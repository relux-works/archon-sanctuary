// Package sessionhost implements the fixture host without harness-specific types.
package sessionhost

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"reflect"
	"regexp"
	"slices"
	"strings"
	"sync"
	"time"
	"unicode/utf8"

	"github.com/relux-works/haligward-sanctuary/internal/admission"
	"github.com/relux-works/haligward-sanctuary/internal/goal"
	"github.com/relux-works/haligward-sanctuary/internal/runner"
	ap "github.com/relux-works/haligward-sanctuary/internal/sessiondriver"
	"github.com/relux-works/haligward-sanctuary/internal/unstuck"
)

const MaxRecords = 32

const (
	SyntheticNotice = "synthetic"
	WorkReference   = "work-reference"
)

func noticeMode(mode string) string {
	if mode == "" {
		return SyntheticNotice
	}
	return mode
}

var scalar = regexp.MustCompile(`^[A-Za-z0-9._:/@+\-]{1,128}$`)

// Selection is opaque data, not a model catalog or launch admission decision.
type Selection = ap.NoticeSelection

type AdapterNotice = ap.Notice

// Notice carries a structured reference and/or arbitrary prompt text.
type Notice struct {
	ID        string `json:"id"`
	Reference string `json:"reference"`
	Prompt    string `json:"prompt,omitempty"`
	Urgent    bool   `json:"urgent,omitempty"`
	Interrupt bool   `json:"interrupt,omitempty"`
}

func (n Notice) effectiveReference() string {
	if n.Reference != "" {
		return n.Reference
	}
	return n.Prompt
}

func (n Notice) effectivePrompt() string {
	if strings.TrimSpace(n.Prompt) != "" {
		return n.Prompt
	}
	return n.Reference
}

func (n Notice) toAdapter() ap.Notice {
	return ap.Notice{ID: n.ID, Reference: n.effectiveReference()}
}

// InputState is a conservative observation, not proof of real harness readiness.
// An adapter must supply idle explicitly; missing or unrecognized evidence closes input.
type InputState = ap.InputState

const (
	InputIdle         InputState = ap.InputIdle
	InputBusy         InputState = ap.InputBusy
	InputDraft        InputState = ap.InputDraft
	InputApproval     InputState = ap.InputApproval
	InputUnknown      InputState = ap.InputUnknown
	InputSecurityStop InputState = ap.InputSecurityStop
)

func validInputState(s InputState) bool {
	switch s {
	case InputIdle, InputBusy, InputDraft, InputApproval, InputUnknown, InputSecurityStop:
		return true
	}
	return false
}

type Adapter = ap.NoticeAdapter

type Record struct {
	Notice         Notice `json:"notice"`
	Digest         string `json:"digest"`
	Sequence       uint64 `json:"sequence"`
	State          string `json:"state"`
	NativeAccepted bool   `json:"native_accepted,omitempty"`
	NativeSession  string `json:"native_session,omitempty"`
	NativeTurn     string `json:"native_turn,omitempty"`
	NativeReceipt  string `json:"native_receipt,omitempty"`
	Outcome        string `json:"outcome,omitempty"`
}

type State struct {
	Version         int                  `json:"version"`
	NoticeMode      string               `json:"notice_mode,omitempty"`
	Admission       *admission.Snapshot  `json:"admission,omitempty"`
	Execution       string               `json:"execution"`
	RunnerInstance  string               `json:"runner_instance"`
	Adapter         string               `json:"adapter"`
	Selection          Selection              `json:"selection"`
	SavedSelection     *Selection             `json:"saved_selection,omitempty"`
	RevertOnEvent      string                 `json:"revert_on_event,omitempty"`
	Epoch           uint64               `json:"epoch"`
	Sequence        uint64               `json:"sequence"`
	Fence           string               `json:"fence"`
	Records         []Record             `json:"records"`
	StopRequested   bool                 `json:"stop_requested"`
	InputState      InputState           `json:"input_state"`
	SecurityStopped bool                 `json:"security_stopped"`
	Protocol        *ProtocolState       `json:"protocol,omitempty"`
	Notification    *notificationJournal `json:"notification,omitempty"`
	DebugAttach     bool                 `json:"debug_attach,omitempty"`
	Debug           *debugMetadata       `json:"debug,omitempty"`
	Mode                       string               `json:"mode,omitempty"`
	AccessMode                 string               `json:"access_mode,omitempty"`
	Features                   *Features            `json:"features,omitempty"`
	InteractiveBackend         string               `json:"interactive_backend,omitempty"`
	InteractiveScrollbackLines int                  `json:"interactive_scrollback_lines,omitempty"`
	InteractiveScrollMode      string               `json:"interactive_scroll_mode,omitempty"`
	InteractiveDetachKey       string               `json:"interactive_detach_key,omitempty"`
	TmuxSession                string               `json:"tmux_session,omitempty"`
	NativeSession      string               `json:"native_session,omitempty"`
	Goal            *goal.Status         `json:"goal,omitempty"`
	UnstuckEvents   []UnstuckEvent       `json:"unstuck_events,omitempty"`
	WakeHooks          []WakeHook             `json:"wake_hooks,omitempty"`
	Reminders          []Reminder             `json:"reminders,omitempty"`
	PendingInteractive []InteractiveQueueItem `json:"pending_interactive,omitempty"`
	BackgroundWork     int                    `json:"background_work,omitempty"`
	RunnerPID          int                    `json:"runner_pid,omitempty"`
	RunnerStartedAt    string                 `json:"runner_started_at,omitempty"`
	Frozen             bool                   `json:"frozen,omitempty"`
	FrozenAt           string                 `json:"frozen_at,omitempty"`
	FreezeReason       string                 `json:"freeze_reason,omitempty"`
	FrozenPIDs         []int                  `json:"frozen_pids,omitempty"`
	PreFreezeFence     string                 `json:"pre_freeze_fence,omitempty"`
	WaitSubscribers    int                    `json:"wait_subscribers,omitempty"`
}

type Config struct {
	// DebugAttach is a private inert admission seam. Nil restores the recorded
	// bit on replacement; a supplied value must match an existing execution.
	// This does not advertise an attach capability or revise launcher schemas.
	DebugAttach *bool
	// Admission is an opt-in internal synthetic proof seam, not a hosted launcher.
	Admission *admission.Config
	// NoticeMode is immutable for an execution. Empty preserves synthetic notices.
	NoticeMode         string
	StateDir           string
	Socket             string
	Execution          string
	Workspace          string
	Mode               string
	AccessMode                 string
	Features                   *Features
	InteractiveBackend         string
	InteractiveScrollbackLines int
	InteractiveScrollMode      string
	InteractiveDetachKey       string
	SelfToken                  string
	TmuxSession        string
	UnstuckRulesPath   string
	AuthorizedKeysPath string
	Tmux               TmuxDriver
	Backend            InteractiveBackend
	Selection          Selection
	Adapter            Adapter
	IOTimeout          time.Duration
	ProtocolName       string
	// ProtocolFactory restores local metadata without I/O. It may be called
	// repeatedly to obtain the durable checkpoint's safe output replay offset.
	ProtocolFactory func([]byte) (ap.Driver, uint64, error)
	PollInterval    time.Duration
}

type Host struct {
	cfg                 Config
	store               *store
	client              *runner.Client
	mu                  sync.Mutex
	state               State
	err                 error
	ctx                 context.Context
	cancel              context.CancelFunc
	kick                chan struct{}
	wg                  sync.WaitGroup
	closeOnce           sync.Once
	driver              ap.Driver
	runnerPID           int
	selfToken           string
	unstuckEngine       *unstuck.Engine
	goalCtrl            *goal.Controller
	outputOffset           uint64
	runnerReadOffset       uint64
	consumedOffset         uint64
	lastVerifiedCheckpoint []byte
	lastVerifiedFrontier   uint64
	hasVerifiedCheckpoint  bool
	recovering             bool
	protocolFailed      bool
	writeBlocked        bool
	notificationBinding *NotificationBinding
	notificationClosed  bool
	notificationStream  *notificationAttachment
	notificationManager *managedNotification
	debug               *debugAttachment
	// debugRegistry, debugEffects and debugNotify are private composition
	// seams that survive debug custody replacement. No production adapter or
	// sink is installed here; nil keeps native text/answer effects unsupported.
	debugRegistry   debugRegistry
	debugEffects    debugEffector
	debugNotify     func(debugNotification)
	waitMu                  sync.Mutex
	waitSubs                map[uint64]chan struct{}
	waitNextID              uint64
	waitDeliverySeq         uint64
	waitDelivering          bool
	headlessRunnerWatermark int
	headlessLogPath         string
	headlessLogWatermark    int64
	backend                 InteractiveBackend
}

func validNotice(n Notice) bool {
	if !scalar.MatchString(n.ID) {
		return false
	}
	if n.Reference == "" && n.Prompt == "" {
		return false
	}
	if len(n.Reference)+len(n.Prompt) > 32768 || !utf8.ValidString(n.Reference) || !utf8.ValidString(n.Prompt) {
		return false
	}
	if strings.IndexByte(n.Reference, 0) >= 0 || strings.IndexByte(n.Prompt, 0) >= 0 {
		return false
	}
	return true
}

func validSelection(s Selection) bool {
	return scalar.MatchString(s.Vendor) && scalar.MatchString(s.Model) && scalar.MatchString(s.Reasoning)
}

func digestNotice(n Notice, s Selection) string {
	return digestNoticeMode(n, s, SyntheticNotice)
}

func digestNoticeMode(n Notice, s Selection, mode string) string {
	data, _ := json.Marshal(struct {
		Notice    Notice
		Selection Selection
	}{n, s})
	if noticeMode(mode) == WorkReference {
		data, _ = json.Marshal(struct {
			Mode      string
			Notice    Notice
			Selection Selection
		}{WorkReference, n, s})
	}
	digest := sha256.Sum256(data)
	return hex.EncodeToString(digest[:])
}

func Open(cfg Config) (*Host, error) {
	if cfg.InteractiveBackend != "" {
		norm, berr := ValidInteractiveBackend(cfg.InteractiveBackend)
		if berr != nil {
			return nil, berr
		}
		cfg.InteractiveBackend = norm
	}
	if cfg.InteractiveScrollbackLines != 0 {
		norm, serr := ValidInteractiveScrollbackLines(cfg.InteractiveScrollbackLines)
		if serr != nil {
			return nil, serr
		}
		cfg.InteractiveScrollbackLines = norm
	}
	if cfg.InteractiveScrollMode != "" {
		norm, smerr := ValidInteractiveScrollMode(cfg.InteractiveScrollMode)
		if smerr != nil {
			return nil, smerr
		}
		cfg.InteractiveScrollMode = norm
	}
	if cfg.InteractiveDetachKey != "" {
		norm, dkerr := ValidInteractiveDetachKey(cfg.InteractiveDetachKey)
		if dkerr != nil {
			return nil, dkerr
		}
		cfg.InteractiveDetachKey = norm
	}
	if cfg.Features != nil {
		fCopy := *cfg.Features
		if err := normalizeInteractiveFeatures(&fCopy); err != nil {
			return nil, err
		}
		cfg.Features = &fCopy
	}
	if cfg.DebugAttach != nil {
		bit := *cfg.DebugAttach
		cfg.DebugAttach = &bit
	}
	name := cfg.ProtocolName
	protocol := cfg.ProtocolFactory != nil
	mode := noticeMode(cfg.NoticeMode)
	if (mode != SyntheticNotice && mode != WorkReference) || (mode == WorkReference && (!protocol || cfg.Admission != nil)) {
		return nil, errors.New("unsupported_notice_mode")
	}
	if !protocol && cfg.Adapter != nil {
		name = cfg.Adapter.Name()
	}
	if (protocol && (cfg.Adapter != nil || cfg.PollInterval <= 0 || cfg.PollInterval > time.Minute)) || (!protocol && (cfg.Adapter == nil || cfg.ProtocolName != "")) || !scalar.MatchString(name) || !scalar.MatchString(cfg.Execution) || !validSelection(cfg.Selection) || cfg.IOTimeout <= 0 || cfg.IOTimeout > time.Minute {
		return nil, errors.New("invalid_host_config")
	}
	if cfg.Admission != nil {
		c := *cfg.Admission // Freeze caller-owned expectation; provider callbacks remain injected.
		cfg.Admission = &c
		b := c.Expected.Record.Binding
		if admission.ValidateConfig(c) != nil || b.Execution != cfg.Execution || b.RunnerSocket != cfg.Socket || b.Runtime != name || b.Vendor != cfg.Selection.Vendor || b.Model != cfg.Selection.Model || b.Effort != cfg.Selection.Reasoning {
			return nil, errors.New("admission_config_conflict")
		}
	}
	store, err := openStore(cfg.StateDir)
	if err != nil {
		return nil, err
	}
	state, exists, err := store.read()
	if err != nil {
		store.close()
		return nil, err
	}
	if exists && (noticeMode(state.NoticeMode) != mode || state.Execution != cfg.Execution || state.Adapter != name || state.Selection != cfg.Selection || (state.Protocol != nil) != protocol) {
		store.close()
		return nil, errors.New("stored_plan_conflict")
	}
	if !exists {
		state = State{
			Version:                    1,
			Execution:                  cfg.Execution,
			Adapter:                    name,
			Selection:                  cfg.Selection,
			Fence:                      "held",
			InputState:                 InputUnknown,
			Mode:                       cfg.Mode,
			AccessMode:                 cfg.AccessMode,
			InteractiveBackend:         cfg.InteractiveBackend,
			InteractiveScrollbackLines: cfg.InteractiveScrollbackLines,
			InteractiveScrollMode:      cfg.InteractiveScrollMode,
			InteractiveDetachKey:       cfg.InteractiveDetachKey,
			TmuxSession:                cfg.TmuxSession,
		}
		if cfg.Features != nil {
			f := *cfg.Features
			if state.AccessMode == AccessLocked {
				f.LiveModeSwitch = false
				f.ExternalAttach = false
				f.ExternalPrompt = false
				f.ExternalGoals = false
			}
			state.Features = &f
		}
		if mode == WorkReference {
			state.Version = 3
			state.NoticeMode = WorkReference
		}
	} else {
		if state.AccessMode == AccessLocked && cfg.AccessMode != "" && cfg.AccessMode != AccessLocked {
			store.close()
			return nil, errors.New("locked_access_immutable")
		}
		if cfg.Mode != "" && state.Mode == "" {
			state.Mode = cfg.Mode
		}
		if cfg.AccessMode != "" && state.AccessMode == "" {
			state.AccessMode = cfg.AccessMode
		}
		if cfg.InteractiveBackend != "" {
			state.InteractiveBackend = cfg.InteractiveBackend
		}
		if cfg.InteractiveScrollbackLines > 0 {
			state.InteractiveScrollbackLines = cfg.InteractiveScrollbackLines
		}
		if cfg.InteractiveScrollMode != "" {
			state.InteractiveScrollMode = cfg.InteractiveScrollMode
		}
		if cfg.InteractiveDetachKey != "" {
			state.InteractiveDetachKey = cfg.InteractiveDetachKey
		}
		if cfg.Features != nil {
			f := *cfg.Features
			if state.AccessMode == AccessLocked {
				f.LiveModeSwitch = false
				f.ExternalAttach = false
				f.ExternalPrompt = false
				f.ExternalGoals = false
			}
			state.Features = &f
		}
	}
	if err := admitDebug(&state, exists, cfg.DebugAttach); err != nil {
		store.close()
		return nil, err
	}
	if exists && ((state.Admission != nil) != (cfg.Admission != nil) || (state.Admission != nil && state.Admission.Failed)) {
		store.close()
		return nil, errors.New("admission_reconciliation_required")
	}
	if !exists && cfg.Admission != nil {
		marker := cfg.Admission.Expected
		marker.Failed = true
		state.Version = 2
		state.Admission = &marker // A crash before verification cannot become admission.
	}
	var driver ap.Driver
	var outputOffset uint64
	var savedCheckpoint []byte
	closeDriverOnErr := true
	defer func() {
		if closeDriverOnErr {
			closeIfCloser(driver)
		}
	}()
	if protocol {
		var saved []byte
		if state.Protocol != nil {
			saved = state.Protocol.Checkpoint
		}
		driver, outputOffset, err = cfg.ProtocolFactory(saved)
		if err != nil || driver == nil || driver.Descriptor().Name != name || ap.Validate(driver.Descriptor(), driver.Snapshot()) != nil || outputOffset > uint64(^uint(0)>>1) {
			store.close()
			return nil, errors.New("protocol_restore_refused")
		}
		savedCheckpoint = bytes.Clone(saved)
		// Work-reference factories must attest the same immutable rendering mode.
		// Legacy factories without this opt-in remain synthetic only.
		configured, declared := driver.(interface{ NoticeMode() string })
		if (declared && noticeMode(configured.NoticeMode()) != mode) || (!declared && mode == WorkReference) {
			store.close()
			return nil, errors.New("protocol_notice_mode_conflict")
		}
		if state.Protocol == nil {
			state.Protocol = &ProtocolState{BoundaryVersion: ap.Version, ObservedRelease: driver.Descriptor().ObservedRelease, Checkpoint: driver.Snapshot().Checkpoint, View: driver.Snapshot().View}
		} else if state.Protocol.ObservedRelease != driver.Descriptor().ObservedRelease {
			store.close()
			return nil, errors.New("protocol_release_conflict")
		}
		state.InputState = InputUnknown
		if cfg.Admission != nil && cfg.Admission.Expected.Record.Binding.NativeRelease != driver.Descriptor().ObservedRelease {
			store.close()
			return nil, errors.New("admission_release_conflict")
		}
	}
	state.Epoch++
	if state.Epoch == 0 {
		store.close()
		return nil, errors.New("epoch_exhausted")
	}
	// Preserve required intent with delivery closed before any runner contact.
	priorFence := state.Fence
	if state.Fence != "unknown" {
		state.Fence = "held"
	}
	if err := store.write(state); err != nil {
		store.close()
		return nil, err
	}
	ctx, cancel := context.WithTimeout(context.Background(), cfg.IOTimeout)
	defer cancel()
	client, err := runner.Dial(ctx, cfg.Socket)
	if err != nil {
		store.close()
		return nil, errors.New("runner_unavailable")
	}
	claim, err := client.Call(ctx, runner.Request{Op: "claim", Execution: cfg.Execution, Epoch: state.Epoch})
	// A canceled poll may close the old connection just before its handler
	// releases ownership. Wait only for that bounded protocol handoff; never
	// raise the epoch or displace a still-live controller to make it pass.
	for protocol && err == nil && claim.Code == "controller_conflict" && ctx.Err() == nil {
		timer := time.NewTimer(5 * time.Millisecond)
		select {
		case <-ctx.Done():
			timer.Stop()
		case <-timer.C:
		}
		if ctx.Err() != nil {
			break
		}
		claim, err = client.Call(ctx, runner.Request{Op: "claim", Execution: cfg.Execution, Epoch: state.Epoch})
	}
	if err != nil || claim.Code != "ok" || len(claim.Instance) != 32 || claim.PID <= 0 || claim.Epoch != state.Epoch || (exists && state.RunnerInstance != "" && state.RunnerInstance != claim.Instance) {
		client.Close()
		store.close()
		return nil, errors.New("runner_claim_refused")
	}
	state.RunnerInstance = claim.Instance
	if cfg.Admission != nil {
		var prior *admission.Snapshot
		if exists {
			prior = state.Admission
		}
		proof, proofErr := admission.Verify(ctx, *cfg.Admission, prior, claim.Instance, claim.PID)
		if proofErr != nil {
			state.Fence = "unknown"
			state.InputState = InputUnknown
			if state.Admission != nil {
				failed := *state.Admission
				failed.Failed = true
				state.Admission = &failed
			}
			persistErr := store.write(state)
			client.Close()
			store.close()
			if persistErr != nil {
				return nil, errors.New("host_storage_unavailable")
			}
			return nil, proofErr
		}
		state.Admission = &proof
	}
	if protocol && (claim.ProtocolVersion != runner.ProtocolVersion || claim.WriteReceiptVersion != runner.WriteReceiptVersion) {
		client.Close()
		store.close()
		return nil, errors.New("runner_protocol_unsupported")
	}
	state.Fence = "open"
	if priorFence == "unknown" || (exists && priorFence == "held") {
		state.Fence = priorFence
	}
	for _, record := range state.Records {
		if record.State == "unknown" {
			state.Fence = "unknown"
		}
	}
	if claim.Exited || claim.Overflow || (protocol && claim.OutputEnded) {
		state.Fence = "unknown"
	}
	if protocol && (claim.Writes > int(state.Protocol.WireSequence) || claim.BaseOffset < 0 || claim.Offset < claim.BaseOffset || outputOffset < uint64(claim.BaseOffset) || outputOffset > uint64(claim.Offset)) {
		state.Fence = "unknown"
	}
	if state.StopRequested {
		state.Fence = "held"
	}
	if state.Notification != nil {
		// Restoring correlation is never renewed attachment authority. In this
		// finite version a changed epoch requires a separately admitted handover.
		state.Fence = "unknown"
	}
	if err := store.write(state); err != nil {
		client.Close()
		store.close()
		return nil, err
	}
	workCtx, workCancel := context.WithCancel(context.Background())
	unstuckEng, _ := unstuck.NewEngine(cfg.UnstuckRulesPath)
	goalController := goal.NewController()
	if state.Goal != nil {
		goalController.Restore(*state.Goal)
	}
	selfTok := cfg.SelfToken
	if selfTok == "" {
		selfTok = GenerateSelfToken()
	}
	h := &Host{cfg: cfg, store: store, client: client, state: state, ctx: workCtx, cancel: workCancel, kick: make(chan struct{}, 1), driver: driver, runnerPID: claim.PID, selfToken: selfTok, unstuckEngine: unstuckEng, goalCtrl: goalController, outputOffset: outputOffset, runnerReadOffset: uint64(claim.BaseOffset), consumedOffset: uint64(claim.BaseOffset), recovering: exists}
	if protocol && len(savedCheckpoint) > 0 && state.Protocol != nil && bytes.Equal(savedCheckpoint, state.Protocol.Checkpoint) {
		h.lastVerifiedCheckpoint = savedCheckpoint
		h.lastVerifiedFrontier = outputOffset
		h.hasVerifiedCheckpoint = true
	}
	if state.DebugAttach {
		if err := h.openDebug(exists); err != nil {
			h.cancel()
			if h.debug != nil {
				h.debug.close()
			}
			client.Close()
			store.close()
			return nil, err
		}
	}
	if err := h.ObserveInput(); err != nil {
		h.cancel()
		if h.debug != nil {
			h.debug.close()
		}
		client.Close()
		store.close()
		return nil, err
	}
	if protocol {
		transition, beginErr := driver.Begin()
		h.mu.Lock()
		if beginErr == nil {
			beginErr = h.persistTransitionLocked(transition)
		}
		h.mu.Unlock()
		if beginErr != nil {
			h.cancel()
			if h.debug != nil {
				h.debug.close()
			}
			client.Close()
			store.close()
			return nil, errors.New("protocol_begin_refused")
		}
	}
	if h.debug != nil {
		h.wg.Add(1)
		go h.debugExpiryTimerLoop()
	}
	h.wg.Add(1)
	if protocol {
		go h.dispatchProtocol()
	} else {
		go h.dispatch()
	}
	h.wake()
	closeDriverOnErr = false
	return h, nil
}

func closeIfCloser(v any) {
	if v == nil {
		return
	}
	rv := reflect.ValueOf(v)
	if rv.Kind() == reflect.Ptr && rv.IsNil() {
		return
	}
	if c, ok := v.(io.Closer); ok {
		_ = c.Close()
	}
}

func (h *Host) persistLocked(next State) error {
	if next.DebugAttach != h.state.DebugAttach {
		return errors.New("attach_admission_conflict")
	}
	if h.ctx.Err() != nil {
		return errors.New("host_unavailable")
	}
	if h.err != nil {
		return errors.New("host_storage_unavailable")
	}
	if err := h.store.write(next); err != nil {
		h.err = err
		h.state.Fence = "unknown"
		h.invalidateManagedNotificationLocked()
		return errors.New("host_storage_unavailable")
	}
	h.state = next
	h.invalidateManagedNotificationLocked()
	return nil
}

// Snapshot is the ordinary status projection. Debug custody is reduced to its
// allowlisted public members; private reconciliation references stay in the
// durable state file and the journal.
func (h *Host) Snapshot() State {
	h.mu.Lock()
	defer h.mu.Unlock()
	now := time.Now()
	if h.debug != nil {
		now = h.debug.now()
	}
	pub := debugPublicState(cloneState(h.state), now)
	pub.WaitSubscribers = h.WaitSubscriberCount()
	pub.InteractiveBackend = h.effectiveInteractiveBackendLocked()
	return pub
}

func (h *Host) Enqueue(notice Notice) (Record, error) {
	return h.enqueueNotice(notice, false)
}

func (h *Host) enqueueNotice(notice Notice, internal bool) (Record, error) {
	if notice.Interrupt {
		notice.Urgent = true
	}
	if !validNotice(notice) {
		return Record{}, errors.New("invalid_notice")
	}
	if h.driver == nil {
		data, err := h.cfg.Adapter.Encode(notice.toAdapter(), h.cfg.Selection)
		if err != nil || len(data) == 0 || len(data) > 32768 {
			return Record{}, errors.New("adapter_input_refused")
		}
	}
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.ctx.Err() != nil || h.err != nil {
		return Record{}, errors.New("host_unavailable")
	}
	if !internal && (h.state.AccessMode == AccessLocked || (h.state.Features != nil && !h.state.Features.ExternalPrompt)) {
		return Record{}, ErrAccessLocked
	}
	digest := digestNoticeMode(notice, h.state.Selection, h.state.NoticeMode)
	for _, record := range h.state.Records {
		if record.Notice.ID == notice.ID {
			if record.Digest != digest {
				return Record{}, errors.New("request_conflict")
			}
			return record, nil
		}
	}
	if h.state.StopRequested {
		return Record{}, errors.New("session_stopped")
	}
	if h.state.SecurityStopped {
		return Record{}, errors.New("security_stopped")
	}
	next := h.state
	records := slices.Clone(next.Records)
	if len(records) >= MaxRecords {
		// Compact oldest already-applied records so long-lived sessions never hit
		// queue_capacity_exceeded once 32 lifetime notices have been applied, while
		// still capping active/queued/unknown records strictly at MaxRecords (and
		// leaving work-reference Notification journals untouched since they index
		// attempts by immutable sequence).
		if next.Notification == nil {
			// Compact ONLY leading already-applied records so remaining sequences
			// stay strictly contiguous and monotonic (runner rejects repeated sequences!).
			dropCount := 0
			needDrop := len(records) - MaxRecords + 1
			for dropCount < needDrop && dropCount < len(records) && records[dropCount].State == "applied" {
				dropCount++
			}
			if dropCount > 0 {
				records = slices.Clone(records[dropCount:])
			}
		}
		if len(records) >= MaxRecords {
			return Record{}, errors.New("queue_capacity_exceeded")
		}
	}
	var record Record
	if notice.Urgent {
		// Insert urgent notices ahead of queued normal notices (preserving FIFO
		// among urgent items) while keeping applied/unknown sequences immutable
		// and renumbering only never-issued queued records monotonically.
		insertIdx := len(records)
		for i, r := range records {
			if r.State == "queued" && !r.Notice.Urgent {
				insertIdx = i
				break
			}
		}
		var baseSeq uint64
		if insertIdx > 0 {
			baseSeq = records[insertIdx-1].Sequence
		} else if len(records) > 0 && records[0].Sequence > 0 {
			baseSeq = records[0].Sequence - 1
		} else {
			baseSeq = next.Sequence
		}
		record = Record{Notice: notice, Digest: digest, Sequence: baseSeq + 1, State: "queued"}
		records = slices.Insert(records, insertIdx, record)
		for i := insertIdx; i < len(records); i++ {
			records[i].Sequence = baseSeq + uint64(i-insertIdx+1)
		}
		next.Sequence = records[len(records)-1].Sequence
		next.Records = records
	} else {
		next.Sequence++
		record = Record{Notice: notice, Digest: digest, Sequence: next.Sequence, State: "queued"}
		next.Records = append(records, record)
	}
	if err := h.persistLocked(next); err != nil {
		return Record{}, err
	}
	h.wake()
	return record, nil
}

func (h *Host) Fence(open bool) error {
	if err := h.ObserveInput(); err != nil {
		return err
	}
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.ctx.Err() != nil {
		return errors.New("host_unavailable")
	}
	if h.state.Fence == "unknown" {
		return errors.New("reconciliation_required")
	}
	if open && h.state.StopRequested {
		return errors.New("session_stopped")
	}
	if open && h.state.SecurityStopped {
		return errors.New("security_stopped")
	}
	if open && h.state.InputState != InputIdle {
		return errors.New("input_ineligible")
	}
	next := h.state
	next.Fence = "held"
	if open {
		next.Fence = "open"
	}
	if err := h.persistLocked(next); err != nil {
		return err
	}
	h.wake()
	return nil
}

// ObserveInput refreshes adapter evidence and wakes queued work. Security STOP is
// durable and cannot be cleared by idle evidence, fence release or host restart.
// Like holding the manual fence, a new observation cannot retract an issued write.
func (h *Host) ObserveInput() error {
	if err := h.observeInput(); err != nil {
		return err
	}
	h.wake()
	return nil
}

func (h *Host) observeInput() error {
	if h.driver != nil {
		return nil
	} // The ordered output worker owns protocol evidence.
	observation := h.cfg.Adapter.InputState()
	if !validInputState(observation) {
		observation = InputUnknown
	}
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.ctx.Err() != nil || h.err != nil {
		return errors.New("host_unavailable")
	}
	next := h.state
	next.InputState = observation
	next.SecurityStopped = next.SecurityStopped || observation == InputSecurityStop
	if next.Admission != nil && next.Admission.Failed {
		next.InputState = InputUnknown
	}
	if next.InputState != h.state.InputState || next.SecurityStopped != h.state.SecurityStopped {
		if err := h.persistLocked(next); err != nil {
			return err
		}
	}
	return nil
}

func (h *Host) wake() {
	select {
	case h.kick <- struct{}{}:
	default:
	}
}

func (h *Host) dispatch() {
	defer h.wg.Done()
	for {
		select {
		case <-h.ctx.Done():
			return
		case <-h.kick:
		}
		for h.deliverNext() {
		}
	}
}

func (h *Host) deliverNext() bool {
	if h.checkAdmission() != nil {
		return false
	}
	if err := h.observeInput(); err != nil {
		return false
	}
	h.mu.Lock()
	if h.ctx.Err() != nil || h.err != nil || h.state.Frozen || h.state.Fence != "open" || h.state.InputState != InputIdle || h.state.SecurityStopped || !h.debugAutomaticLocked() {
		h.mu.Unlock()
		return false
	}
	if h.driver == nil && h.runnerPID > 0 && h.state.Goal != nil && goal.CountDescendantProcesses(h.runnerPID) > 0 {
		h.mu.Unlock()
		return false
	}
	index := -1
	for i, record := range h.state.Records {
		if record.State == "queued" {
			index = i
			break
		}
	}
	if index < 0 {
		h.mu.Unlock()
		return false
	}
	next := h.state
	next.Records = slices.Clone(next.Records)
	next.Records[index].State = "unknown"
	if err := h.debugJournalLocked("notice", next.Records[index].Notice.ID, nil, false); err != nil {
		h.mu.Unlock()
		return false
	}
	if err := h.persistLocked(next); err != nil {
		h.mu.Unlock()
		return false
	}
	record, epoch := next.Records[index], next.Epoch
	h.mu.Unlock()
	// No host state lock crosses adapter/runner I/O. The persisted unknown
	// record is the in-flight marker and prevents replay after a crash.
	data, err := h.cfg.Adapter.Encode(record.Notice.toAdapter(), h.cfg.Selection)
	ctx, cancel := context.WithTimeout(h.ctx, h.cfg.IOTimeout)
	defer cancel()
	applied := false
	// Re-observe after adapter preparation: a lease can be lost while Encode runs.
	if err == nil {
		err = h.checkAdmission()
	}
	if err == nil {
		response, callErr := h.client.Call(ctx, runner.Request{Op: "write", Execution: h.cfg.Execution, Epoch: epoch, Sequence: record.Sequence, Data: data})
		if callErr == nil && response.Code == "written" {
			var output []byte
			offset := response.BaseOffset
			emptyPolls := 0
			for ctx.Err() == nil {
				read, readErr := h.client.Call(ctx, runner.Request{Op: "read", Execution: h.cfg.Execution, Epoch: epoch, Offset: offset})
				if readErr != nil || read.Code != "ok" {
					break
				}
				if len(read.Data) == 0 {
					if emptyPolls < 5 {
						emptyPolls++
						time.Sleep(5 * time.Millisecond)
						continue
					}
					break
				}
				emptyPolls = 0
				offset = read.Offset
				output = append(output, read.Data...)
				applied, err = h.cfg.Adapter.Applied(stripReadyPrelude(output), record.Notice.toAdapter(), h.cfg.Selection)
				if applied || err != nil {
					break
				}
			}
			if applied && err == nil && len(output) > runner.MaxOutput/2 {
				if nl := bytes.LastIndexByte(output, '\n'); nl >= 0 {
					consumeTo := response.BaseOffset + nl + 1
					if consumeTo > response.BaseOffset {
						_, _ = h.client.Call(ctx, runner.Request{Op: "consume", Execution: h.cfg.Execution, Epoch: epoch, Offset: consumeTo})
					}
				}
			}
		}
	}
	if err := h.observeInput(); err != nil {
		return false
	}
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.ctx.Err() != nil || h.state.Epoch != epoch {
		return false
	}
	next = h.state
	next.Records = slices.Clone(next.Records)
	targetIdx := -1
	for i := range next.Records {
		if next.Records[i].Notice.ID == record.Notice.ID {
			targetIdx = i
			break
		}
	}
	if targetIdx < 0 {
		return false
	}
	if applied {
		next.Records[targetIdx].State = "applied"
	} else if h.state.Frozen {
		next.Records[targetIdx].State = "queued"
		next.Fence = "held"
	} else {
		next.Fence = "unknown"
	}
	if err := h.persistLocked(next); err != nil {
		return false
	}
	return applied
}

func (h *Host) Stop(ctx context.Context) (runner.Response, error) {
	if _, ok := ctx.Deadline(); !ok {
		return runner.Response{}, errors.New("deadline_required")
	}
	if err := ctx.Err(); err != nil {
		return runner.Response{}, err
	}
	h.mu.Lock()
	if !h.state.StopRequested {
		if err := h.debugJournalLocked("stop", "host-stop", nil, true); err != nil {
			h.mu.Unlock()
			return runner.Response{}, err
		}
	}
	next := h.state
	next.Fence = "held"
	next.StopRequested = true
	if next.DebugAttach {
		next = cloneState(next)
		debugStopLocked(&next)
	}
	if h.state.Fence == "unknown" {
		next.Fence = "unknown"
	}
	err := h.persistLocked(next)
	epoch := h.state.Epoch
	h.mu.Unlock()
	if err != nil {
		return runner.Response{}, err
	}
	return h.client.Call(ctx, runner.Request{Op: "stop", Execution: h.cfg.Execution, Epoch: epoch})
}

// Observe queries the runner's live status and retained output buffer from offset.
func (h *Host) Observe(ctx context.Context, offset int) (runner.Response, error) {
	if _, ok := ctx.Deadline(); !ok {
		return runner.Response{}, errors.New("deadline_required")
	}
	if offset < 0 {
		return runner.Response{}, errors.New("invalid_offset")
	}
	h.mu.Lock()
	epoch := h.state.Epoch
	execution := h.state.Execution
	h.mu.Unlock()
	return h.client.Call(ctx, runner.Request{Op: "read", Execution: execution, Epoch: epoch, Offset: offset})
}

// Close releases only the controller; it never stops the runner child.
func (h *Host) Close() error {
	h.closeOnce.Do(func() {
		h.cancel()
		// Pair with notification service admission under mu: after cancellation
		// and this barrier no service can add to wg behind the join.
		h.mu.Lock()
		h.mu.Unlock()
		h.wg.Wait()
		h.mu.Lock()
		if h.debug != nil {
			h.debug.close()
		}
		backend := h.backend
		driver := h.driver
		h.mu.Unlock()
		if closer, ok := backend.(interface{ Close() error }); ok {
			_ = closer.Close()
		}
		closeIfCloser(driver)
		ctx, cancel := context.WithTimeout(context.Background(), h.cfg.IOTimeout)
		h.client.Call(ctx, runner.Request{Op: "release", Execution: h.cfg.Execution, Epoch: h.state.Epoch})
		cancel()
		h.client.Close()
		h.store.close()
	})
	return nil
}
