//! Session host runtime (`SPEC-001`..`SPEC-011`): canonical wire `State`,
//! atomic persistence, headless runner delivery, Tier-1 `wait` / Tier-2
//! interactive queue, GoalChain, WakeHooks, reminders, model switch, freeze.
//!
//! Every guard, mailbox, goal, hook and reminder transition is decided by a
//! `sanctuary_core` verdict; this module only translates wire state into the
//! core inputs and applies the verdict atomically through `SessionStore`.

use crate::{
    ControlClient, HostConfig, TransportError,
    pty::{NativeSession, StartSpec},
    runner::{RunnerClient, RunnerConfig, RunnerServer},
    tmux::TmuxBackend,
    unstuck::{self, Engine},
    util::{self, coded, core_err},
};
use sanctuary_core::{
    self as core, DeliveryOutcome, Fence, GoalAction, GoalChainState, GoalState, InputState,
    MailboxState, QuiescenceProbe, ReminderDecision, ReminderState, SessionGuardState,
    WakeDecision, WakeHookState,
};
use sanctuary_store::{SessionStore, StoreError};
use sanctuary_wire::{
    GO_ZERO_TIME, GoBytes, GoSlice, GoalControl, GoalSpec, GoalStatus, GoalStep,
    InteractiveQueueItem, MAX_RECORDS, ModelSwitchControl, Notice, Record, Reminder, Request,
    RunnerRequest, RunnerResponse, Selection, State, UnstuckEvent, WaitDelivery, WakeEvent,
    WakeHook, WireAccessMode, WireFence, WireGoalState, WireGoalStepState, WireInputState,
    WireInteractiveBackend, WireMode, WireRecordState, digest_notice_mode, validate_notice,
    validate_selection,
};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::sync::{Notify, watch};
use zeroize::Zeroizing;

/// Bounded Tier-2 queue so `state.json` can never exceed its 64 KiB ceiling.
pub(crate) const MAX_PENDING_ITEMS: usize = 64;
pub(crate) const MAX_PENDING_BYTES: usize = 32 * 1024;
const MAX_UNSTUCK_EVENTS: usize = 16;
const MAX_HOOKS: usize = 64;
const MAX_REMINDERS: usize = 64;
/// WakeHook transient retry backoff (`HS-RES-001`).
pub(crate) const HOOK_BACKOFF_MS: [u64; 5] = [250, 500, 1000, 2000, 4000];
const HOOK_TRANSIENT: [&str; 7] = [
    "host_unavailable",
    "stale_session",
    "host_request_unknown",
    "host_response_unknown",
    "epoch_mismatch",
    "ECONNREFUSED",
    "ENOENT",
];
/// Minimum spacing between automatic goal continuation nudges.
const NUDGE_MIN_INTERVAL: Duration = Duration::from_secs(30);
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
const OUTPUT_LOG_CAP: usize = 64 * 1024;
/// Maximum lifetime of child OSC 7501 `input_state` authority without a
/// refresh; after expiry, screen-scraping heuristics resume automatically so
/// a crashed child or untrusted terminal output cannot stall delivery forever.
const OSC_AUTHORITY_TTL: Duration = Duration::from_secs(300);
/// Minimum interval between child OSC 7501-triggered `intervention_needed`
/// WakeHooks (defeats A/B alternation floods).
const OSC_HOOK_MIN_INTERVAL: Duration = Duration::from_secs(5);
/// Token-bucket refill period for child OSC 7501 `input_state` commits
/// (allows bursts up to 4 immediate commits while capping rapid oscillation).
const OSC_COMMIT_REFILL_MS: u128 = 250;
const OSC_COMMIT_BURST: u8 = 4;
pub(crate) const DEFAULT_SUPERVISOR_EVENTS: [&str; 3] =
    ["intervention_needed", "goal_stalled", "goal_completed"];

/// Identity of the goal step a `CheckCmd` / advance was evaluated for. A
/// result is applied only while the active goal still has this id and index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GoalTag {
    pub id: String,
    pub index: i64,
}

impl GoalTag {
    fn of(goal: &GoalStatus) -> Self {
        Self {
            id: goal.spec.id.clone(),
            index: goal.current_index,
        }
    }

    fn matches(&self, goal: &GoalStatus) -> bool {
        goal.spec.id == self.id && goal.current_index == self.index
    }
}

/// Active interactive workload.
#[derive(Clone)]
pub(crate) enum Interactive {
    Native(Arc<NativeSession>),
    Tmux(TmuxBackend),
}

struct RunnerLink {
    client: RunnerClient,
    epoch: u64,
    offset: i64,
    partial: Vec<u8>,
}

#[derive(Default)]
pub(crate) struct Inner {
    pub state: State,
    poisoned: bool,
    waiters: HashMap<u64, Arc<Notify>>,
    wait_next: u64,
    wait_delivering: bool,
    wait_seq: u64,
    hooks_inflight: HashSet<String>,
    /// Monotonic per-id hook generation, bumped by every external
    /// `hook.add` / removed by `hook.remove` / `hook.clear`. An in-flight
    /// delivery settles only the generation it was fired for, so a hook
    /// replaced under the same `id` is never mutated or removed by the old
    /// hook's delivery. Hooks loaded from disk are generation 0.
    hook_gen: HashMap<String, u64>,
    hook_gen_next: u64,
    reminders_inflight: HashSet<String>,
    background: i64,
    idle_since: Option<Instant>,
    last_nudge: Option<Instant>,
    runner_writes: i64,
    check_running: bool,
    check_result: Option<(GoalTag, bool, String)>,
    pub attach_active: bool,
    program_status: Option<sanctuary_wire::ProgramStatus>,
    program_status_from_child: bool,
    program_status_at: Option<Instant>,
    program_status_seq: u64,
    osc_input_dirty: Option<InputState>,
    osc_commit_tokens: u8,
    osc_commit_refill: Option<Instant>,
    osc_blocked_episode: u64,
    osc_last_hook_at: Option<Instant>,
    output_log: Vec<u8>,
    output_base: i64,
}

pub(crate) struct Host {
    pub cfg: HostConfig,
    /// Taken (and the host.lock released) by `close()`.
    store: Mutex<Option<SessionStore>>,
    inner: Mutex<Inner>,
    runner: tokio::sync::Mutex<Option<RunnerLink>>,
    runner_server: Mutex<Option<RunnerServer>>,
    runner_exited: Mutex<Option<watch::Receiver<bool>>>,
    interactive: Mutex<Option<Interactive>>,
    interactive_gen_tx: watch::Sender<u64>,
    pub wake: Notify,
    shutdown_tx: watch::Sender<bool>,
    unstuck: Mutex<Engine>,
    self_token: Option<Zeroizing<String>>,
    self_ref: std::sync::Weak<Host>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------
// Wire <-> core projections
// ---------------------------------------------------------------------------

pub(crate) fn guard_of(s: &State) -> SessionGuardState {
    let fence: Fence = s.fence.unwrap_or(WireFence::Unknown).into();
    SessionGuardState {
        fence,
        pre_freeze_fence: s.pre_freeze_fence.map_or(fence, Into::into),
        input_state: s.input_state.unwrap_or(WireInputState::Unknown).into(),
        access_mode: s.access_mode.unwrap_or(WireAccessMode::Local).into(),
        frozen: s.frozen,
        stop_requested: s.stop_requested,
        security_stopped: s.security_stopped,
    }
}

pub(crate) fn apply_guard(s: &mut State, g: SessionGuardState) {
    s.fence = Some(g.fence.into());
    s.pre_freeze_fence = g.frozen.then(|| g.pre_freeze_fence.into());
    s.input_state = Some(g.input_state.into());
    s.access_mode = Some(g.access_mode.into());
    s.frozen = g.frozen;
    s.stop_requested = g.stop_requested;
    s.security_stopped = g.security_stopped;
}

/// The compactable prefix is what the core may evict: only *leading* applied
/// records are ever dropped, so core's `applied_count` is that prefix length.
pub(crate) fn mailbox_of(s: &State) -> MailboxState {
    let leading = s
        .records
        .iter()
        .take_while(|r| r.state == WireRecordState::Applied)
        .count();
    MailboxState {
        sequence: s.sequence,
        record_count: u32::try_from(s.records.len()).unwrap_or(u32::MAX),
        applied_count: u32::try_from(leading).unwrap_or(u32::MAX),
        max_records: u32::try_from(MAX_RECORDS).unwrap_or(32),
        notification_active: s.notification.is_some(),
    }
}

fn unknown_in_flight(s: &State) -> u32 {
    u32::try_from(
        s.records
            .iter()
            .filter(|r| r.state == WireRecordState::Unknown)
            .count(),
    )
    .unwrap_or(u32::MAX)
}

fn features(s: &State) -> sanctuary_wire::Features {
    s.features.clone().unwrap_or_default()
}

pub(crate) fn event_mask(events: &[String]) -> Result<u32, TransportError> {
    let mut mask = 0;
    for event in events {
        let parsed = WakeEvent::parse(event).ok_or_else(|| coded("invalid_wake_hook"))?;
        mask |= parsed.core_mask();
    }
    Ok(mask)
}

fn hook_state(h: &WakeHook) -> WakeHookState {
    WakeHookState {
        event_mask: event_mask(&h.events).unwrap_or(0),
        once: h.once,
        fired_count: util::clamp_u32(h.fired_count),
        last_trigger_key: util::trigger_fingerprint(&h.last_trigger_key),
        has_fired: !h.last_trigger_key.is_empty(),
    }
}

fn event_bit(name: &str) -> u32 {
    WakeEvent::parse(name).map_or(0, WakeEvent::core_mask)
}

fn reminder_state(r: &Reminder) -> ReminderState {
    ReminderState {
        enabled: r.enabled,
        once: r.once,
        every_secs: u64::try_from(r.every_seconds).unwrap_or(0),
        after_secs: u64::try_from(r.after_seconds).unwrap_or(0),
        trigger_event_bit: if r.trigger_event.is_empty() {
            0
        } else {
            event_bit(&r.trigger_event)
        },
        next_fire_ms: util::ms_from_rfc3339(&r.next_fire_at).unwrap_or(0),
        fired_count: util::clamp_u32(r.fired_count),
    }
}

fn goal_chain(g: &GoalStatus) -> GoalChainState {
    GoalChainState {
        state: g.state.into(),
        current_index: util::clamp_u32(g.current_index),
        step_count: u32::try_from(g.steps.len()).unwrap_or(u32::MAX),
        nudges_sent: util::clamp_u32(g.nudges_sent),
        max_nudges: util::clamp_u32(g.spec.max_nudges),
        grace_ms: u64::try_from(g.spec.grace_ms).unwrap_or(0),
    }
}

fn effective_reference(n: &Notice) -> &str {
    if n.reference.is_empty() {
        &n.prompt
    } else {
        &n.reference
    }
}

fn flatten(prompt: &str) -> String {
    prompt.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn coalesce_items(items: &[InteractiveQueueItem]) -> String {
    let mut seen = HashSet::new();
    let mut parts = Vec::new();
    for item in items {
        let flat = flatten(&item.prompt);
        if !flat.is_empty() && seen.insert(flat.clone()) {
            parts.push(flat);
        }
    }
    parts.join(" | ")
}

/// Adapter input envelope (`json-fixture` / `line-fixture`).
pub(crate) fn encode_adapter(
    adapter: &str,
    notice: &Notice,
    selection: &Selection,
) -> Result<Vec<u8>, TransportError> {
    let reference = effective_reference(notice);
    let mut data = match adapter {
        "json-fixture" => serde_json::to_vec(&serde_json::json!({
            "kind": "notice",
            "notice": {"id": notice.id, "reference": reference},
            "selection": {
                "vendor": selection.vendor,
                "model": selection.model,
                "reasoning": selection.reasoning,
            },
        }))?,
        "line-fixture" => {
            let fields = [
                notice.id.as_str(),
                reference,
                selection.vendor.as_str(),
                selection.model.as_str(),
                selection.reasoning.as_str(),
            ];
            if fields.iter().any(|f| f.contains(['\t', '\n', '\r'])) {
                return Err(coded("adapter_input_refused"));
            }
            fields.join("\t").into_bytes()
        }
        _ => return Err(coded("unsupported_adapter")),
    };
    data.push(b'\n');
    if data.len() > sanctuary_wire::RUNNER_MAX_WRITE {
        return Err(coded("adapter_input_refused"));
    }
    Ok(data)
}

fn applied_line_matches(adapter: &str, line: &[u8], id: &str) -> bool {
    match adapter {
        "json-fixture" => serde_json::from_slice::<serde_json::Value>(line)
            .ok()
            .is_some_and(|v| {
                v.get("kind").and_then(|k| k.as_str()) == Some("applied")
                    && v.pointer("/notice/id").and_then(|i| i.as_str()) == Some(id)
            }),
        _ => line
            .strip_prefix(b"applied\t")
            .is_some_and(|rest| rest.split(|b| *b == b'\t').next() == Some(id.as_bytes())),
    }
}

fn wake_env(event: &str, execution: &str, hook_id: &str, message: &str) -> Vec<(String, String)> {
    let mut env = Vec::new();
    for prefix in ["HALIGWARD", "ARCHON"] {
        env.push((format!("{prefix}_WAKE_EVENT"), event.to_owned()));
        env.push((format!("{prefix}_WAKE_EXECUTION"), execution.to_owned()));
        env.push((format!("{prefix}_WAKE_HOOK_ID"), hook_id.to_owned()));
        env.push((format!("{prefix}_WAKE_MESSAGE"), message.to_owned()));
    }
    env
}

fn render_hook_message(hook: &WakeHook, event: &str, execution: &str, detail: &str) -> String {
    if hook.prompt_template.is_empty() {
        let mut msg = format!("[Sanctuary WakeHook] event={event} execution={execution}");
        if !detail.is_empty() {
            msg.push_str(": ");
            msg.push_str(detail);
        }
        msg
    } else {
        hook.prompt_template
            .replace("{{event}}", event)
            .replace("{{execution}}", execution)
            .replace("{{detail}}", detail)
            .replace("{{hook_id}}", &hook.id)
    }
}

fn self_token_from_env() -> Option<Zeroizing<String>> {
    [
        "HALIGWARD_SESSION_SELF_TOKEN",
        "ARCHON_SESSION_SELF_TOKEN",
        "CURATOR_SESSION_SELF_TOKEN",
    ]
    .iter()
    .find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()))
    .map(|v| Zeroizing::new(v.trim().to_owned()))
}

async fn run_check(cmd: &str, workdir: &std::path::Path) -> (bool, String) {
    let mut command = tokio::process::Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(cmd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    if !workdir.as_os_str().is_empty() && workdir.is_dir() {
        command.current_dir(workdir);
    }
    match tokio::time::timeout(CHECK_TIMEOUT, command.output()).await {
        Ok(Ok(out)) if out.status.success() => (true, String::new()),
        Ok(Ok(out)) => {
            let detail = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            let code = out.status.code().unwrap_or(-1);
            let mut reason = format!("check_cmd exit {code}");
            if !detail.is_empty() {
                reason.push_str(": ");
                reason.extend(detail.chars().take(160));
            }
            (false, reason)
        }
        Ok(Err(e)) => (false, format!("check_cmd failed: {e}")),
        Err(_) => (false, "check_cmd timeout".to_owned()),
    }
}

fn runner_req(op: &str, execution: &str, epoch: u64) -> RunnerRequest {
    RunnerRequest {
        op: op.to_owned(),
        execution: execution.to_owned(),
        epoch,
        ..RunnerRequest::default()
    }
}

impl Host {
    pub(crate) fn lock(&self) -> MutexGuard<'_, Inner> {
        lock(&self.inner)
    }

    pub(crate) fn snapshot(&self) -> State {
        let inner = self.lock();
        let mut s = inner.state.clone();
        s.wait_subscribers = i64::try_from(inner.waiters.len()).unwrap_or(i64::MAX);
        s.background_work = inner.background;
        s.program_status = inner.program_status.clone();
        s
    }

    pub(crate) fn shutdown_rx(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    pub(crate) fn is_shutting_down(&self) -> bool {
        *self.shutdown_tx.borrow()
    }

    pub(crate) fn trigger_shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
        self.wake.notify_one();
        let inner = self.lock();
        for n in inner.waiters.values() {
            n.notify_one();
        }
    }

    pub(crate) fn interactive(&self) -> Option<Interactive> {
        lock(&self.interactive).clone()
    }

    /// PID of an external headless runner child process (never the host's own
    /// PID for the in-process nop runner).
    pub(crate) fn external_runner_pid(&self) -> Option<i64> {
        if self.interactive_active() || self.cfg.plan.is_none() {
            return None;
        }
        let pid = self.lock().state.runner_pid;
        let me = i64::from(std::process::id());
        (pid > 1 && pid != me).then_some(pid)
    }

    pub(crate) fn has_queued_records(&self) -> bool {
        self.lock()
            .state
            .records
            .iter()
            .any(|r| r.state == WireRecordState::Queued)
    }

    pub(crate) fn interactive_gen(&self) -> watch::Receiver<u64> {
        self.interactive_gen_tx.subscribe()
    }

    fn bump_interactive_gen(&self) {
        self.interactive_gen_tx
            .send_modify(|g| *g = g.wrapping_add(1));
    }

    fn interactive_active(&self) -> bool {
        lock(&self.interactive).is_some()
    }

    /// Applies `f` to a copy of the state and persists it before publishing.
    /// A refused transition (or capacity refusal) leaves memory and disk
    /// unchanged; an I/O failure poisons the host (fail closed).
    pub(crate) fn commit<T>(
        &self,
        f: impl FnOnce(&mut Inner, &mut State) -> Result<T, TransportError>,
    ) -> Result<T, TransportError> {
        let mut inner = self.lock();
        if inner.poisoned {
            return Err(coded("host_storage_unavailable"));
        }
        let mut next = inner.state.clone();
        let out = f(&mut inner, &mut next)?;
        if next != inner.state {
            next.wait_subscribers = 0;
            next.background_work = 0;
            next.program_status = None;
            let store = lock(&self.store);
            let Some(store) = store.as_ref() else {
                return Err(coded("host_unavailable"));
            };
            match store.write(&next) {
                Ok(()) => inner.state = next,
                Err(
                    e @ (StoreError::StateWriteFailed(_)
                    | StoreError::StateSyncUnknown(_)
                    | StoreError::StateUpdateUnknown),
                ) => {
                    inner.poisoned = true;
                    return Err(e.into());
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(out)
    }

    fn verify_self(&self, token: &str) -> bool {
        match &self.self_token {
            Some(expected) if !token.is_empty() => {
                bool::from(expected.as_bytes().ct_eq(token.trim().as_bytes()))
            }
            _ => false,
        }
    }

    // -----------------------------------------------------------------------
    // Startup
    // -----------------------------------------------------------------------

    pub(crate) fn new(
        cfg: HostConfig,
        store: SessionStore,
        prior: Option<State>,
    ) -> Result<Arc<Self>, TransportError> {
        let global = sanctuary_store::load_global_config(&cfg.home_dir)?;
        let notice_mode = match cfg.notice_mode.as_str() {
            "" | "synthetic" => String::new(),
            _ => return Err(coded("unsupported_notice_mode")),
        };
        if !matches!(cfg.adapter.as_str(), "json-fixture" | "line-fixture") {
            return Err(coded("unsupported_adapter"));
        }
        let mut state = match prior {
            Some(prior) => {
                if prior.execution != cfg.execution {
                    return Err(coded("stored_plan_conflict"));
                }
                if prior.adapter != cfg.adapter {
                    return Err(coded("stored_plan_conflict"));
                }
                prior
            }
            None => {
                validate_selection(&cfg.selection).map_err(|_| coded("invalid_model_selection"))?;
                State {
                    version: 1,
                    notice_mode,
                    execution: cfg.execution.clone(),
                    adapter: cfg.adapter.clone(),
                    selection: cfg.selection.clone(),
                    fence: Some(WireFence::Open),
                    input_state: Some(WireInputState::Unknown),
                    access_mode: Some(WireAccessMode::Local),
                    ..State::default()
                }
            }
        };
        // Access mode: locked is immutable, global ceiling enforced by core.
        let g = core::set_access_mode(
            guard_of(&state),
            cfg.access_mode.into(),
            global.max_access.into(),
        )
        .map_err(core_err)?;
        apply_guard(&mut state, g);
        let mut feats = global.features.clone();
        if cfg.access_mode == WireAccessMode::Locked {
            let locked = sanctuary_store::default_features_for_access(WireAccessMode::Locked);
            feats.external_attach = locked.external_attach;
            feats.external_prompt = locked.external_prompt;
            feats.external_goals = locked.external_goals;
            feats.live_mode_switch = locked.live_mode_switch;
        }
        feats.auto_supervisor_hook = cfg.auto_supervisor_hook && feats.auto_supervisor_hook;
        state.features = Some(feats);
        state.mode = Some(cfg.mode);
        if cfg.mode == WireMode::Interactive {
            state.interactive_backend = Some(cfg.interactive_backend);
            state.interactive_scrollback_lines = cfg.scrollback_lines;
            state.interactive_scroll_mode = Some(cfg.scroll_mode);
            state.interactive_detach_key = cfg.detach_key.clone();
            if cfg.interactive_backend == WireInteractiveBackend::Tmux {
                state.tmux_session = cfg
                    .tmux_session
                    .clone()
                    .unwrap_or_else(|| format!("sanctuary-{}", cfg.execution));
            }
        } else {
            state.interactive_backend = None;
            state.tmux_session = String::new();
        }
        state.epoch = state
            .epoch
            .checked_add(1)
            .ok_or_else(|| coded("sequence_exhausted"))?;
        state.wait_subscribers = 0;
        state.background_work = 0;
        let unstuck = Engine::new(cfg.unstuck_config.as_deref());
        let (shutdown_tx, _) = watch::channel(false);
        let (interactive_gen_tx, _) = watch::channel(0u64);
        Ok(Arc::new_cyclic(|self_ref| Self {
            self_ref: self_ref.clone(),
            store: Mutex::new(Some(store)),
            inner: Mutex::new(Inner {
                state,
                osc_commit_tokens: OSC_COMMIT_BURST,
                ..Inner::default()
            }),
            runner: tokio::sync::Mutex::new(None),
            runner_server: Mutex::new(None),
            runner_exited: Mutex::new(None),
            interactive: Mutex::new(None),
            interactive_gen_tx,
            wake: Notify::new(),
            shutdown_tx,
            unstuck: Mutex::new(unstuck),
            self_token: self_token_from_env(),
            cfg,
        }))
    }

    /// Starts the runner (headless) or interactive backend, claims the
    /// runner at the new epoch, reconciles input/fence and persists.
    pub(crate) async fn start(&self) -> Result<(), TransportError> {
        let mode = self.lock().state.mode.unwrap_or_default();
        let mut healthy = true;
        if mode == WireMode::Interactive {
            self.start_interactive().await?;
        } else {
            healthy = self.ensure_runner().await?;
        }
        let explicit_input = self.cfg.input_state;
        let supervisor_hook = self.supervisor_hook();
        let startup_unknown = self.commit(|_, s| {
            let mut g = guard_of(s);
            let in_flight = unknown_in_flight(s);
            if in_flight > 0 {
                g = core::mark_fence_unknown(g);
            } else if let Ok(next) = core::reconcile_fence(g, healthy, 0) {
                g = next;
            }
            if let Ok(next) = core::reconcile_input_state(g, healthy, in_flight) {
                g = next;
            }
            if let Some(target) = explicit_input {
                if target == WireInputState::SecurityStop {
                    g = core::trigger_security_stop(g);
                } else {
                    g = core::set_input_state(g, target.into()).map_err(core_err)?;
                }
            }
            apply_guard(s, g);
            if let Some(hook) = supervisor_hook
                && !s.wake_hooks.iter().any(|h| h.id == hook.id) {
                    s.wake_hooks.make_mut().push(hook);
                }
            let queued = s
                .records
                .iter()
                .filter(|r| r.state == WireRecordState::Queued)
                .count();
            Ok((s.fence == Some(WireFence::Unknown), s.epoch, in_flight, queued))
        })?;
        let selection = self.lock().state.selection.clone();
        let _ = sanctuary_store::write_selection_env(&self.cfg.state_dir, &selection);
        if startup_unknown.0 {
            let (_, epoch, in_flight, queued) = startup_unknown;
            self.fire_event(
                "intervention_needed",
                &format!("fence:unknown:{epoch}:startup"),
                &format!(
                    "fence is unknown on startup (in_flight_unknown={in_flight}, queued={queued}); delivery paused until reconciled"
                ),
            );
        }
        Ok(())
    }

    fn supervisor_hook(&self) -> Option<WakeHook> {
        let supervisor = self.cfg.supervisor.as_deref()?.trim();
        if supervisor.is_empty() || !self.cfg.auto_supervisor_hook {
            return None;
        }
        Some(WakeHook {
            id: format!("sup-{supervisor}-{}", self.cfg.execution),
            events: GoSlice::from(
                DEFAULT_SUPERVISOR_EVENTS
                    .iter()
                    .map(|s| (*s).to_owned())
                    .collect::<Vec<_>>(),
            ),
            target_execution: supervisor.to_owned(),
            target_socket: self
                .cfg
                .supervisor_socket
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
            once: false,
            ..WakeHook::default()
        })
    }

    /// Start identity token to persist with `runner_pid`: probed live process
    /// identity, or empty string if the probe fails (never fabricates wall-clock
    /// `now`, which could poison future liveness checks).
    async fn runner_started_at_for(&self, pid: i64) -> String {
        if pid <= 1 {
            return String::new();
        }
        util::process_started_at_token_async(pid)
            .await
            .unwrap_or_default()
    }

    /// Ensures a claimed runner link; returns runner health.
    async fn ensure_runner(&self) -> Result<bool, TransportError> {
        let mut link = self.runner.lock().await;
        if link.is_some() {
            return Ok(true);
        }
        let socket = self.cfg.runner_socket.clone();
        if self.cfg.spawn_runner {
            let server = RunnerServer::start(RunnerConfig {
                socket: socket.clone(),
                execution: self.cfg.execution.clone(),
                plan: self.cfg.plan.clone(),
                io_timeout: self.cfg.io_timeout,
                stop_signal: self.cfg.stop_signal.clone(),
            })
            .await?;
            *lock(&self.runner_exited) = Some(server.exited());
            *lock(&self.runner_server) = Some(server);
        }
        let mut client = RunnerClient::dial(&socket, self.cfg.io_timeout).await?;
        let epoch = self.lock().state.epoch;
        let resp = client
            .call(&runner_req("claim", &self.cfg.execution, epoch))
            .await?;
        if resp.code != "ok" {
            return Err(TransportError::coded(
                "runner_claim_refused",
                resp.code.clone(),
            ));
        }
        let instance = resp.instance.clone();
        let pid = resp.pid;
        // Never probe an already-exited runner's PID (it may already have been recycled).
        let started_at = if resp.exited {
            String::new()
        } else {
            self.runner_started_at_for(pid).await
        };
        self.commit(|_, s| {
            s.runner_instance = instance;
            s.runner_pid = pid;
            s.runner_started_at = started_at;
            Ok(())
        })?;
        *link = Some(RunnerLink {
            client,
            epoch,
            offset: resp.base_offset,
            partial: Vec::new(),
        });
        Ok(!resp.exited)
    }

    async fn start_interactive(&self) -> Result<(), TransportError> {
        let (backend, tmux_session, scrollback) = {
            let s = &self.lock().state;
            (
                s.interactive_backend.unwrap_or_default(),
                s.tmux_session.clone(),
                s.interactive_scrollback_lines,
            )
        };
        let command: Vec<String> = match self.cfg.cmd.as_deref().map(str::trim) {
            Some(cmd) if !cmd.is_empty() => {
                vec!["/bin/sh".to_owned(), "-c".to_owned(), cmd.to_owned()]
            }
            _ => Vec::new(),
        };
        let interactive = match backend {
            WireInteractiveBackend::Native => {
                if command.is_empty() {
                    return Err(coded("invalid_interactive_command"));
                }
                let mut env: Vec<(String, String)> = std::env::vars()
                    .filter(|(k, _)| {
                        !matches!(
                            k.as_str(),
                            "HALIGWARD_SANCTUARY_DETACHED"
                                | "ARCHON_SANCTUARY_DETACHED"
                                | "CURATOR_SANCTUARY_DETACHED"
                        )
                    })
                    .collect();
                for prefix in ["HALIGWARD", "ARCHON", "CURATOR"] {
                    env.push((
                        format!("{prefix}_SESSION_EXECUTION"),
                        self.cfg.execution.clone(),
                    ));
                }
                env.push(("TERM".to_owned(), "xterm-256color".to_owned()));
                let session = NativeSession::start(&StartSpec {
                    command,
                    env,
                    workdir: self.cfg.workspace.clone(),
                    rows: 40,
                    cols: 120,
                    scrollback_lines: scrollback,
                })?;
                let pid = session.pid();
                let started_at = self.runner_started_at_for(pid).await;
                self.commit(|_, s| {
                    s.runner_pid = pid;
                    s.runner_started_at = started_at;
                    s.native_session = format!("native-{pid}");
                    Ok(())
                })?;
                Interactive::Native(session)
            }
            WireInteractiveBackend::Tmux => {
                let tmux = TmuxBackend {
                    session: tmux_session,
                };
                if !tmux.is_alive().await {
                    if command.is_empty() {
                        return Err(coded("tmux_session_missing"));
                    }
                    tmux.start(&self.cfg.workspace, &command).await?;
                }
                if let Some(pid) = tmux.process_pid().await {
                    let started_at = self.runner_started_at_for(pid).await;
                    self.commit(|_, s| {
                        s.runner_pid = pid;
                        s.runner_started_at = started_at;
                        Ok(())
                    })?;
                }
                Interactive::Tmux(tmux)
            }
        };
        *lock(&self.interactive) = Some(interactive);
        self.bump_interactive_gen();
        Ok(())
    }

    pub(crate) fn runner_exited(&self) -> Option<watch::Receiver<bool>> {
        lock(&self.runner_exited).clone()
    }

    /// Final teardown: stop workloads, release the runner, remove sockets.
    pub(crate) async fn close(&self) {
        if let Some(Interactive::Native(session)) = self.interactive() {
            let _ = session.stop(Duration::from_secs(2)).await;
        }
        {
            let mut link = self.runner.lock().await;
            if let Some(link) = link.as_mut() {
                let req = runner_req("release", &self.cfg.execution, link.epoch);
                let _ = tokio::time::timeout(Duration::from_secs(2), link.client.call(&req)).await;
            }
            *link = None;
        }
        let server = lock(&self.runner_server).take();
        if let Some(server) = server {
            server.shutdown().await;
        }
        // Unlink host.sock while still holding host.lock, then release the
        // lock deterministically even if tasks still hold `Arc<Host>` clones.
        let _ = std::fs::remove_file(&self.cfg.host_socket);
        drop(lock(&self.store).take());
    }

    // -----------------------------------------------------------------------
    // Headless mailbox
    // -----------------------------------------------------------------------

    fn check_external(&self, s: &State, allowed: bool) -> Result<(), TransportError> {
        if s.access_mode == Some(WireAccessMode::Locked) || !allowed {
            return Err(coded("access_locked"));
        }
        Ok(())
    }

    /// Appends a record via the core mailbox verdict (`enqueue_record`).
    fn enqueue_record(&self, notice: Notice) -> Result<Record, TransportError> {
        validate_notice(&notice).map_err(|_| coded("invalid_notice"))?;
        let adapter = self.cfg.adapter.clone();
        self.commit(|_, s| {
            encode_adapter(&adapter, &notice, &s.selection)?;
            let digest = digest_notice_mode(&s.notice_mode, &notice, &s.selection);
            if let Some(existing) = s.records.iter().find(|r| r.notice.id == notice.id) {
                if existing.digest != digest {
                    return Err(coded("request_conflict"));
                }
                return Ok(existing.clone());
            }
            let g = guard_of(s);
            core::check_not_stop_requested(g).map_err(core_err)?;
            core::check_not_security_stopped(g).map_err(core_err)?;
            let outcome = core::enqueue_record(mailbox_of(s)).map_err(core_err)?;
            let records = s.records.make_mut();
            for _ in 0..outcome.evicted_applied {
                if records.first().map(|r| r.state) == Some(WireRecordState::Applied) {
                    records.remove(0);
                } else {
                    return Err(coded("queue_capacity_exceeded"));
                }
            }
            let record = Record {
                notice,
                digest,
                sequence: outcome.assigned_sequence,
                state: WireRecordState::Queued,
                ..Record::default()
            };
            records.push(record.clone());
            s.sequence = outcome.state.sequence;
            Ok(record)
        })
        .inspect(|_| self.wake.notify_one())
    }

    /// One headless delivery: queued -> unknown -> runner write -> applied.
    /// Returns `Ok(true)` when a record was settled.
    pub(crate) async fn deliver_one(&self) -> Result<bool, TransportError> {
        // Fast check without spawning `ps` on idle ticks: skip immediately when
        // delivery is not admitted or there is nothing queued.
        {
            let inner = self.lock();
            let s = &inner.state;
            if core::admit_delivery(guard_of(s)).is_err()
                || unknown_in_flight(s) > 0
                || !s.records.iter().any(|r| r.state == WireRecordState::Queued)
            {
                return Ok(false);
            }
        }
        // Gate external headless runners (e.g. `run_lead.sh` invoking a long-
        // running `agy` child after echoing `applied`) while descendant work is
        // still active so the next queued notice is not piped prematurely into
        // a blocked stdin and timed out into `fence: unknown` (BUG-006).
        if let Some(runner_pid) = self.external_runner_pid()
            && !util::descendant_pids(runner_pid).await.is_empty()
        {
            return Ok(false);
        }
        let mut link_guard = self.runner.lock().await;
        let Some(link) = link_guard.as_mut() else {
            return Ok(false);
        };
        let picked = self.commit(|_, s| {
            if core::admit_delivery(guard_of(s)).is_err() || unknown_in_flight(s) > 0 {
                return Ok(None);
            }
            let Some(idx) = s
                .records
                .iter()
                .position(|r| r.state == WireRecordState::Queued)
            else {
                return Ok(None);
            };
            let records = s.records.make_mut();
            records[idx].state = WireRecordState::Unknown;
            Ok(Some((records[idx].clone(), s.selection.clone())))
        })?;
        let Some((record, selection)) = picked else {
            return Ok(false);
        };
        let id = record.notice.id.clone();
        let seq = record.sequence;
        let result = self.drive_runner(link, &record, &selection).await;
        match result {
            Ok(()) => {
                self.commit(|_, s| {
                    let next = core::mark_applied(mailbox_of(s)).map_err(core_err)?;
                    let records = s.records.make_mut();
                    let Some(rec) = records.iter_mut().find(|r| r.notice.id == id) else {
                        return Err(coded("state_update_unknown"));
                    };
                    rec.state = WireRecordState::Applied;
                    s.sequence = next.sequence;
                    Ok(())
                })?;
                self.lock().idle_since = Some(Instant::now());
                Ok(true)
            }
            Err(e) => {
                let transitioned = self
                    .commit(|_, s| {
                        let prev = s.fence;
                        let g = core::mark_fence_unknown(guard_of(s));
                        apply_guard(s, g);
                        let queued = s
                            .records
                            .iter()
                            .filter(|r| r.state == WireRecordState::Queued)
                            .count();
                        Ok((prev != Some(WireFence::Unknown), s.epoch, queued))
                    })
                    .unwrap_or((false, 0, 0));
                drop(link_guard);
                if transitioned.0 {
                    let (_, epoch, queued) = transitioned;
                    self.fire_event(
                        "intervention_needed",
                        &format!("fence:unknown:{epoch}:seq{seq}"),
                        &format!(
                            "fence transitioned to unknown (reason={}, blocked_id={id}, seq={seq}, queued={queued}); delivery paused until reconciled",
                            e.code()
                        ),
                    );
                }
                Err(e)
            }
        }
    }

    /// Drains unread stdout from a live headless runner while `fence == Unknown`
    /// and promotes any `Unknown` record whose delayed `applied` line has now
    /// arrived. Once all `Unknown` records are proven applied and the runner is
    /// healthy, reopens the fence through Lean-4-verified `core::reconcile_fence`
    /// and wakes delivery (BUG-006; parity with Go `reconcileAppliedFixtureRecords`).
    pub(crate) async fn reconcile_runner_applied(&self, blocking_lock: bool) -> bool {
        if self.interactive_active() || self.is_shutting_down() {
            return false;
        }
        let (execution, unknown_ids) = {
            let inner = self.lock();
            let s = &inner.state;
            if s.frozen
                || s.stop_requested
                || s.security_stopped
                || s.fence != Some(WireFence::Unknown)
            {
                return false;
            }
            let ids: Vec<String> = s
                .records
                .iter()
                .filter(|r| r.state == WireRecordState::Unknown)
                .map(|r| r.notice.id.clone())
                .collect();
            if ids.is_empty() {
                return false;
            }
            (s.execution.clone(), ids)
        };
        let mut link_guard = if blocking_lock {
            self.runner.lock().await
        } else {
            match self.runner.try_lock() {
                Ok(g) => g,
                Err(_) => return false,
            }
        };
        let Some(link) = link_guard.as_mut() else {
            return false;
        };
        let Ok(st) = link
            .client
            .call(&runner_req("status", &execution, link.epoch))
            .await
        else {
            return false;
        };
        if st.code != "ok" || st.overflow {
            return false;
        }
        let runner_healthy = !st.exited && !st.overflow;
        let mut matched_ids = HashSet::new();
        for _ in 0..16 {
            if link.offset >= st.offset {
                break;
            }
            let mut read = runner_req("read", &execution, link.epoch);
            read.offset = link.offset;
            let Ok(resp) = link.client.call(&read).await else {
                break;
            };
            if resp.code != "ok" {
                break;
            }
            let next_offset = resp.offset;
            if !resp.data.is_empty() {
                self.append_output(link.offset, &resp.data);
                link.partial.extend_from_slice(&resp.data);
                while let Some(pos) = link.partial.iter().position(|b| *b == b'\n') {
                    let line: Vec<u8> = link.partial.drain(..=pos).collect();
                    let line = line
                        .strip_suffix(b"\n")
                        .unwrap_or(&line)
                        .strip_suffix(b"\r")
                        .unwrap_or(&line);
                    for id in &unknown_ids {
                        if applied_line_matches(&self.cfg.adapter, line, id) {
                            matched_ids.insert(id.clone());
                        }
                    }
                }
                if link.partial.len() > RUNNER_PARTIAL_CAP {
                    link.partial.clear();
                }
            }
            if next_offset > link.offset {
                let mut consume = runner_req("consume", &execution, link.epoch);
                consume.offset = next_offset;
                if !matches!(link.client.call(&consume).await, Ok(c) if c.code == "ok") {
                    break;
                }
                link.offset = next_offset;
            }
            if resp.at_tail || resp.data.is_empty() {
                break;
            }
        }
        drop(link_guard);
        if matched_ids.is_empty() {
            return false;
        }
        let reopened = self
            .commit(|_, s| {
                if s.frozen
                    || s.stop_requested
                    || s.security_stopped
                    || s.fence != Some(WireFence::Unknown)
                {
                    return Ok(false);
                }
                let indices: Vec<usize> = s
                    .records
                    .iter()
                    .enumerate()
                    .filter(|(_, r)| {
                        r.state == WireRecordState::Unknown && matched_ids.contains(&r.notice.id)
                    })
                    .map(|(i, _)| i)
                    .collect();
                if indices.is_empty() {
                    return Ok(false);
                }
                for idx in indices {
                    let next = core::mark_applied(mailbox_of(s)).map_err(core_err)?;
                    s.records.make_mut()[idx].state = WireRecordState::Applied;
                    s.sequence = next.sequence;
                }
                let remaining = unknown_in_flight(s);
                if remaining == 0 && runner_healthy {
                    let g = core::reconcile_fence(guard_of(s), true, 0).map_err(core_err)?;
                    apply_guard(s, g);
                    Ok(g.fence == Fence::Open)
                } else {
                    Ok(false)
                }
            })
            .unwrap_or(false);
        if reopened {
            self.lock().idle_since = Some(Instant::now());
            self.notify_waiters();
            self.wake.notify_one();
        }
        reopened
    }

    async fn runner_is_healthy(&self) -> bool {
        if let Some(interactive) = self.interactive() {
            return match interactive {
                Interactive::Native(s) => s.is_alive(),
                Interactive::Tmux(t) => t.is_alive().await,
            };
        }
        let execution = self.lock().state.execution.clone();
        let mut link_guard = self.runner.lock().await;
        let Some(link) = link_guard.as_mut() else {
            return false;
        };
        matches!(
            link.client
                .call(&runner_req("status", &execution, link.epoch))
                .await,
            Ok(st) if st.code == "ok" && !st.exited && !st.overflow
        )
    }

    async fn drive_runner(
        &self,
        link: &mut RunnerLink,
        record: &Record,
        selection: &Selection,
    ) -> Result<(), TransportError> {
        let data = encode_adapter(&self.cfg.adapter, &record.notice, selection)?;
        let mut req = runner_req("write", &self.cfg.execution, link.epoch);
        req.sequence = record.sequence;
        req.digest = hex::encode(Sha256::digest(&data));
        req.data = GoBytes::from(data);
        let resp = link.client.call(&req).await?;
        if resp.code != "written" {
            return Err(TransportError::coded("runner_write_failed", resp.code));
        }
        {
            let mut inner = self.lock();
            inner.runner_writes = inner.runner_writes.max(resp.writes);
        }
        let wait = if self.cfg.io_timeout.is_zero() {
            Duration::from_secs(5)
        } else {
            self.cfg.io_timeout
        };
        let deadline = Instant::now() + wait * 3;
        loop {
            let mut read = runner_req("read", &self.cfg.execution, link.epoch);
            read.offset = link.offset;
            let resp = link.client.call(&read).await?;
            match resp.code.as_str() {
                "ok" => {}
                "read_timeout" if Instant::now() < deadline => continue,
                other => return Err(TransportError::coded("runner_read_failed", other)),
            }
            let next_offset = resp.offset;
            self.append_output(link.offset, &resp.data);
            link.partial.extend_from_slice(&resp.data);
            let mut found = false;
            while let Some(pos) = link.partial.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = link.partial.drain(..=pos).collect();
                let line = line
                    .strip_suffix(b"\n")
                    .unwrap_or(&line)
                    .strip_suffix(b"\r")
                    .unwrap_or(&line);
                if applied_line_matches(&self.cfg.adapter, line, &record.notice.id) {
                    found = true;
                }
            }
            if link.partial.len() > RUNNER_PARTIAL_CAP {
                link.partial.clear();
            }
            let mut consume = runner_req("consume", &self.cfg.execution, link.epoch);
            consume.offset = next_offset;
            let c = link.client.call(&consume).await?;
            if c.code != "ok" {
                return Err(TransportError::coded("runner_consume_failed", c.code));
            }
            link.offset = next_offset;
            if found {
                return Ok(());
            }
            if resp.exited || resp.output_ended {
                if resp.at_tail {
                    return Err(coded("runner_exited"));
                }
            } else if Instant::now() >= deadline {
                return Err(coded("delivery_timeout"));
            }
        }
    }

    fn append_output(&self, offset: i64, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let mut inner = self.lock();
        if inner.output_log.is_empty() {
            inner.output_base = offset;
        }
        inner.output_log.extend_from_slice(data);
        let overflow = inner.output_log.len().saturating_sub(OUTPUT_LOG_CAP);
        if overflow > 0 {
            inner.output_log.drain(..overflow);
            inner.output_base += i64::try_from(overflow).unwrap_or(0);
        }
    }

    // -----------------------------------------------------------------------
    // Tier-1 / Tier-2 interactive queue
    // -----------------------------------------------------------------------

    pub(crate) fn has_waiters(&self) -> bool {
        !self.lock().waiters.is_empty()
    }

    /// Routes a host-originated prompt: interactive/wait queue when active,
    /// headless record otherwise.
    fn route(&self, source: &str, notice: Notice, urgent: bool) -> Result<(), TransportError> {
        if self.interactive_active() || self.has_waiters() {
            let prompt = if notice.prompt.is_empty() {
                notice.reference.clone()
            } else {
                notice.prompt.clone()
            };
            self.enqueue_interactive(source, &prompt, urgent)
        } else {
            self.enqueue_record(notice).map(|_| ())
        }
    }

    pub(crate) fn enqueue_interactive(
        &self,
        source: &str,
        prompt: &str,
        urgent: bool,
    ) -> Result<(), TransportError> {
        self.enqueue_interactive_with_id(None, source, prompt, urgent)
    }

    pub(crate) fn enqueue_interactive_with_id(
        &self,
        explicit_id: Option<&str>,
        source: &str,
        prompt: &str,
        urgent: bool,
    ) -> Result<(), TransportError> {
        let prompt = prompt.trim();
        if prompt.is_empty() {
            return Err(coded("empty_prompt"));
        }
        let id = explicit_id
            .filter(|s| !s.is_empty())
            .map_or_else(|| format!("iq-{}", util::now_nanos()), str::to_owned);
        let item = InteractiveQueueItem {
            id,
            source: source.to_owned(),
            prompt: prompt.to_owned(),
            created_at: util::now_rfc3339(),
            urgent,
        };
        self.commit(|_, s| {
            let q = s.pending_interactive.make_mut();
            let is_reminder = source.starts_with("reminder:");
            let existing = q.iter().position(|e| {
                (is_reminder && e.source == source) || e.prompt == prompt
            });
            let mut item = item;
            if let Some(idx) = existing {
                let prior = q.remove(idx);
                item.urgent |= prior.urgent;
                if !is_reminder || prior.source != source {
                    // Identical prompt: keep the queued copy (dedupe).
                    item = InteractiveQueueItem {
                        urgent: item.urgent,
                        ..prior
                    };
                }
                if !item.urgent {
                    q.insert(idx.min(q.len()), item);
                    return Ok(());
                }
            }
            if item.urgent {
                let at = q.iter().take_while(|e| e.urgent).count();
                q.insert(at, item);
            } else {
                q.push(item);
            }
            let bytes: usize = q.iter().map(|e| e.prompt.len() + e.source.len()).sum();
            if q.len() > MAX_PENDING_ITEMS || bytes > MAX_PENDING_BYTES {
                return Err(coded("queue_capacity_exceeded"));
            }
            Ok(())
        })?;
        self.notify_waiters();
        self.wake.notify_one();
        Ok(())
    }

    pub(crate) fn notify_waiters(&self) {
        let inner = self.lock();
        for n in inner.waiters.values() {
            n.notify_one();
        }
    }

    pub(crate) fn register_waiter(&self) -> Result<(u64, Arc<Notify>), TransportError> {
        let mut inner = self.lock();
        if self.is_shutting_down() || inner.poisoned {
            return Err(coded("host_unavailable"));
        }
        if inner.waiters.len() >= sanctuary_wire::MAX_WAIT_SUBSCRIBERS {
            return Err(coded("wait_capacity_exceeded"));
        }
        inner.wait_next += 1;
        let id = inner.wait_next;
        let notify = Arc::new(Notify::new());
        inner.waiters.insert(id, notify.clone());
        Ok((id, notify))
    }

    pub(crate) fn unregister_waiter(&self, id: u64) {
        self.lock().waiters.remove(&id);
        self.wake.notify_one();
    }

    /// Core safety gate for Tier-1 delivery: never while frozen, security-
    /// stopped, stop-requested, or with a fence that is not `Open` (`Held`
    /// or `Unknown`). Input state is not consulted: the waiter itself is the
    /// agent asking for its next prompt.
    pub(crate) fn wait_delivery_admitted(s: &State) -> bool {
        let g = guard_of(s);
        core::check_not_security_stopped(g).is_ok()
            && core::check_not_stop_requested(g).is_ok()
            && core::check_not_frozen(g).is_ok()
            && core::check_fence_open(g.fence).is_ok()
    }

    pub(crate) fn claim_for_wait(&self) -> Option<WaitDelivery> {
        let mut inner = self.lock();
        if self.is_shutting_down()
            || inner.poisoned
            || !Self::wait_delivery_admitted(&inner.state)
            || inner.state.pending_interactive.is_empty()
            || inner.wait_delivering
        {
            return None;
        }
        let items = inner.state.pending_interactive.as_slice().to_vec();
        inner.wait_delivering = true;
        inner.wait_seq += 1;
        let delivery_id = format!("wd-{}-{}", util::now_nanos(), inner.wait_seq);
        Some(WaitDelivery {
            delivery_id,
            combined: coalesce_items(&items),
            items: GoSlice::from(items),
        })
    }

    pub(crate) fn ack_wait(&self, items: &[InteractiveQueueItem]) -> Result<(), TransportError> {
        let acked: HashSet<&str> = items.iter().map(|i| i.id.as_str()).collect();
        let result = self.commit(|inner, s| {
            inner.wait_delivering = false;
            s.pending_interactive
                .make_mut()
                .retain(|i| !acked.contains(i.id.as_str()));
            Ok(())
        });
        self.lock().wait_delivering = false;
        self.notify_waiters();
        result
    }

    pub(crate) fn release_wait(&self) {
        self.lock().wait_delivering = false;
        self.notify_waiters();
    }

    /// Tier-2: paste the coalesced queue when the input box is ready and the
    /// core admits delivery. Tier-1 waiters always take precedence.
    pub(crate) async fn flush_interactive(&self) -> Result<bool, TransportError> {
        if self.has_waiters() {
            self.notify_waiters();
            return Ok(false);
        }
        let Some(interactive) = self.interactive() else {
            return Ok(false);
        };
        let items = {
            let inner = self.lock();
            if inner.state.pending_interactive.is_empty()
                || core::admit_delivery(guard_of(&inner.state)).is_err()
            {
                return Ok(false);
            }
            inner.state.pending_interactive.as_slice().to_vec()
        };
        let screen = self.capture(&interactive).await;
        if !unstuck::is_input_ready(&screen).0 {
            return Ok(false);
        }
        let combined = coalesce_items(&items);
        match &interactive {
            Interactive::Native(session) => session.paste(&combined).await?,
            Interactive::Tmux(tmux) => {
                let id = items.first().map(|i| i.id.as_str()).unwrap_or("queue");
                tmux.paste(id, &combined).await?;
            }
        }
        let ids: HashSet<String> = items.into_iter().map(|i| i.id).collect();
        self.commit(|inner, s| {
            s.pending_interactive
                .make_mut()
                .retain(|i| !ids.contains(&i.id));
            let g = core::set_input_state(guard_of(s), InputState::Busy).map_err(core_err)?;
            apply_guard(s, g);
            // Host-submitted prompt supersedes any stale child idle/done/error
            // authority so a subsequent tick cannot revert Busy back to Idle.
            if inner.program_status.as_ref().is_some_and(|p| {
                matches!(
                    p.state,
                    sanctuary_wire::Osc7501State::Idle
                        | sanctuary_wire::Osc7501State::Done
                        | sanctuary_wire::Osc7501State::Error
                )
            }) {
                inner.program_status_from_child = false;
                inner.program_status_at = None;
                inner.osc_input_dirty = None;
                inner.program_status_seq = inner.program_status_seq.wrapping_add(1);
            }
            Ok(())
        })?;
        Ok(true)
    }

    async fn capture(&self, interactive: &Interactive) -> String {
        match interactive {
            Interactive::Native(session) => session.capture_screen(),
            Interactive::Tmux(tmux) => tmux.capture_screen().await.unwrap_or_default(),
        }
    }

    // -----------------------------------------------------------------------
    // Control operations
    // -----------------------------------------------------------------------

    pub(crate) async fn op_enqueue(&self, req: &Request) -> Result<Vec<i64>, TransportError> {
        let mut notice = req.notice.clone();
        if notice.interrupt {
            notice.urgent = true;
        }
        let state = self.snapshot();
        self.check_external(&state, features(&state).external_prompt)?;
        validate_notice(&notice).map_err(|_| coded("invalid_notice"))?;
        let waiters = self.has_waiters();
        if let Some(interactive) = self.interactive().filter(|_| !waiters)
            && notice.interrupt && !state.frozen {
                match &interactive {
                    Interactive::Native(s) => {
                        let _ = s.send_keys("<Esc>");
                    }
                    Interactive::Tmux(t) => {
                        let _ = t.send_keys("<Esc>").await;
                    }
                }
            }
        if self.interactive_active() || waiters {
            let prompt = if notice.prompt.is_empty() {
                notice.reference.clone()
            } else {
                notice.prompt.clone()
            };
            self.enqueue_interactive_with_id(
                Some(&notice.id),
                "enqueue",
                &prompt,
                notice.urgent,
            )?;
            return Ok(Vec::new());
        }
        let mut interrupted = Vec::new();
        if notice.interrupt && !state.frozen && state.runner_pid > 1 {
            // Only verified descendants of the runner child, never the runner
            // itself, PID <= 1 or this host.
            let me = i64::from(std::process::id());
            for pid in util::descendant_pids(state.runner_pid).await {
                if pid > 1 && pid != me && pid != state.runner_pid
                    && let Ok(raw) = i32::try_from(pid)
                        && nix::sys::signal::kill(
                            nix::unistd::Pid::from_raw(raw),
                            nix::sys::signal::Signal::SIGINT,
                        )
                        .is_ok()
                        {
                            interrupted.push(pid);
                        }
            }
        }
        self.enqueue_record(notice)?;
        Ok(interrupted)
    }

    pub(crate) async fn op_fence(&self, release: bool) -> Result<(), TransportError> {
        if release && self.lock().state.fence == Some(WireFence::Unknown) {
            if self.reconcile_runner_applied(true).await {
                return Ok(());
            }
            // If zero unknown records remain in flight, allow verified
            // reconciliation of a healthy runner via `core::reconcile_fence`.
            if unknown_in_flight(&self.snapshot()) == 0 && self.runner_is_healthy().await {
                let reconciled = self.commit(|_, s| {
                    if s.fence != Some(WireFence::Unknown) || unknown_in_flight(s) != 0 {
                        return Ok(false);
                    }
                    let g = core::reconcile_fence(guard_of(s), true, 0).map_err(core_err)?;
                    apply_guard(s, g);
                    Ok(g.fence == Fence::Open)
                })?;
                if reconciled {
                    self.notify_waiters();
                    self.wake.notify_one();
                    return Ok(());
                }
            }
        }
        let held_notice = self.commit(|_, s| {
            let prev = s.fence;
            let g = guard_of(s);
            let next = if release {
                core::release_fence(g)
            } else {
                core::hold_fence(g)
            }
            .map_err(core_err)?;
            apply_guard(s, next);
            let queued = s
                .records
                .iter()
                .filter(|r| r.state == WireRecordState::Queued)
                .count();
            Ok((
                !release && prev != Some(WireFence::Held),
                s.epoch,
                s.sequence,
                queued,
            ))
        })?;
        if held_notice.0 {
            let (_, epoch, seq, queued) = held_notice;
            self.fire_event(
                "intervention_needed",
                &format!("fence:held:{epoch}:seq{seq}"),
                &format!(
                    "fence transitioned to held (queued={queued}); queue dispatch paused until release"
                ),
            );
        }
        if release {
            // A released fence may unblock a parked Tier-1 waiter or headless queue.
            self.notify_waiters();
            self.wake.notify_one();
        }
        Ok(())
    }

    pub(crate) fn op_observe(&self, offset: i64) -> RunnerResponse {
        let inner = self.lock();
        let base = inner.output_base;
        let end = base + i64::try_from(inner.output_log.len()).unwrap_or(0);
        let start = offset.clamp(base, end);
        let from = usize::try_from(start - base).unwrap_or(0);
        let mut data = inner.output_log[from..].to_vec();
        if let Some(Interactive::Native(session)) = lock(&self.interactive).as_ref() {
            data = session.replay();
        }
        RunnerResponse {
            protocol_version: sanctuary_wire::RUNNER_PROTOCOL_VERSION,
            write_receipt_version: sanctuary_wire::RUNNER_WRITE_RECEIPT_VERSION,
            code: "ok".to_owned(),
            instance: inner.state.runner_instance.clone(),
            epoch: inner.state.epoch,
            pid: inner.state.runner_pid,
            data: GoBytes::from(data),
            offset: end,
            base_offset: base,
            at_tail: true,
            writes: inner.runner_writes,
            ..RunnerResponse::default()
        }
    }

    /// `stop`: core `request_stop`, stop runner (term -> SIGTERM -> SIGKILL)
    /// and any native PTY child, then exit the host loop.
    pub(crate) async fn op_stop(&self) -> Result<RunnerResponse, TransportError> {
        self.commit(|_, s| {
            apply_guard(s, core::request_stop(guard_of(s)));
            Ok(())
        })?;
        let mut result = RunnerResponse {
            code: "stopped".to_owned(),
            ..RunnerResponse::default()
        };
        {
            let mut link = self.runner.lock().await;
            if let Some(link) = link.as_mut() {
                let req = runner_req("stop", &self.cfg.execution, link.epoch);
                result = link.client.call(&req).await?;
            }
        }
        if let Some(Interactive::Native(session)) = self.interactive() {
            session.stop(Duration::from_secs(3)).await?;
        }
        if let Some(Interactive::Tmux(tmux)) = self.interactive()
            && self.cfg.cmd.is_some() {
                let _ = tmux.stop().await;
            }
        self.trigger_shutdown();
        Ok(result)
    }

    fn goal_auth(&self, token: &str) -> Result<bool, TransportError> {
        let is_self = self.verify_self(token);
        let s = self.snapshot();
        let f = features(&s);
        if is_self && f.agent_self_goals {
            return Ok(true);
        }
        self.check_external(&s, f.external_goals)?;
        Ok(false)
    }

    pub(crate) fn op_goal_set(&self, req: &Request) -> Result<(), TransportError> {
        let is_self = self.goal_auth(&req.self_token)?;
        let Some(goal) = req.goal.as_ref() else {
            return Err(coded("invalid_goal_objective"));
        };
        if !features(&self.snapshot()).goal_chain {
            return Err(coded("goal_chain_disabled"));
        }
        let status = build_goal(goal, is_self)?;
        self.commit(|inner, s| {
            inner.check_result = None;
            inner.last_nudge = None;
            s.goal = Some(status.clone());
            Ok(())
        })?;
        self.wake.notify_one();
        Ok(())
    }

    pub(crate) fn op_goal_clear(&self, req: &Request) -> Result<(), TransportError> {
        self.goal_auth(&req.self_token)?;
        self.commit(|inner, s| {
            inner.check_result = None;
            s.goal = None;
            Ok(())
        })
    }

    pub(crate) async fn op_goal_advance(&self, req: &Request) -> Result<(), TransportError> {
        self.goal_auth(&req.self_token)?;
        let (check, tag) = {
            let s = &self.lock().state;
            let goal = s.goal.as_ref().ok_or_else(|| coded("goal_not_active"))?;
            core::check_goal_active(goal.state.into()).map_err(core_err)?;
            let idx = usize::try_from(goal.current_index).unwrap_or(usize::MAX);
            let step = goal.steps.get(idx).ok_or_else(|| coded("goal_not_active"))?;
            (step.check_cmd.clone(), GoalTag::of(goal))
        };
        let (ok, reason) = if check.trim().is_empty() {
            (true, String::new())
        } else {
            run_check(&check, &self.cfg.workspace).await
        };
        self.advance_goal(&tag, ok, &reason)
    }

    /// Applies the core `goal_advance` verdict and its follow-up effects,
    /// only to the exact goal step `tag` was evaluated for (a goal replaced
    /// or advanced meanwhile refuses with `goal_not_active`).
    fn advance_goal(&self, tag: &GoalTag, ok: bool, reason: &str) -> Result<(), TransportError> {
        let outcome = self.commit(|_, s| {
            let Some(goal) = s.goal.as_mut() else {
                return Err(coded("goal_not_active"));
            };
            if !tag.matches(goal) {
                return Err(coded("goal_not_active"));
            }
            let out = match core::goal_advance(goal_chain(goal), ok) {
                Ok(out) => out,
                Err(core::CoreError::GoalPredicateUnmet) => {
                    goal.predicate_satisfied = false;
                    goal.last_reason = reason.to_owned();
                    return Ok(Err(TransportError::coded(
                        "goal_predicate_unmet",
                        format!("goal_predicate_unmet:{reason}"),
                    )));
                }
                Err(e) => return Err(core_err(e)),
            };
            apply_chain(goal, out.state);
            goal.predicate_satisfied = true;
            goal.last_reason = String::new();
            Ok(Ok((out.action, goal.clone())))
        })?;
        let (action, goal) = outcome?;
        self.lock().check_result = None;
        let total = goal.steps.len();
        match action {
            GoalAction::AdvanceStep => {
                self.route("goal", internal_notice("goal", &step_prompt(&goal)), false)?;
                let key = format!("goal_step:{}:{}", goal.spec.id, goal.current_index);
                let detail = format!("advanced to step {}/{total}", goal.current_index + 1);
                self.fire_event("goal_step", &key, &detail);
            }
            GoalAction::CompleteGoal => {
                let key = format!("goal_completed:{}", goal.spec.id);
                self.fire_event("goal_completed", &key, "goal chain completed");
            }
            _ => {}
        }
        Ok(())
    }

    pub(crate) async fn op_switch_mode(&self, req: &Request) -> Result<(), TransportError> {
        let mode = req.parsed_mode().ok_or_else(|| coded("invalid_mode"))?;
        let backend = if req.interactive_backend.is_empty() {
            WireInteractiveBackend::Native
        } else {
            req.parsed_interactive_backend()
                .ok_or_else(|| coded("invalid_interactive_backend"))?
        };
        let s = self.snapshot();
        self.check_external(&s, features(&s).live_mode_switch)?;
        let current = s.mode.unwrap_or_default();
        if current == mode
            && (mode == WireMode::Headless || s.interactive_backend == Some(backend))
        {
            return Ok(());
        }
        // Tear down the old workload.
        if let Some(Interactive::Native(session)) = self.interactive() {
            session.stop(Duration::from_secs(2)).await?;
        }
        *lock(&self.interactive) = None;
        self.bump_interactive_gen();
        {
            let mut inner = self.lock();
            inner.program_status = None;
            inner.program_status_from_child = false;
            inner.program_status_at = None;
            inner.osc_input_dirty = None;
            inner.program_status_seq = inner.program_status_seq.wrapping_add(1);
        }
        let execution = self.cfg.execution.clone();
        let new_epoch = self.commit(|_, s| {
            s.epoch = s.epoch.checked_add(1).ok_or_else(|| coded("sequence_exhausted"))?;
            s.mode = Some(mode);
            if mode == WireMode::Interactive {
                s.interactive_backend = Some(backend);
                if backend == WireInteractiveBackend::Tmux && s.tmux_session.is_empty() {
                    s.tmux_session = format!("sanctuary-{execution}");
                }
            } else {
                s.interactive_backend = None;
            }
            Ok(s.epoch)
        })?;
        {
            let mut link = self.runner.lock().await;
            if let Some(l) = link.as_mut() {
                let _ = l
                    .client
                    .call(&runner_req("release", &execution, l.epoch))
                    .await;
                let resp = l
                    .client
                    .call(&runner_req("claim", &execution, new_epoch))
                    .await?;
                if resp.code != "ok" {
                    *link = None;
                } else {
                    l.epoch = new_epoch;
                }
            }
        }
        if mode == WireMode::Interactive {
            self.start_interactive().await?;
        } else {
            self.ensure_runner().await?;
        }
        self.wake.notify_one();
        Ok(())
    }

    /// External hook/reminder mutation is refused in `locked` access
    /// (`SPEC-003`); the in-process supervisor hook never takes this path.
    fn check_external_mutation(&self) -> Result<(), TransportError> {
        let s = self.snapshot();
        self.check_external(&s, true)
    }

    pub(crate) fn op_hook_add(&self, req: &Request) -> Result<(), TransportError> {
        self.check_external_mutation()?;
        let mut hook = req.hook.clone().ok_or_else(|| coded("invalid_wake_hook"))?;
        hook.id = hook.id.trim().to_owned();
        if hook.id.is_empty() {
            hook.id = format!("hook-{}", util::random_hex(6));
        }
        if !sanctuary_wire::is_scalar(&hook.id) || hook.events.is_empty() {
            return Err(coded("invalid_wake_hook"));
        }
        let mask = event_mask(&hook.events)?;
        if mask == 0 {
            return Err(coded("invalid_wake_hook"));
        }
        if hook.target_execution.is_empty()
            && hook.target_socket.is_empty()
            && hook.tmux_session.is_empty()
            && hook.command.is_empty()
        {
            return Err(coded("invalid_wake_hook"));
        }
        if !hook.target_socket.is_empty() {
            sanctuary_store::validate_socket_path(std::path::Path::new(&hook.target_socket))
                .map_err(|_| coded("invalid_wake_hook"))?;
        }
        hook.fired_count = 0;
        hook.last_fired_at = String::new();
        hook.last_trigger_key = String::new();
        hook.last_delivery_error = String::new();
        self.commit(|inner, s| {
            let hooks = s.wake_hooks.make_mut();
            hooks.retain(|h| h.id != hook.id);
            if hooks.len() >= MAX_HOOKS {
                return Err(coded("queue_capacity_exceeded"));
            }
            inner.hook_gen_next = inner.hook_gen_next.saturating_add(1);
            let generation = inner.hook_gen_next;
            inner.hook_gen.insert(hook.id.clone(), generation);
            hooks.push(hook);
            Ok(())
        })
    }

    pub(crate) fn op_hook_remove(&self, id: &str) -> Result<(), TransportError> {
        self.check_external_mutation()?;
        self.commit(|inner, s| {
            let hooks = s.wake_hooks.make_mut();
            let before = hooks.len();
            hooks.retain(|h| h.id != id);
            if hooks.len() == before {
                return Err(coded("wake_hook_not_found"));
            }
            inner.hook_gen.remove(id);
            Ok(())
        })
    }

    pub(crate) fn op_hook_clear(&self) -> Result<(), TransportError> {
        self.check_external_mutation()?;
        self.commit(|inner, s| {
            s.wake_hooks = GoSlice::default();
            inner.hook_gen.clear();
            Ok(())
        })
    }

    pub(crate) fn op_reminder_add(&self, req: &Request) -> Result<(), TransportError> {
        self.check_external_mutation()?;
        let mut r = req.reminder.clone().ok_or_else(|| coded("invalid_reminder"))?;
        r.id = r.id.trim().to_owned();
        if r.id.is_empty() {
            r.id = format!("rem{}", util::random_hex(4));
        }
        r.prompt = r.prompt.trim().to_owned();
        if !sanctuary_wire::is_scalar(&r.id)
            || r.prompt.is_empty()
            || r.every_seconds < 0
            || r.after_seconds < 0
        {
            return Err(coded("invalid_reminder"));
        }
        if !r.trigger_event.is_empty() {
            let ev = WakeEvent::parse(&r.trigger_event).ok_or_else(|| coded("invalid_reminder"))?;
            if ev == WakeEvent::Wildcard {
                return Err(coded("invalid_reminder"));
            }
            r.trigger_event = ev.as_str().to_owned();
        }
        if r.after_seconds > 0 && r.every_seconds == 0 {
            r.once = true;
        }
        r.enabled = true;
        r.fired_count = 0;
        r.last_fired_at = String::new();
        r.next_fire_at = String::new();
        let rs = reminder_state(&r);
        core::validate_reminder_schedule(rs).map_err(|_| coded("invalid_reminder"))?;
        if core::is_timed_reminder(rs) {
            let armed = core::arm_reminder(rs, util::now_ms()).map_err(core_err)?;
            r.next_fire_at = util::rfc3339_from_ms(armed.next_fire_ms);
        }
        self.commit(|_, s| {
            let list = s.reminders.make_mut();
            list.retain(|x| x.id != r.id);
            if list.len() >= MAX_REMINDERS {
                return Err(coded("queue_capacity_exceeded"));
            }
            list.push(r);
            Ok(())
        })
    }

    pub(crate) fn op_reminder_remove(&self, id: &str) -> Result<(), TransportError> {
        self.check_external_mutation()?;
        self.commit(|_, s| {
            let list = s.reminders.make_mut();
            let before = list.len();
            list.retain(|r| r.id != id);
            if list.len() == before {
                return Err(coded("reminder_not_found"));
            }
            Ok(())
        })
    }

    pub(crate) fn op_reminder_clear(&self) -> Result<(), TransportError> {
        self.check_external_mutation()?;
        self.commit(|_, s| {
            s.reminders = GoSlice::default();
            Ok(())
        })
    }

    pub(crate) fn op_model_set(&self, ctrl: Option<&ModelSwitchControl>) -> Result<(), TransportError> {
        let ctrl = ctrl.ok_or_else(|| coded("invalid_model_selection"))?;
        if !features(&self.snapshot()).model_switch {
            return Err(coded("model_switch_disabled"));
        }
        let selection = Selection {
            vendor: ctrl.vendor.trim().to_owned(),
            model: ctrl.model.trim().to_owned(),
            reasoning: ctrl.reasoning.trim().to_owned(),
        };
        validate_selection(&selection).map_err(|_| coded("invalid_model_selection"))?;
        let revert = ctrl.revert_on_event.trim().to_owned();
        if !matches!(revert.as_str(), "" | "goal_step" | "quiescent") {
            return Err(coded("invalid_model_selection"));
        }
        self.commit(|_, s| {
            if !revert.is_empty() {
                if s.saved_selection.is_none() {
                    s.saved_selection = Some(s.selection.clone());
                }
            } else {
                s.saved_selection = None;
            }
            s.revert_on_event = revert;
            set_selection(s, selection.clone());
            Ok(())
        })?;
        let _ = sanctuary_store::write_selection_env(&self.cfg.state_dir, &selection);
        Ok(())
    }

    pub(crate) fn op_model_revert(&self) -> Result<(), TransportError> {
        let selection = self.commit(|_, s| {
            let saved = s.saved_selection.take().ok_or_else(|| coded("no_saved_selection"))?;
            s.revert_on_event = String::new();
            set_selection(s, saved.clone());
            Ok(saved)
        })?;
        let _ = sanctuary_store::write_selection_env(&self.cfg.state_dir, &selection);
        Ok(())
    }

    fn workload_pid(&self) -> i64 {
        self.lock().state.runner_pid
    }

    /// `freeze`: core `freeze_session` (records `pre_freeze_fence`), then
    /// SIGSTOP the workload and its descendants.
    pub(crate) async fn op_freeze(&self, reason: &str) -> Result<(), TransportError> {
        core::freeze_session(guard_of(&self.snapshot())).map_err(core_err)?;
        let root = self.workload_pid();
        let me = i64::from(std::process::id());
        let mut pids = Vec::new();
        if root > 1 && root != me {
            pids.push(root);
            pids.extend(util::descendant_pids(root).await);
        }
        pids.retain(|p| *p > 1 && *p != me);
        pids.sort_unstable();
        pids.dedup();
        let reason = reason.trim().to_owned();
        let stored = pids.clone();
        self.commit(|_, s| {
            let g = core::freeze_session(guard_of(s)).map_err(core_err)?;
            apply_guard(s, g);
            s.frozen_at = util::now_rfc3339();
            s.freeze_reason = reason;
            s.frozen_pids = GoSlice::from(stored);
            Ok(())
        })?;
        for pid in pids {
            signal(pid, nix::sys::signal::Signal::SIGSTOP);
        }
        Ok(())
    }

    pub(crate) async fn op_unfreeze(&self) -> Result<(), TransportError> {
        let pids = self.commit(|_, s| {
            let g = core::unfreeze_session(guard_of(s)).map_err(core_err)?;
            apply_guard(s, g);
            let pids = s.frozen_pids.as_slice().to_vec();
            s.frozen_at = String::new();
            s.freeze_reason = String::new();
            s.frozen_pids = GoSlice::default();
            Ok(pids)
        })?;
        for pid in pids {
            if util::pid_alive(pid) {
                signal(pid, nix::sys::signal::Signal::SIGCONT);
            }
        }
        self.lock().idle_since = None;
        self.notify_waiters();
        self.wake.notify_one();
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Events: WakeHooks + event reminders
    // -----------------------------------------------------------------------

    /// Fires `event` for every hook whose core verdict is `Fire`; delivery
    /// runs in bounded per-hook tasks so callers never block on retries.
    pub(crate) fn fire_event(&self, event: &str, trigger_key: &str, detail: &str) {
        let arc = self.self_ref.upgrade();
        self.fire_event_on(arc.as_ref(), event, trigger_key, detail);
    }

    fn fire_event_on(&self, arc: Option<&Arc<Host>>, event: &str, key: &str, detail: &str) {
        let bit = event_bit(event);
        if bit == 0 {
            return;
        }
        let fp = util::trigger_fingerprint(key);
        let (hooks, reminders, frozen, feats) = {
            let inner = self.lock();
            (
                inner
                    .state
                    .wake_hooks
                    .iter()
                    .map(|h| (h.clone(), inner.hook_gen.get(&h.id).copied().unwrap_or(0)))
                    .collect::<Vec<_>>(),
                inner.state.reminders.as_slice().to_vec(),
                inner.state.frozen,
                features(&inner.state),
            )
        };
        if let Some(arc) = arc {
            for (hook, generation) in hooks {
                if core::evaluate_wake_hook(hook_state(&hook), bit, fp, frozen, feats.wake_hooks)
                    != WakeDecision::Fire
                {
                    continue;
                }
                if !self.lock().hooks_inflight.insert(hook.id.clone()) {
                    continue;
                }
                let host = arc.clone();
                let (event, key, detail) = (event.to_owned(), key.to_owned(), detail.to_owned());
                tokio::spawn(async move {
                    host.deliver_hook(hook, generation, &event, &key, &detail).await;
                });
            }
        }
        for r in reminders {
            if core::evaluate_reminder_event(reminder_state(&r), bit, frozen, feats.reminders)
                == ReminderDecision::Fire
            {
                self.fire_reminder(&r);
            }
        }
        if self.lock().state.revert_on_event == event {
            let _ = self.op_model_revert();
        }
    }

    async fn deliver_hook(
        self: Arc<Self>,
        hook: WakeHook,
        generation: u64,
        event: &str,
        key: &str,
        detail: &str,
    ) {
        let execution = self.cfg.execution.clone();
        let message = render_hook_message(&hook, event, &execution, detail);
        let mut attempts = 0usize;
        let mut last_error = String::new();
        let mut shutdown = self.shutdown_rx();
        let mut delivered = false;
        for delay in std::iter::once(0).chain(HOOK_BACKOFF_MS) {
            if delay > 0 {
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_millis(delay)) => {}
                    () = util::until_true(&mut shutdown) => break,
                }
            }
            if self.lock().state.frozen {
                last_error = "session_frozen".to_owned();
                break;
            }
            attempts += 1;
            match self.try_deliver_hook(&hook, event, &message).await {
                Ok(()) => {
                    delivered = true;
                    break;
                }
                Err(code) => {
                    let transient = HOOK_TRANSIENT.iter().any(|t| code.starts_with(t))
                        || code.contains("EOF");
                    last_error = code;
                    if !transient {
                        break;
                    }
                }
            }
        }
        let outcome = if delivered {
            DeliveryOutcome::Delivered
        } else {
            DeliveryOutcome::Failed
        };
        let fp = util::trigger_fingerprint(key);
        let _ = self.commit(|inner, s| {
            inner.hooks_inflight.remove(&hook.id);
            // Settle only the hook generation this delivery was fired for.
            if inner.hook_gen.get(&hook.id).copied().unwrap_or(0) != generation {
                return Ok(());
            }
            let hooks = s.wake_hooks.make_mut();
            let Some(idx) = hooks.iter().position(|h| h.id == hook.id) else {
                return Ok(());
            };
            let settled = core::settle_wake_hook(hook_state(&hooks[idx]), fp, outcome);
            if settled.remove {
                hooks.remove(idx);
                return Ok(());
            }
            let h = &mut hooks[idx];
            if delivered {
                h.fired_count = i64::from(settled.state.fired_count);
                h.last_fired_at = util::now_rfc3339();
                h.last_trigger_key = key.to_owned();
                h.last_delivery_error = String::new();
            } else {
                h.last_delivery_error = format!("{last_error} after {attempts} attempts");
            }
            Ok(())
        });
        self.lock().hooks_inflight.remove(&hook.id);
    }

    async fn try_deliver_hook(&self, hook: &WakeHook, event: &str, message: &str) -> Result<(), String> {
        if !hook.target_execution.is_empty() || !hook.target_socket.is_empty() {
            let socket = if hook.target_socket.is_empty() {
                sanctuary_store::resolve_existing_host_socket(
                    Some(&self.cfg.home_dir),
                    &hook.target_execution,
                )
                .map_err(|e| e.as_code().to_owned())?
            } else {
                PathBuf::from(&hook.target_socket)
            };
            let client = ControlClient::unix(socket, Duration::from_secs(3));
            let status = client
                .request(&Request {
                    op: "status".to_owned(),
                    ..Request::default()
                })
                .await
                .map_err(|e| io_code(&e))?;
            if status.code != "ok" {
                return Err(status.code);
            }
            let id = format!(
                "wake-{}-{}-{}",
                self.cfg.execution,
                hook.id,
                util::now_nanos()
            );
            let req = Request {
                op: "enqueue".to_owned(),
                execution: status.state.execution.clone(),
                epoch: status.state.epoch,
                notice: Notice {
                    id: id.clone(),
                    reference: id,
                    prompt: message.to_owned(),
                    ..Notice::default()
                },
                ..Request::default()
            };
            let resp = client.request(&req).await.map_err(|e| io_code(&e))?;
            return if resp.code == "ok" { Ok(()) } else { Err(resp.code) };
        }
        if !hook.command.is_empty() {
            let mut command = tokio::process::Command::new("/bin/sh");
            command
                .arg("-c")
                .arg(&hook.command)
                .envs(wake_env(event, &self.cfg.execution, &hook.id, message))
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true);
            return match tokio::time::timeout(Duration::from_secs(5), command.status()).await {
                Ok(Ok(st)) if st.success() => Ok(()),
                Ok(Ok(st)) => Err(format!("command_failed:{}", st.code().unwrap_or(-1))),
                Ok(Err(e)) => Err(format!("command_failed:{e}")),
                Err(_) => Err("command_timeout".to_owned()),
            };
        }
        if !hook.tmux_session.is_empty() {
            let tmux = TmuxBackend {
                session: hook.tmux_session.clone(),
            };
            return tmux
                .paste(&hook.id, message)
                .await
                .map_err(|e| e.code().to_owned());
        }
        Err("invalid_wake_hook".to_owned())
    }

    fn fire_reminder(&self, r: &Reminder) {
        if !self.lock().reminders_inflight.insert(r.id.clone()) {
            return;
        }
        let now = util::now_ms();
        let routed = if self.interactive_active() || self.has_waiters() {
            self.enqueue_interactive(&format!("reminder:{}", r.id), &r.prompt, false)
        } else {
            self.enqueue_reminder_record(r, now)
        };
        let outcome = if routed.is_ok() {
            DeliveryOutcome::Delivered
        } else {
            DeliveryOutcome::Failed
        };
        let id = r.id.clone();
        let _ = self.commit(|_, s| {
            let list = s.reminders.make_mut();
            let Some(idx) = list.iter().position(|x| x.id == id) else {
                return Ok(());
            };
            let settled =
                core::settle_reminder(reminder_state(&list[idx]), now, outcome).map_err(core_err)?;
            if settled.remove {
                list.remove(idx);
                return Ok(());
            }
            let x = &mut list[idx];
            if outcome == DeliveryOutcome::Delivered {
                x.fired_count = i64::from(settled.state.fired_count);
                x.last_fired_at = util::rfc3339_from_ms(now);
            }
            if core::is_timed_reminder(settled.state) {
                x.next_fire_at = util::rfc3339_from_ms(settled.state.next_fire_ms);
            }
            Ok(())
        });
        self.lock().reminders_inflight.remove(&r.id);
    }

    /// Headless latest-wins coalescing: a still-queued `rem-<id>-*` record is
    /// replaced in place (keeping its sequence); otherwise a new record.
    fn enqueue_reminder_record(&self, r: &Reminder, now: u64) -> Result<(), TransportError> {
        let id = format!("rem-{}-{}-{}", r.id, r.fired_count, u128::from(now) * 1_000_000);
        let notice = Notice {
            id: id.clone(),
            reference: id,
            prompt: r.prompt.clone(),
            ..Notice::default()
        };
        validate_notice(&notice).map_err(|_| coded("invalid_notice"))?;
        let prefix = format!("rem-{}-", r.id);
        let adapter = self.cfg.adapter.clone();
        let replaced = self.commit(|_, s| {
            encode_adapter(&adapter, &notice, &s.selection)?;
            let digest = digest_notice_mode(&s.notice_mode, &notice, &s.selection);
            let records = s.records.make_mut();
            if let Some(rec) = records
                .iter_mut()
                .find(|x| x.state == WireRecordState::Queued && x.notice.id.starts_with(&prefix))
            {
                rec.notice = notice.clone();
                rec.digest = digest;
                return Ok(true);
            }
            Ok(false)
        })?;
        if replaced {
            self.wake.notify_one();
            return Ok(());
        }
        self.enqueue_record(notice).map(|_| ())
    }

    /// Atomically applies a drained batch of inbound `OSC 7501` status reports
    /// emitted by a native PTY child (`HS-OSC7501-008`):
    /// - Rejects reports from obsolete interactive generations or after shutdown.
    /// - Supports subtree clearing (`clear:id=team` clears `team/task`).
    /// - Commits `program_status` and core `input_state` (using
    ///   `reconcile_input_state` for `Unknown -> Idle`, never overriding
    ///   `SecurityStop`) under ONE atomic `commit()` with token-bucket fsync
    ///   throttling on rapid oscillation.
    /// - Fires `intervention_needed` WakeHooks strictly on non-`Blocked` ->
    ///   `Blocked` transitions, with monotonic episode keys (so a second
    ///   `blocked -> working -> blocked` episode fires cleanly), minimum 5s
    ///   interval flood protection, `security_stopped` gating, and quoted
    ///   untrusted child text.
    pub(crate) fn apply_osc7501_batch(
        &self,
        reports: Vec<sanctuary_wire::ProgramStatus>,
        alive: bool,
        expected_gen: u64,
    ) {
        use sanctuary_wire::{Osc7501State, osc7501};
        if reports.is_empty() {
            return;
        }
        let now = Instant::now();
        let now_rfc3339 = util::now_rfc3339();
        let outcome = self.commit(|inner, s| {
            if self.is_shutting_down() || *self.interactive_gen_tx.borrow() != expected_gen {
                return Ok((false, None));
            }
            let mut was_blocked = inner
                .program_status
                .as_ref()
                .is_some_and(|p| p.state == Osc7501State::Blocked);
            let mut blocked_edge: Option<(u64, sanctuary_wire::ProgramStatus)> = None;
            let mut target_input: Option<InputState> = None;
            let mut wake_needed = false;

            for mut report in reports {
                report.updated_at = now_rfc3339.clone();
                match report.state {
                    Osc7501State::Clear => {
                        let matches_id = inner
                            .program_status
                            .as_ref()
                            .is_some_and(|cur| osc7501::id_matches_clear(&cur.id, &report.id));
                        if matches_id {
                            inner.program_status = None;
                            inner.program_status_from_child = false;
                            inner.program_status_at = None;
                            inner.osc_input_dirty = None;
                            inner.program_status_seq = inner.program_status_seq.wrapping_add(1);
                            was_blocked = false;
                            target_input = None;
                        }
                    }
                    Osc7501State::Working => {
                        inner.program_status = Some(report);
                        inner.program_status_from_child = true;
                        inner.program_status_at = Some(now);
                        inner.program_status_seq = inner.program_status_seq.wrapping_add(1);
                        target_input = Some(InputState::Busy);
                        was_blocked = false;
                    }
                    Osc7501State::Idle | Osc7501State::Done | Osc7501State::Error => {
                        inner.program_status = Some(report);
                        inner.program_status_from_child = true;
                        inner.program_status_at = Some(now);
                        inner.program_status_seq = inner.program_status_seq.wrapping_add(1);
                        target_input = Some(InputState::Idle);
                        wake_needed = true;
                        was_blocked = false;
                    }
                    Osc7501State::Blocked => {
                        if !was_blocked {
                            inner.osc_blocked_episode = inner.osc_blocked_episode.wrapping_add(1);
                            blocked_edge = Some((inner.osc_blocked_episode, report.clone()));
                        }
                        inner.program_status = Some(report);
                        inner.program_status_from_child = true;
                        inner.program_status_at = Some(now);
                        inner.program_status_seq = inner.program_status_seq.wrapping_add(1);
                        target_input = Some(InputState::Busy);
                        was_blocked = true;
                    }
                }
            }

            if let Some(target) = target_input {
                let g = guard_of(s);
                if g.input_state != InputState::SecurityStop {
                    let next_guard = if g.input_state == InputState::Unknown
                        && target == InputState::Idle
                    {
                        core::reconcile_input_state(g, alive, 0)
                    } else {
                        core::set_input_state(g, target)
                    };
                    if let Ok(next_guard) = next_guard {
                        if next_guard.input_state != g.input_state {
                            // Refill token bucket (burst 4, 1 per 250ms).
                            if let Some(last) = inner.osc_commit_refill {
                                let gained = u8::try_from(
                                    now.saturating_duration_since(last).as_millis()
                                        / OSC_COMMIT_REFILL_MS,
                                )
                                .unwrap_or(OSC_COMMIT_BURST);
                                if gained > 0 {
                                    inner.osc_commit_tokens = inner
                                        .osc_commit_tokens
                                        .saturating_add(gained)
                                        .min(OSC_COMMIT_BURST);
                                    inner.osc_commit_refill = Some(now);
                                }
                            } else {
                                inner.osc_commit_refill = Some(now);
                            }
                            if inner.osc_commit_tokens > 0 {
                                inner.osc_commit_tokens -= 1;
                                inner.osc_input_dirty = None;
                                apply_guard(s, next_guard);
                            } else {
                                inner.osc_input_dirty = Some(target);
                                wake_needed = false;
                            }
                        } else {
                            inner.osc_input_dirty = None;
                        }
                    }
                }
            }

            let hook_fire = if let Some((episode, report)) = blocked_edge
                && !s.security_stopped
                && !s.frozen
                && inner
                    .osc_last_hook_at
                    .is_none_or(|t| now.saturating_duration_since(t) >= OSC_HOOK_MIN_INTERVAL)
            {
                inner.osc_last_hook_at = Some(now);
                let kind_str = report.kind.map_or("question", |k| k.as_str());
                let key = format!(
                    "osc7501:blocked:ep{episode}:{kind_str}:{}:{}",
                    report.app, report.id
                );
                let mut detail = format!("osc7501 blocked (kind={kind_str}");
                if !report.app.is_empty() {
                    detail.push_str(&format!(", app={}", report.app));
                }
                detail.push(')');
                let summary = if !report.msg.is_empty() {
                    &report.msg
                } else {
                    &report.title
                };
                if !summary.is_empty() {
                    let clipped: String = summary.chars().take(200).collect();
                    detail.push_str(&format!(" untrusted_child_text={clipped:?}"));
                }
                Some((key, detail))
            } else {
                None
            };

            Ok((wake_needed, hook_fire))
        });

        if let Ok((wake_needed, hook_fire)) = outcome {
            if wake_needed {
                self.wake.notify_one();
            }
            if let Some((key, detail)) = hook_fire {
                self.fire_event("intervention_needed", &key, &detail);
            }
        }
    }

    /// Clears transient `working`/`blocked` program status on child exit while
    /// preserving terminal `done`/`error`/`idle` states (`HS-OSC7501-008`).
    pub(crate) fn clear_transient_program_status(&self) {
        let mut inner = self.lock();
        if inner
            .program_status
            .as_ref()
            .is_some_and(|p| p.state.is_transient())
        {
            inner.program_status = None;
            inner.program_status_from_child = false;
            inner.program_status_at = None;
            inner.osc_input_dirty = None;
            inner.program_status_seq = inner.program_status_seq.wrapping_add(1);
        }
    }

    /// Clears synthetic unstuck-originated blocked status once the user sends
    /// interactive input.
    pub(crate) fn on_attach_input(&self) {
        let mut inner = self.lock();
        if !inner.program_status_from_child
            && inner
                .program_status
                .as_ref()
                .is_some_and(|p| p.state == sanctuary_wire::Osc7501State::Blocked)
        {
            inner.program_status = None;
        }
    }

    // -----------------------------------------------------------------------
    // Supervision ticker
    // -----------------------------------------------------------------------

    pub(crate) async fn tick(self: &Arc<Self>) {
        if self.lock().state.frozen || self.is_shutting_down() {
            return;
        }
        if !self.interactive_active() {
            let _ = self.reconcile_runner_applied(false).await;
        }
        // Interactive input classification drives the core input state. When
        // the child reported a fresh authoritative OSC 7501 status (within
        // `OSC_AUTHORITY_TTL`), do NOT let screen-scraping heuristics clobber
        // `input_state` (`HS-OSC7501-008`). Revalidate `program_status_seq`
        // under lock so an in-flight report is never overwritten by a stale
        // screen capture.
        if let Some(interactive) = self.interactive() {
            let alive = match &interactive {
                Interactive::Native(s) => s.is_alive(),
                Interactive::Tmux(_) => true,
            };
            let (seq_before, authority_active, dirty_input) = {
                let mut inner = self.lock();
                let fresh = inner.program_status_from_child
                    && inner
                        .program_status_at
                        .is_some_and(|t| t.elapsed() < OSC_AUTHORITY_TTL);
                if inner.program_status_from_child && !fresh {
                    inner.program_status_from_child = false;
                    inner.program_status_at = None;
                    inner.osc_input_dirty = None;
                }
                (inner.program_status_seq, fresh, inner.osc_input_dirty)
            };
            if authority_active {
                // Only flush a deferred rate-limited OSC input transition;
                // never re-assert stale state or fsync on steady ticks.
                if let Some(target) = dirty_input {
                    let _ = self.commit(|inner, s| {
                        if inner.program_status_seq != seq_before
                            || !inner.program_status_from_child
                        {
                            return Ok(());
                        }
                        inner.osc_input_dirty = None;
                        let g = guard_of(s);
                        if g.input_state == InputState::SecurityStop {
                            return Ok(());
                        }
                        let next = if g.input_state == InputState::Unknown
                            && target == InputState::Idle
                        {
                            core::reconcile_input_state(g, alive, 0)
                        } else {
                            core::set_input_state(g, target)
                        };
                        if let Ok(next) = next {
                            apply_guard(s, next);
                        }
                        Ok(())
                    });
                }
            } else {
                let screen = self.capture(&interactive).await;
                let (ready, reason) = unstuck::is_input_ready(&screen);
                let run_heuristics = self
                    .commit(|inner, s| {
                        // A newer child OSC 7501 report arrived while we were
                        // capturing the screen — do not clobber it!
                        if inner.program_status_seq != seq_before
                            || inner.program_status_from_child
                        {
                            return Ok(false);
                        }
                        let g = guard_of(s);
                        let target = if ready { InputState::Idle } else { InputState::Busy };
                        let next = if g.input_state == InputState::Unknown && ready {
                            core::reconcile_input_state(g, alive, 0)
                        } else {
                            core::set_input_state(g, target)
                        };
                        if let Ok(next) = next {
                            apply_guard(s, next);
                        }
                        // Clear synthetic unstuck blocked status once the
                        // screen recovers to ready.
                        if ready
                            && !inner.program_status_from_child
                            && inner
                                .program_status
                                .as_ref()
                                .is_some_and(|p| p.state == sanctuary_wire::Osc7501State::Blocked)
                        {
                            inner.program_status = None;
                        }
                        Ok(true)
                    })
                    .unwrap_or(false);
                if run_heuristics && features(&self.snapshot()).auto_unstuck {
                    self.run_unstuck(&interactive, &screen, reason).await;
                }
            }
        }
        // Background descendant work (HS-SUP-001). Never inspect descendants of
        // the host's own PID (in-process nop runner sets runner_pid == self).
        let runner_pid = self.workload_pid();
        let me = i64::from(std::process::id());
        let background = if runner_pid > 1 && runner_pid != me {
            i64::try_from(util::descendant_pids(runner_pid).await.len()).unwrap_or(0)
        } else {
            0
        };
        if background == 0 && !self.interactive_active() {
            let wake_queued = {
                let inner = self.lock();
                let s = &inner.state;
                s.fence == Some(WireFence::Open)
                    && !s.frozen
                    && !s.stop_requested
                    && !s.security_stopped
                    && s.records.iter().any(|r| r.state == WireRecordState::Queued)
            };
            if wake_queued {
                self.wake.notify_one();
            }
        }
        // Timed reminders.
        let now = util::now_ms();
        let (reminders, frozen, feats) = {
            let inner = self.lock();
            (
                inner.state.reminders.as_slice().to_vec(),
                inner.state.frozen,
                features(&inner.state),
            )
        };
        for r in &reminders {
            if core::evaluate_reminder_time(reminder_state(r), now, frozen, feats.reminders)
                == ReminderDecision::Fire
            {
                self.fire_reminder(r);
            }
        }
        // Quiescence + goal supervision.
        let (quiet, idle_ms, goal, epoch, sequence) = {
            let mut inner = self.lock();
            inner.background = background;
            let s = &inner.state;
            let busy = s.input_state != Some(WireInputState::Idle)
                || !s.pending_interactive.is_empty()
                || s.records.iter().any(|r| r.state != WireRecordState::Applied);
            if busy || background > 0 {
                inner.idle_since = None;
            } else if inner.idle_since.is_none() {
                inner.idle_since = Some(Instant::now());
            }
            let idle_ms = inner
                .idle_since
                .map_or(0, |t| u64::try_from(t.elapsed().as_millis()).unwrap_or(u64::MAX));
            let probe = QuiescenceProbe {
                input_state: inner.state.input_state.unwrap_or_default().into(),
                background_work: util::clamp_u32(background),
                frozen: inner.state.frozen,
                elapsed_idle_ms: idle_ms,
            };
            let grace = inner
                .state
                .goal
                .as_ref()
                .map_or(core::DEFAULT_GRACE_MS, |g| {
                    u64::try_from(g.spec.grace_ms).unwrap_or(core::DEFAULT_GRACE_MS)
                });
            (
                core::is_truly_quiescent(probe, grace),
                idle_ms,
                inner.state.goal.clone(),
                inner.state.epoch,
                inner.state.sequence,
            )
        };
        if quiet {
            let key = format!("quiescent:{epoch}:{sequence}");
            self.fire_event("quiescent", &key, "session is quiescent");
        }
        if let Some(goal) = goal.filter(|g| g.state == WireGoalState::Active) {
            self.supervise_goal(goal, quiet, idle_ms, background).await;
        }
    }

    async fn supervise_goal(self: &Arc<Self>, goal: GoalStatus, quiet: bool, idle_ms: u64, bg: i64) {
        let idx = usize::try_from(goal.current_index).unwrap_or(usize::MAX);
        let Some(step) = goal.steps.get(idx) else {
            return;
        };
        if !quiet {
            return;
        }
        if !step.check_cmd.trim().is_empty() {
            // Async CheckCmd: never on the RPC path (HS-RSHELL-007.2).
            let cached = self.lock().check_result.clone();
            match cached {
                Some((tag, ok, reason)) if tag.matches(&goal) => {
                    if ok {
                        let _ = self.advance_goal(&tag, true, "");
                    } else {
                        self.lock().check_result = None;
                        let _ = self.commit(|_, s| {
                            if let Some(g) = s.goal.as_mut().filter(|g| tag.matches(g)) {
                                g.predicate_satisfied = false;
                                g.last_reason = reason;
                            }
                            Ok(())
                        });
                        self.nudge(&goal, idle_ms, bg);
                    }
                }
                _ => {
                    let mut inner = self.lock();
                    if inner.check_running {
                        return;
                    }
                    inner.check_running = true;
                    drop(inner);
                    let host = self.clone();
                    let cmd = step.check_cmd.clone();
                    let tag = GoalTag::of(&goal);
                    tokio::spawn(async move {
                        let (ok, reason) = run_check(&cmd, &host.cfg.workspace).await;
                        let mut inner = host.lock();
                        inner.check_running = false;
                        // Discard a result for a goal that was replaced,
                        // cleared or advanced while the check ran.
                        let current = inner.state.goal.as_ref().is_some_and(|g| tag.matches(g));
                        inner.check_result = current.then_some((tag, ok, reason));
                    });
                }
            }
            return;
        }
        self.nudge(&goal, idle_ms, bg);
    }

    fn nudge(&self, goal: &GoalStatus, idle_ms: u64, bg: i64) {
        if self
            .lock()
            .last_nudge
            .is_some_and(|t| t.elapsed() < NUDGE_MIN_INTERVAL)
        {
            return;
        }
        let probe = QuiescenceProbe {
            input_state: InputState::Idle,
            background_work: util::clamp_u32(bg),
            frozen: false,
            elapsed_idle_ms: idle_ms,
        };
        let Ok(out) = core::goal_nudge(goal_chain(goal), probe) else {
            return;
        };
        let updated = self.commit(|_, s| {
            let Some(g) = s.goal.as_mut() else {
                return Ok(None);
            };
            apply_chain(g, out.state);
            g.last_nudge_at = util::now_rfc3339();
            Ok(Some(g.clone()))
        });
        let Ok(Some(g)) = updated else {
            return;
        };
        self.lock().last_nudge = Some(Instant::now());
        match out.action {
            GoalAction::SendNudge => {
                let prompt = format!(
                    "[Goal Continuation {}/{}] Objective: {}",
                    g.nudges_sent, g.spec.max_nudges, g.spec.objective
                );
                let _ = self.route("goal", internal_notice("nudge", &prompt), false);
            }
            GoalAction::EmitStalled => {
                let key = format!("goal_stalled:{}", g.spec.id);
                self.fire_event("goal_stalled", &key, "goal chain stalled");
            }
            _ => {}
        }
    }

    async fn run_unstuck(&self, interactive: &Interactive, screen: &str, reason: &str) {
        let (text, only_modal) = match reason {
            "input_empty" => (unstuck::active_status_window(screen), false),
            "modal_menu" | "no_prompt_found" => (unstuck::modal_tail_window(screen), true),
            _ => return,
        };
        if text.trim().is_empty() {
            return;
        }
        let harness = self.harness();
        let found = lock(&self.unstuck).evaluate(&harness, &text, only_modal, true, Instant::now());
        let Some(m) = found else {
            let mut inner = self.lock();
            if !inner.program_status_from_child
                && inner
                    .program_status
                    .as_ref()
                    .is_some_and(|p| p.state == sanctuary_wire::Osc7501State::Blocked)
            {
                inner.program_status = None;
            }
            return;
        };
        match m.action.as_str() {
            unstuck::ACTION_KEYS => match interactive {
                Interactive::Native(s) => {
                    let _ = s.send_keys(&m.payload);
                }
                Interactive::Tmux(t) => {
                    let _ = t.send_keys(&m.payload).await;
                }
            },
            unstuck::ACTION_TEXT | unstuck::ACTION_CONTINUE => {
                let payload = if m.payload.trim().is_empty() {
                    "continue".to_owned()
                } else {
                    m.payload.trim_end_matches('\n').to_owned()
                };
                let _ = self.enqueue_interactive(&format!("unstuck:{}", m.rule_id), &payload, false);
            }
            _ => {}
        }
        let event = UnstuckEvent {
            rule_id: m.rule_id.clone(),
            action: m.action.clone(),
            payload: m.payload.clone(),
            attempt: m.attempt,
            timestamp: util::now_rfc3339(),
        };
        let _ = self.commit(|_, s| {
            let list = s.unstuck_events.make_mut();
            list.push(event);
            let excess = list.len().saturating_sub(MAX_UNSTUCK_EVENTS);
            list.drain(..excess);
            Ok(())
        });
        let key = format!("unstuck:{}:{}", m.rule_id, m.attempt);
        let matched: String = m.matched_text.chars().take(160).collect();
        self.fire_event("unstuck", &key, &format!("rule {} matched: {matched}", m.rule_id));
        if m.exhausted || m.notify_supervisor || m.action == unstuck::ACTION_NOTIFY {
            let key = format!("intervention:{}:{}", m.rule_id, m.attempt);
            let mut detail = format!("rule {} needs intervention", m.rule_id);
            if !m.suggested_action.is_empty() {
                detail.push_str(&format!(" (suggested: {})", m.suggested_action));
            }
            {
                let mut inner = self.lock();
                if !inner.program_status_from_child {
                    inner.program_status = Some(sanctuary_wire::ProgramStatus {
                        state: sanctuary_wire::Osc7501State::Blocked,
                        kind: Some(sanctuary_wire::Osc7501Kind::Question),
                        app: "sanctuary".to_owned(),
                        msg: sanctuary_wire::osc7501::sanitize_text(
                            &detail,
                            sanctuary_wire::osc7501::MAX_MSG_BYTES,
                        ),
                        updated_at: util::now_rfc3339(),
                        ..sanctuary_wire::ProgramStatus::default()
                    });
                }
            }
            self.fire_event("intervention_needed", &key, &detail);
        }
    }

    fn harness(&self) -> String {
        self.cfg
            .cmd
            .as_deref()
            .and_then(|c| c.split_whitespace().next())
            .and_then(|p| std::path::Path::new(p).file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

const RUNNER_PARTIAL_CAP: usize = 64 * 1024;


fn io_code(e: &TransportError) -> String {
    match e {
        TransportError::Io(io) => match io.kind() {
            std::io::ErrorKind::ConnectionRefused => "ECONNREFUSED".to_owned(),
            std::io::ErrorKind::NotFound => "ENOENT".to_owned(),
            std::io::ErrorKind::UnexpectedEof => "EOF".to_owned(),
            _ => "host_unavailable".to_owned(),
        },
        other => other.code().to_owned(),
    }
}

fn signal(pid: i64, sig: nix::sys::signal::Signal) {
    if pid <= 1 {
        return;
    }
    if let Ok(raw) = i32::try_from(pid) {
        let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(raw), sig);
    }
}

fn set_selection(s: &mut State, selection: Selection) {
    s.selection = selection;
    let (mode, sel) = (s.notice_mode.clone(), s.selection.clone());
    for rec in s.records.make_mut() {
        rec.digest = digest_notice_mode(&mode, &rec.notice, &sel);
    }
}

fn internal_notice(kind: &str, prompt: &str) -> Notice {
    let id = format!("{kind}-{}", util::now_nanos());
    Notice {
        id: id.clone(),
        reference: id,
        prompt: prompt.to_owned(),
        ..Notice::default()
    }
}

fn apply_chain(goal: &mut GoalStatus, chain: GoalChainState) {
    goal.state = chain.state.into();
    goal.current_index = i64::from(chain.current_index);
    goal.nudges_sent = i64::from(chain.nudges_sent);
    goal.completed = matches!(chain.state, GoalState::Completed | GoalState::Satisfied);
    let current = usize::try_from(chain.current_index).unwrap_or(usize::MAX);
    for (i, step) in goal.steps.make_mut().iter_mut().enumerate() {
        step.state = Some(if i < current || goal.completed {
            WireGoalStepState::Satisfied
        } else if i == current {
            WireGoalStepState::Active
        } else {
            WireGoalStepState::Pending
        });
    }
}

fn build_goal(ctrl: &GoalControl, self_goal: bool) -> Result<GoalStatus, TransportError> {
    let objective = if ctrl.objective.trim().is_empty() {
        ctrl.reference.trim().to_owned()
    } else {
        ctrl.objective.trim().to_owned()
    };
    let mut steps: Vec<GoalStep> = ctrl.steps.as_slice().to_vec();
    if steps.is_empty() {
        steps.push(GoalStep {
            id: "step-1".to_owned(),
            objective: objective.clone(),
            check_cmd: ctrl.check_cmd.clone(),
            axiloom_story: ctrl.axiloom_story.clone(),
            state: None,
        });
    }
    for (i, step) in steps.iter_mut().enumerate() {
        step.objective = step.objective.trim().to_owned();
        if step.objective.is_empty() {
            return Err(coded("invalid_goal_objective"));
        }
        if step.id.is_empty() {
            step.id = format!("step-{}", i + 1);
        }
    }
    let objective = if objective.is_empty() {
        steps.first().map(|s| s.objective.clone()).unwrap_or_default()
    } else {
        objective
    };
    let max_nudges = if ctrl.max_nudges <= 0 {
        core::DEFAULT_MAX_NUDGES
    } else {
        util::clamp_u32(ctrl.max_nudges)
    };
    let grace = if ctrl.grace_ms <= 0 {
        core::DEFAULT_GRACE_MS
    } else {
        u64::try_from(ctrl.grace_ms).unwrap_or(core::DEFAULT_GRACE_MS)
    };
    let chain = core::goal_set(
        u32::try_from(steps.len()).unwrap_or(u32::MAX),
        max_nudges,
        grace,
    )
    .map_err(core_err)?;
    let mut status = GoalStatus {
        spec: GoalSpec {
            id: format!("goal-{}", util::random_hex(6)),
            objective,
            check_cmd: ctrl.check_cmd.clone(),
            axiloom_story: ctrl.axiloom_story.clone(),
            steps: GoSlice::default(),
            grace_ms: i64::try_from(grace).unwrap_or(i64::MAX),
            max_nudges: i64::from(max_nudges),
            self_goal: self_goal || ctrl.self_goal,
        },
        steps: GoSlice::from(steps),
        idle_since: GO_ZERO_TIME.to_owned(),
        last_nudge_at: GO_ZERO_TIME.to_owned(),
        ..GoalStatus::default()
    };
    apply_chain(&mut status, chain);
    Ok(status)
}

fn step_prompt(goal: &GoalStatus) -> String {
    let idx = usize::try_from(goal.current_index).unwrap_or(0);
    let total = goal.steps.len();
    let objective = goal
        .steps
        .get(idx)
        .map_or(goal.spec.objective.as_str(), |s| s.objective.as_str());
    format!("[Goal Chain Step {}/{total}] Objective: {objective}", idx + 1)
}


#[cfg(test)]
mod tests {
    use super::*;

    fn open_state() -> State {
        State {
            fence: Some(WireFence::Open),
            input_state: Some(WireInputState::Busy),
            access_mode: Some(WireAccessMode::Local),
            ..State::default()
        }
    }

    // Claim: the Tier-1 gate admits an open, running session even while the
    // input is busy (positive control) and refuses each unsafe guard on its
    // own: Held fence, Unknown/missing fence, frozen, stop requested and
    // security stopped.
    #[test]
    fn wait_gate_refuses_every_unsafe_guard() {
        assert!(Host::wait_delivery_admitted(&open_state()));
        type Edit = fn(&mut State);
        let cases: [(&str, Edit); 6] = [
            ("held", |s| s.fence = Some(WireFence::Held)),
            ("unknown", |s| s.fence = Some(WireFence::Unknown)),
            ("missing", |s| s.fence = None),
            ("frozen", |s| s.frozen = true),
            ("stop", |s| s.stop_requested = true),
            ("security", |s| s.security_stopped = true),
        ];
        for (name, edit) in cases {
            let mut s = open_state();
            edit(&mut s);
            assert!(!Host::wait_delivery_admitted(&s), "{name} must block wait delivery");
        }
    }

    // Claim: a goal tag matches only the same goal id at the same step
    // index; a replaced goal (new id, same index) or an advanced goal
    // (same id, next index) is not matched.
    #[test]
    fn goal_tag_matches_exact_step_only() {
        let goal = GoalStatus {
            spec: GoalSpec {
                id: "goal-a".to_owned(),
                ..GoalSpec::default()
            },
            current_index: 0,
            ..GoalStatus::default()
        };
        let tag = GoalTag::of(&goal);
        assert!(tag.matches(&goal));
        let mut replaced = goal.clone();
        replaced.spec.id = "goal-b".to_owned();
        assert!(!tag.matches(&replaced));
        let mut advanced = goal.clone();
        advanced.current_index = 1;
        assert!(!tag.matches(&advanced));
    }

    // Claim: `apply_osc7501_batch` reconciles `Unknown -> Idle`, supports
    // subtree `clear:id=team` on `team/task`, rejects obsolete session
    // generations, never writes `program_status` to `state.json`, respects
    // `SecurityStop`, rate-limits A/B blocked floods, and increments
    // `osc_blocked_episode` on a second `blocked -> working -> blocked` cycle.
    #[test]
    fn osc7501_batch_invariants_reconcile_subtree_security_and_episodes()
    -> Result<(), Box<dyn std::error::Error>> {
        use sanctuary_wire::{Osc7501Kind, Osc7501State, ProgramStatus};

        let dir = tempfile::tempdir()?;
        let cfg = HostConfig::for_session(dir.path(), "osc-unit")?;
        let state_dir = cfg.state_dir.clone();
        if let Some(parent) = state_dir.parent() {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)?;
        }
        let store = SessionStore::open(&state_dir)?;
        let host = Host::new(cfg, store, None)?;
        let session_gen = *host.interactive_gen().borrow();

        // 1. Reconciles `Unknown -> Idle` when child reports `idle` directly.
        assert_eq!(host.snapshot().input_state, Some(WireInputState::Unknown));
        host.apply_osc7501_batch(
            vec![ProgramStatus {
                state: Osc7501State::Idle,
                app: "claude".to_owned(),
                id: "team/task".to_owned(),
                ..ProgramStatus::default()
            }],
            true,
            session_gen,
        );
        let snap = host.snapshot();
        assert_eq!(snap.input_state, Some(WireInputState::Idle));
        assert_eq!(
            snap.program_status.as_ref().map(|p| p.id.as_str()),
            Some("team/task")
        );
        let disk_json = std::fs::read_to_string(state_dir.join("state.json"))?;
        assert!(
            !disk_json.contains("program_status"),
            "state.json must never persist runtime program_status: {disk_json}"
        );

        // 2. Obsolete generation report is ignored.
        host.apply_osc7501_batch(
            vec![ProgramStatus {
                state: Osc7501State::Error,
                app: "stale".to_owned(),
                ..ProgramStatus::default()
            }],
            true,
            session_gen.wrapping_add(1),
        );
        assert_eq!(
            host.snapshot().program_status.as_ref().map(|p| p.state),
            Some(Osc7501State::Idle)
        );

        // 3. Subtree clear: non-matching id keeps status; parent prefix clears it.
        host.apply_osc7501_batch(
            vec![ProgramStatus {
                state: Osc7501State::Clear,
                id: "other".to_owned(),
                ..ProgramStatus::default()
            }],
            true,
            session_gen,
        );
        assert!(host.snapshot().program_status.is_some());
        host.apply_osc7501_batch(
            vec![ProgramStatus {
                state: Osc7501State::Clear,
                id: "team".to_owned(),
                ..ProgramStatus::default()
            }],
            true,
            session_gen,
        );
        assert!(host.snapshot().program_status.is_none());

        // 4. Blocked episode tracking: repeated blocked stays ep1;
        //    working -> blocked advances to ep2.
        host.apply_osc7501_batch(
            vec![
                ProgramStatus {
                    state: Osc7501State::Blocked,
                    kind: Some(Osc7501Kind::Permission),
                    msg: "A".to_owned(),
                    ..ProgramStatus::default()
                },
                ProgramStatus {
                    state: Osc7501State::Blocked,
                    kind: Some(Osc7501Kind::Permission),
                    msg: "B".to_owned(),
                    ..ProgramStatus::default()
                },
            ],
            true,
            session_gen,
        );
        assert_eq!(host.lock().osc_blocked_episode, 1);
        assert!(host.lock().osc_last_hook_at.is_some());

        host.apply_osc7501_batch(
            vec![ProgramStatus {
                state: Osc7501State::Working,
                ..ProgramStatus::default()
            }],
            true,
            session_gen,
        );
        // Simulate cooldown elapsed before second blocked episode.
        host.lock().osc_last_hook_at = Instant::now().checked_sub(Duration::from_secs(10));
        host.apply_osc7501_batch(
            vec![ProgramStatus {
                state: Osc7501State::Blocked,
                kind: Some(Osc7501Kind::Permission),
                msg: "A".to_owned(),
                ..ProgramStatus::default()
            }],
            true,
            session_gen,
        );
        assert_eq!(host.lock().osc_blocked_episode, 2);

        // 5. SecurityStop latch is never overridden by child OSC 7501.
        host.commit(|_, s| {
            let g = core::trigger_security_stop(guard_of(s));
            apply_guard(s, g);
            Ok(())
        })?;
        host.lock().osc_last_hook_at = None;
        host.apply_osc7501_batch(
            vec![
                ProgramStatus {
                    state: Osc7501State::Idle,
                    ..ProgramStatus::default()
                },
                ProgramStatus {
                    state: Osc7501State::Blocked,
                    kind: Some(Osc7501Kind::Auth),
                    ..ProgramStatus::default()
                },
            ],
            true,
            session_gen,
        );
        assert_eq!(
            host.snapshot().input_state,
            Some(WireInputState::SecurityStop)
        );
        assert!(
            host.lock().osc_last_hook_at.is_none(),
            "security_stopped must suppress OSC 7501 intervention hooks"
        );
        Ok(())
    }
}
