//! Built-in monotonic, unbounded-lifetime runner on `runner.sock` (`HS-RSHELL-007`).
//!
//! Wire-compatible with the Go runner protocol v4 (`claim`, `status`, `write`,
//! `write-receipt`, `read`, `consume`, `stop`, `release`, identify). The Go
//! `MaxWrites = 128` lifetime ceiling is replaced by a bounded sliding window of
//! write receipts while sequences stay strictly monotonic `u64`.

use crate::{
    TransportError,
    ipc::{self, BoxIo},
    util::coded,
};
use sanctuary_wire::{
    GoBytes, RUNNER_MAX_OUTPUT, RUNNER_MAX_WRITE, RUNNER_PROTOCOL_VERSION,
    RUNNER_WRITE_RECEIPT_VERSION, RunnerPlan, RunnerRequest, RunnerResponse,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::{BufRead, Write},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    sync::{Notify, watch},
};

/// Retained write receipts (sliding window; never a lifetime ceiling).
pub(crate) const RECEIPT_WINDOW: usize = 256;
const OUTPUT_CHUNK: usize = 4096;
const MAX_RUNNER_CONNS: usize = 8;

#[derive(Clone, Debug)]
pub(crate) struct RunnerConfig {
    pub socket: PathBuf,
    pub execution: String,
    /// `None` selects the in-process nop runner (no child process).
    pub plan: Option<RunnerPlan>,
    pub io_timeout: Duration,
    pub stop_signal: String,
}

#[derive(Clone)]
struct Receipt {
    digest: [u8; 32],
    code: &'static str,
}

enum Sink {
    Child(tokio::process::ChildStdin),
    Internal,
    Closed,
}

struct RunnerState {
    owner: Option<u64>,
    next_conn: u64,
    conns: usize,
    epoch: u64,
    last_seq: u64,
    receipts: BTreeMap<u64, Receipt>,
    total_writes: u64,
    output: Vec<u8>,
    base: u64,
    read_frontier: u64,
    overflow: bool,
    output_ended: bool,
    exited: bool,
    exit_code: i64,
    blocked: bool,
    pid: i64,
    closed: bool,
    internal_line: Vec<u8>,
}

pub(crate) struct RunnerShared {
    cfg: RunnerConfig,
    instance: String,
    internal: bool,
    st: Mutex<RunnerState>,
    changed: Notify,
    effects: tokio::sync::Mutex<Sink>,
    exited_tx: watch::Sender<bool>,
}

/// Handle owning the runner listener, child and background tasks.
pub(crate) struct RunnerServer {
    shared: Arc<RunnerShared>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl RunnerShared {
    fn lock(&self) -> MutexGuard<'_, RunnerState> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn snapshot(&self, st: &RunnerState, code: &str) -> RunnerResponse {
        RunnerResponse {
            protocol_version: RUNNER_PROTOCOL_VERSION,
            write_receipt_version: RUNNER_WRITE_RECEIPT_VERSION,
            code: code.to_owned(),
            instance: self.instance.clone(),
            epoch: st.epoch,
            pid: st.pid,
            exited: st.exited,
            output_ended: st.output_ended,
            exit_code: st.exit_code,
            data: GoBytes::default(),
            offset: to_i64(st.base + st.output.len() as u64),
            base_offset: to_i64(st.base),
            at_tail: true,
            overflow: st.overflow,
            writes: to_i64(st.total_writes),
        }
    }

    fn push_output(&self, st: &mut RunnerState, data: &[u8]) {
        if st.output.len() + data.len() > RUNNER_MAX_OUTPUT {
            st.overflow = true;
            st.blocked = true;
        } else {
            st.output.extend_from_slice(data);
        }
        self.changed.notify_waiters();
    }
}

fn to_i64(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

fn offset_u64(v: i64) -> Option<u64> {
    u64::try_from(v).ok()
}

/// Built-in nop transformation: `notice` envelopes become `applied`; tab-separated
/// line-fixture frames are prefixed with `applied\t`.
pub(crate) fn nop_transform(line: &[u8]) -> Option<Vec<u8>> {
    let trimmed = line.strip_suffix(b"\r").unwrap_or(line);
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.first() == Some(&b'{') {
        let mut value: serde_json::Value = serde_json::from_slice(trimmed).ok()?;
        if value.get("kind").and_then(|k| k.as_str()) != Some("notice") {
            return None;
        }
        if let Some(obj) = value.as_object_mut() {
            obj.insert("kind".into(), serde_json::Value::from("applied"));
        }
        let mut out = serde_json::to_vec(&value).ok()?;
        out.push(b'\n');
        return Some(out);
    }
    if trimmed.iter().filter(|b| **b == b'\t').count() == 4 {
        let mut out = b"applied\t".to_vec();
        out.extend_from_slice(trimmed);
        out.push(b'\n');
        return Some(out);
    }
    None
}

impl RunnerServer {
    /// Binds `runner.sock` (caller holds `host.lock`) and starts the workload.
    pub(crate) async fn start(cfg: RunnerConfig) -> Result<Self, TransportError> {
        if cfg.execution.is_empty()
            || cfg.execution.len() > 128
            || cfg.io_timeout.is_zero()
            || !matches!(cfg.stop_signal.as_str(), "" | "none" | "term")
        {
            return Err(coded("invalid_runner_plan"));
        }
        if let Some(plan) = &cfg.plan
            && (!Path::new(&plan.binary).is_absolute()
                || !Path::new(&plan.cwd).is_absolute()
                || plan.args.len() > 32)
            {
                return Err(coded("invalid_runner_plan"));
            }
        // Bind before workload creation: an occupied endpoint has no spawn effect.
        let (listener, _) = ipc::bind_socket(&cfg.socket, &crate::SocketAcl::default(), None).await?;
        let instance = crate::util::random_hex(16);
        let (exited_tx, _) = watch::channel(false);
        let internal = cfg.plan.is_none();
        let mut state = RunnerState {
            owner: None,
            next_conn: 0,
            conns: 0,
            epoch: 0,
            last_seq: 0,
            receipts: BTreeMap::new(),
            total_writes: 0,
            output: Vec::new(),
            base: 0,
            read_frontier: 0,
            overflow: false,
            output_ended: false,
            exited: false,
            exit_code: -1,
            blocked: false,
            pid: i64::from(std::process::id()),
            closed: false,
            internal_line: Vec::new(),
        };
        let mut tasks = Vec::new();
        let mut child_parts = None;
        let sink = match &cfg.plan {
            None => {
                state.output.extend_from_slice(b"{\"kind\":\"ready\"}\n");
                Sink::Internal
            }
            Some(plan) => {
                let mut command = tokio::process::Command::new(&plan.binary);
                command
                    .args(plan.args.iter())
                    .current_dir(&plan.cwd)
                    .env_clear()
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .kill_on_drop(true);
                for entry in plan.env.iter() {
                    if let Some((k, v)) = entry.split_once('=') {
                        command.env(k, v);
                    }
                }
                let mut child = command
                    .spawn()
                    .map_err(|e| TransportError::coded("child_start_failed", e.to_string()))?;
                state.pid = child.id().map(i64::from).unwrap_or(0);
                let stdin = child.stdin.take().ok_or_else(|| coded("child_pipe_failed"))?;
                let stdout = child.stdout.take().ok_or_else(|| coded("child_pipe_failed"))?;
                child_parts = Some((child, stdout));
                Sink::Child(stdin)
            }
        };
        let shared = Arc::new(RunnerShared {
            cfg,
            instance,
            internal,
            st: Mutex::new(state),
            changed: Notify::new(),
            effects: tokio::sync::Mutex::new(sink),
            exited_tx,
        });
        if let Some((child, stdout)) = child_parts {
            tasks.push(tokio::spawn(collect(shared.clone(), stdout)));
            tasks.push(tokio::spawn(reap(shared.clone(), child)));
        }
        tasks.push(tokio::spawn(accept(shared.clone(), listener)));
        Ok(Self { shared, tasks })
    }




    pub(crate) fn exited(&self) -> watch::Receiver<bool> {
        self.shared.exited_tx.subscribe()
    }

    /// Stops the child (if still owned) and closes the endpoint.
    pub(crate) async fn shutdown(self) {
        {
            let mut st = self.shared.lock();
            st.closed = true;
        }
        self.shared.changed.notify_waiters();
        let _ = stop_workload(&self.shared).await;
        for task in &self.tasks {
            task.abort();
        }
        let _ = std::fs::remove_file(&self.shared.cfg.socket);
    }
}

async fn collect(shared: Arc<RunnerShared>, mut stdout: tokio::process::ChildStdout) {
    let mut buffer = vec![0u8; OUTPUT_CHUNK];
    loop {
        let room = loop {
            let notified = shared.changed.notified();
            {
                let st = shared.lock();
                if st.overflow || st.closed {
                    break 0;
                }
                let room = RUNNER_MAX_OUTPUT.saturating_sub(st.output.len());
                if room > 0 {
                    break room.min(OUTPUT_CHUNK);
                }
            }
            notified.await;
        };
        if room == 0 {
            break;
        }
        match stdout.read(&mut buffer[..room]).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let mut st = shared.lock();
                st.output.extend_from_slice(&buffer[..n]);
                drop(st);
                shared.changed.notify_waiters();
            }
        }
    }
    let mut st = shared.lock();
    st.output_ended = true;
    st.blocked = true;
    drop(st);
    shared.changed.notify_waiters();
}

async fn reap(shared: Arc<RunnerShared>, mut child: tokio::process::Child) {
    let status = child.wait().await;
    let code = status
        .ok()
        .and_then(|s| s.code())
        .map(i64::from)
        .unwrap_or(-1);
    let mut st = shared.lock();
    st.exited = true;
    st.exit_code = code;
    st.blocked = true;
    drop(st);
    shared.changed.notify_waiters();
    let _ = shared.exited_tx.send(true);
}

async fn accept(shared: Arc<RunnerShared>, listener: UnixListener) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let id = {
            let mut st = shared.lock();
            if st.closed || st.conns >= MAX_RUNNER_CONNS {
                continue;
            }
            st.conns += 1;
            st.next_conn += 1;
            st.next_conn
        };
        let s = shared.clone();
        tokio::spawn(async move {
            handle(s.clone(), stream, id).await;
            let mut st = s.lock();
            st.conns = st.conns.saturating_sub(1);
            if st.owner == Some(id) {
                st.owner = None;
            }
            drop(st);
            s.changed.notify_waiters();
        });
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IdentifyRequest {
    schema: String,
    execution: String,
    expected_instance: String,
}

#[derive(Serialize)]
struct IdentifyResponse {
    schema: &'static str,
    execution: String,
    instance: Option<String>,
    result: &'static str,
    reason: Option<&'static str>,
    child: Option<serde_json::Value>,
}

async fn handle(shared: Arc<RunnerShared>, stream: UnixStream, id: u64) {
    match stream.peer_cred() {
        Ok(cred) if cred.uid() == nix::unistd::getuid().as_raw() => {}
        _ => return,
    }
    let (read, mut write) = tokio::io::split(stream);
    let mut reader = BufReader::new(read);
    let mut first = true;
    loop {
        let owner = !first && shared.lock().owner == Some(id);
        let frame = if owner {
            ipc::read_frame(&mut reader).await
        } else {
            match tokio::time::timeout(shared.cfg.io_timeout, ipc::read_frame(&mut reader)).await {
                Ok(r) => r,
                Err(_) => return,
            }
        };
        let Ok(Some(frame)) = frame else {
            return;
        };
        if first {
            let trimmed = frame.trim_ascii_start();
            if trimmed.first() != Some(&b'{') {
                return;
            }
            if let Ok(serde_json::Value::Object(map)) = serde_json::from_slice(&frame)
                && map.contains_key("schema") {
                    let response = identify(&shared, &frame);
                    let _ = ipc::write_frame(&mut write, &response).await;
                    return;
                }
        }
        first = false;
        let Ok(req) = ipc::decode::<RunnerRequest>(&frame) else {
            return;
        };
        let response = process(&shared, id, &req).await;
        let write_ok = tokio::time::timeout(
            shared.cfg.io_timeout,
            ipc::write_frame(&mut write, &response),
        )
        .await
        .map(|r| r.is_ok())
        .unwrap_or(false);
        if !write_ok {
            return;
        }
        if req.op == "read" && response.code == "ok" {
            let mut st = shared.lock();
            if let (Some(offset), Some(next)) =
                (offset_u64(req.offset), offset_u64(response.offset))
                && st.owner == Some(id) && req.epoch == st.epoch && offset <= st.read_frontier {
                    st.read_frontier = st.read_frontier.max(next);
                }
        }
    }
}

fn identify(shared: &RunnerShared, frame: &[u8]) -> IdentifyResponse {
    let refusal = |execution: String, result: &'static str, reason: &'static str| IdentifyResponse {
        schema: "runner-identify-response-v1",
        execution,
        instance: None,
        result,
        reason: Some(reason),
        child: None,
    };
    let Ok(req) = serde_json::from_slice::<IdentifyRequest>(frame) else {
        return refusal(String::new(), "refused", "invalid_identify_frame");
    };
    if req.schema != "runner-identify-request-v1" {
        return refusal(req.execution, "refused", "unsupported_schema");
    }
    if req.execution != shared.cfg.execution {
        return refusal(req.execution, "conflict", "execution_mismatch");
    }
    if req.expected_instance != shared.instance {
        return refusal(req.execution, "conflict", "instance_mismatch");
    }
    // Kernel child-birth capture is not available through safe Rust here; the
    // runner fails closed instead of fabricating an identity proof.
    let st = shared.lock();
    let reason = if st.closed {
        "runner_closed"
    } else if shared.internal || st.exited {
        "child_reaped"
    } else {
        "birth_unavailable"
    };
    refusal(req.execution, "unavailable", reason)
}

async fn process(shared: &Arc<RunnerShared>, id: u64, req: &RunnerRequest) -> RunnerResponse {
    if req.op == "claim" {
        let _effects = shared.effects.lock().await;
        let mut st = shared.lock();
        if st.closed {
            return shared.snapshot(&st, "runner_closed");
        }
        if req.execution != shared.cfg.execution {
            return shared.snapshot(&st, "wrong_execution");
        }
        if st.owner.is_some()
            || req.epoch <= st.epoch
            || req.sequence != 0
            || !req.data.is_empty()
            || req.offset != 0
            || !req.digest.is_empty()
        {
            return shared.snapshot(&st, "controller_conflict");
        }
        st.owner = Some(id);
        st.epoch = req.epoch;
        st.read_frontier = st.base;
        drop(st);
        shared.changed.notify_waiters();
        let st = shared.lock();
        return shared.snapshot(&st, "ok");
    }
    {
        let st = shared.lock();
        if st.closed {
            return shared.snapshot(&st, "runner_closed");
        }
        if req.execution != shared.cfg.execution {
            return shared.snapshot(&st, "wrong_execution");
        }
        if req.op == "status" {
            return shared.snapshot(&st, "ok");
        }
        if st.owner != Some(id) || req.epoch != st.epoch {
            return shared.snapshot(&st, "stale_controller");
        }
    }
    match req.op.as_str() {
        "write" => write(shared, id, req).await,
        "write-receipt" => receipt(shared, id, req),
        "read" => read(shared, id, req).await,
        "consume" => consume(shared, id, req),
        "stop" => {
            {
                let _effects = shared.effects.lock().await;
                let mut st = shared.lock();
                if st.owner != Some(id) || req.epoch != st.epoch {
                    return shared.snapshot(&st, "stale_controller");
                }
                st.blocked = true;
            }
            let code = stop_workload(shared).await;
            let st = shared.lock();
            shared.snapshot(&st, code)
        }
        "release" => {
            let _effects = shared.effects.lock().await;
            let mut st = shared.lock();
            if st.owner != Some(id) || req.epoch != st.epoch {
                return shared.snapshot(&st, "stale_controller");
            }
            st.owner = None;
            drop(st);
            shared.changed.notify_waiters();
            let st = shared.lock();
            shared.snapshot(&st, "released")
        }
        _ => {
            let st = shared.lock();
            shared.snapshot(&st, "unsupported_operation")
        }
    }
}

fn receipt(shared: &RunnerShared, id: u64, req: &RunnerRequest) -> RunnerResponse {
    let st = shared.lock();
    if st.owner != Some(id) || req.epoch != st.epoch {
        return shared.snapshot(&st, "stale_controller");
    }
    let digest = hex::decode(&req.digest).ok();
    let Some(digest) = digest.filter(|d| d.len() == 32) else {
        return shared.snapshot(&st, "invalid_receipt");
    };
    if req.sequence == 0 || !req.data.is_empty() || req.offset != 0 {
        return shared.snapshot(&st, "invalid_receipt");
    }
    match st.receipts.get(&req.sequence) {
        Some(prior) if prior.digest[..] == digest[..] => shared.snapshot(&st, prior.code),
        Some(_) => shared.snapshot(&st, "sequence_conflict"),
        None if req.sequence <= st.last_seq => shared.snapshot(&st, "receipt_evicted"),
        None => shared.snapshot(&st, "write_missing"),
    }
}

async fn write(shared: &Arc<RunnerShared>, id: u64, req: &RunnerRequest) -> RunnerResponse {
    let mut effects = shared.effects.lock().await;
    let digest: [u8; 32] = Sha256::digest(&*req.data).into();
    {
        let mut st = shared.lock();
        if st.owner != Some(id) || req.epoch != st.epoch {
            return shared.snapshot(&st, "stale_controller");
        }
        if let Some(prior) = st.receipts.get(&req.sequence) {
            // Idempotent replay of an identical write; a different payload conflicts.
            let code = if prior.digest == digest {
                prior.code
            } else {
                "sequence_conflict"
            };
            return shared.snapshot(&st, code);
        }
        // Strictly monotonic: next sequence, or a fresh runner adopting the
        // host's monotonic base on its very first write.
        let monotonic = if st.total_writes == 0 {
            req.sequence > st.last_seq
        } else {
            st.last_seq.checked_add(1) == Some(req.sequence)
        };
        if st.blocked
            || st.exited
            || req.sequence == 0
            || !monotonic
            || req.data.is_empty()
            || req.data.len() > RUNNER_MAX_WRITE
        {
            return shared.snapshot(&st, "write_refused");
        }
        st.last_seq = req.sequence;
        st.total_writes = st.total_writes.saturating_add(1);
        st.receipts.insert(
            req.sequence,
            Receipt {
                digest,
                code: "write_unknown",
            },
        );
        while st.receipts.len() > RECEIPT_WINDOW {
            st.receipts.pop_first();
        }
    }
    let code = match &mut *effects {
        Sink::Child(stdin) => {
            let result = tokio::time::timeout(shared.cfg.io_timeout, async {
                stdin.write_all(&req.data).await?;
                stdin.flush().await
            })
            .await;
            if matches!(result, Ok(Ok(()))) {
                "written"
            } else {
                "write_unknown"
            }
        }
        Sink::Internal => {
            let mut st = shared.lock();
            let mut buf = std::mem::take(&mut st.internal_line);
            buf.extend_from_slice(&req.data);
            while let Some(pos) = buf.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = buf.drain(..=pos).collect();
                if let Some(out) = nop_transform(&line[..line.len() - 1]) {
                    shared.push_output(&mut st, &out);
                }
            }
            st.internal_line = buf;
            "written"
        }
        Sink::Closed => "write_unknown",
    };
    let mut st = shared.lock();
    if code != "written" {
        st.blocked = true;
    }
    if let Some(receipt) = st.receipts.get_mut(&req.sequence) {
        receipt.code = code;
    }
    shared.snapshot(&st, code)
}

async fn read(shared: &Arc<RunnerShared>, id: u64, req: &RunnerRequest) -> RunnerResponse {
    let deadline = tokio::time::Instant::now() + shared.cfg.io_timeout;
    loop {
        let notified = shared.changed.notified();
        {
            let st = shared.lock();
            if st.owner != Some(id) || req.epoch != st.epoch {
                return shared.snapshot(&st, "stale_controller");
            }
            let tail = st.base + st.output.len() as u64;
            let Some(offset) = offset_u64(req.offset) else {
                return shared.snapshot(&st, "output_unavailable");
            };
            if offset < st.base
                || offset > st.read_frontier
                || offset > tail
                || st.overflow
                || req.sequence != 0
                || !req.data.is_empty()
                || !req.digest.is_empty()
            {
                return shared.snapshot(&st, "output_unavailable");
            }
            if offset < tail || st.exited || st.output_ended || st.closed {
                let mut response = shared.snapshot(&st, "ok");
                let start = usize::try_from(offset - st.base).unwrap_or(0);
                let end = (start + OUTPUT_CHUNK).min(st.output.len());
                response.data = GoBytes::from(st.output[start..end].to_vec());
                response.offset = to_i64(st.base + end as u64);
                response.at_tail = end == st.output.len();
                return response;
            }
        }
        if tokio::time::timeout_at(deadline, notified).await.is_err() {
            let st = shared.lock();
            return shared.snapshot(&st, "read_timeout");
        }
    }
}

fn consume(shared: &RunnerShared, id: u64, req: &RunnerRequest) -> RunnerResponse {
    let mut st = shared.lock();
    if st.owner != Some(id) || req.epoch != st.epoch {
        return shared.snapshot(&st, "stale_controller");
    }
    let tail = st.base + st.output.len() as u64;
    let Some(offset) = offset_u64(req.offset) else {
        return shared.snapshot(&st, "invalid_consumption");
    };
    if offset < st.base
        || offset > tail
        || offset > st.read_frontier
        || req.sequence != 0
        || !req.data.is_empty()
        || !req.digest.is_empty()
    {
        return shared.snapshot(&st, "invalid_consumption");
    }
    let n = usize::try_from(offset - st.base).unwrap_or(0);
    st.output.drain(..n);
    st.base = offset;
    drop(st);
    shared.changed.notify_waiters();
    let st = shared.lock();
    shared.snapshot(&st, "ok")
}

/// `term`: SIGTERM, grace, SIGKILL. `none`/empty: close stdin, grace, SIGKILL.
async fn stop_workload(shared: &Arc<RunnerShared>) -> &'static str {
    if shared.internal {
        {
            let mut st = shared.lock();
            st.exited = true;
            st.exit_code = 0;
            st.output_ended = true;
        }
        *shared.effects.lock().await = Sink::Closed;
        shared.changed.notify_waiters();
        let _ = shared.exited_tx.send(true);
        return "stopped";
    }
    let mut exited = shared.exited_tx.subscribe();
    let pid = {
        let st = shared.lock();
        if st.exited {
            return "stopped";
        }
        st.pid
    };
    let grace = shared.cfg.io_timeout;
    if shared.cfg.stop_signal == "term" {
        signal_child(shared, pid, nix::sys::signal::Signal::SIGTERM);
    } else {
        *shared.effects.lock().await = Sink::Closed;
    }
    if tokio::time::timeout(grace, exited.wait_for(|e| *e)).await.is_err() {
        signal_child(shared, pid, nix::sys::signal::Signal::SIGKILL);
        if tokio::time::timeout(grace, exited.wait_for(|e| *e))
            .await
            .is_err()
        {
            return "stop_unknown";
        }
    }
    "stopped"
}

/// Signals only the still-unreaped owned child (never a PID from persisted state).
fn signal_child(shared: &RunnerShared, pid: i64, signal: nix::sys::signal::Signal) {
    let st = shared.lock();
    if st.exited || pid <= 1 {
        return;
    }
    if let Ok(raw) = i32::try_from(pid) {
        let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(raw), signal);
    }
}

/// Host-side runner connection (one owned controller connection).
pub(crate) struct RunnerClient {
    io: BufReader<BoxIo>,
    timeout: Duration,
}

impl RunnerClient {
    pub(crate) async fn dial(socket: &Path, timeout: Duration) -> Result<Self, TransportError> {
        let stream = tokio::time::timeout(timeout, UnixStream::connect(socket))
            .await
            .map_err(|_| coded("runner_unavailable"))?
            .map_err(|_| coded("runner_unavailable"))?;
        let cred = stream.peer_cred().map_err(|_| coded("runner_peer_refused"))?;
        if cred.uid() != nix::unistd::getuid().as_raw() {
            return Err(coded("runner_peer_refused"));
        }
        let io: BoxIo = Box::new(stream);
        Ok(Self {
            io: BufReader::new(io),
            timeout,
        })
    }

    /// One request/response round trip bounded by `extra + timeout`.
    pub(crate) async fn call(&mut self, req: &RunnerRequest) -> Result<RunnerResponse, TransportError> {
        let budget = self.timeout + self.timeout;
        let io = &mut self.io;
        let result = tokio::time::timeout(budget, async move {
            ipc::write_frame(io.get_mut(), req).await?;
            match ipc::read_frame(io).await? {
                Some(frame) => serde_json::from_slice::<RunnerResponse>(&frame)
                    .map_err(|_| coded("runner_response_unknown")),
                None => Err(coded("runner_unavailable")),
            }
        })
        .await;
        match result {
            Ok(r) => r,
            Err(_) => Err(coded("runner_timeout")),
        }
    }
}

/// Built-in synchronous nop runner (`__nop-runner`): emits `{"kind":"ready"}`
/// then answers each `notice` frame on stdin with an `applied` frame.
pub(crate) fn run_nop_runner() -> Result<(), TransportError> {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(b"{\"kind\":\"ready\"}\n")?;
    stdout.flush()?;
    let mut reader = std::io::BufReader::with_capacity(sanctuary_wire::MAX_FRAME_BYTES, stdin.lock());
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = reader.read_until(b'\n', &mut line)?;
        if n == 0 {
            return Ok(());
        }
        if line.len() > sanctuary_wire::MAX_FRAME_BYTES {
            continue;
        }
        let body = line.strip_suffix(b"\n").unwrap_or(&line);
        if let Some(out) = nop_transform(body) {
            stdout.write_all(&out)?;
            stdout.flush()?;
        }
    }
}
