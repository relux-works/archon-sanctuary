//! `host.sock` / TLS 1.3 control server (`HS-RSHELL-004`): peer ACL, 32-slot
//! RPC semaphore (released before streaming `wait`/`attach`), closed 26-op
//! dispatch, Tier-1 two-phase `wait`, native PTY `attach`, and `run_host`.

use crate::{
    HostConfig, TransportError,
    host::{Host, Interactive},
    ipc::{self, BoxIo, ListenAcl},
    util::coded,
};
use sanctuary_wire::{
    AttachFrame, ControlOp, GoBytes, GoSlice, MAX_CONCURRENT_RPC, MAX_FRAME_BYTES, Request,
    Response, State, WaitAck, WireAccessMode,
};
use std::{
    os::unix::fs::DirBuilderExt,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncWrite, BufReader, ReadHalf},
    net::{TcpListener, UnixListener},
    sync::{OwnedSemaphorePermit, Semaphore, broadcast::error::RecvError, mpsc},
};

const ATTACH_CHUNK: usize = 32 * 1024;
const MAX_WAIT: Duration = Duration::from_secs(24 * 60 * 60);

fn io_timeout(host: &Host) -> Duration {
    if host.cfg.io_timeout.is_zero() {
        Duration::from_secs(5)
    } else {
        host.cfg.io_timeout
    }
}

pub(crate) fn error_code(e: &TransportError) -> String {
    match e {
        TransportError::Coded { code, message } if message.starts_with(&format!("{code}:")) => {
            message.clone()
        }
        other => other.code().to_owned(),
    }
}

fn response(code: impl Into<String>, state: State) -> Response {
    Response {
        code: code.into(),
        state,
        ..Response::default()
    }
}

async fn send<W: AsyncWrite + Unpin, T: serde::Serialize>(
    w: &mut W,
    value: &T,
    timeout: Duration,
) -> bool {
    matches!(
        tokio::time::timeout(timeout, ipc::write_frame(w, value)).await,
        Ok(Ok(()))
    )
}

/// Closed 26-op dispatch for non-streaming requests.
pub(crate) async fn execute(host: &Arc<Host>, req: &Request) -> Response {
    let state = host.snapshot();
    let Some(op) = req.parsed_op() else {
        return response("unsupported_operation", state);
    };
    let read_only = matches!(
        op,
        ControlOp::Status
            | ControlOp::Observe
            | ControlOp::GoalStatus
            | ControlOp::HookList
            | ControlOp::ReminderList
            | ControlOp::ModelStatus
    );
    if !read_only && (req.execution != state.execution || req.epoch != state.epoch) {
        return response("stale_session", state);
    }
    if !read_only && host.is_shutting_down() {
        return response("host_unavailable", state);
    }
    let mut runner = None;
    let mut interrupted = Vec::new();
    let result: Result<(), TransportError> = match op {
        ControlOp::Status
        | ControlOp::GoalStatus
        | ControlOp::HookList
        | ControlOp::ReminderList
        | ControlOp::ModelStatus => Ok(()),
        ControlOp::Observe => {
            runner = Some(host.op_observe(req.offset));
            Ok(())
        }
        ControlOp::Enqueue => host.op_enqueue(req).await.map(|p| interrupted = p),
        ControlOp::Hold => host.op_fence(false).await,
        ControlOp::Release => host.op_fence(true).await,
        ControlOp::Stop => match host.op_stop().await {
            Ok(r) => {
                let stopped = r.code == "stopped";
                runner = Some(r);
                if stopped {
                    Ok(())
                } else {
                    Err(coded("stop_unknown"))
                }
            }
            Err(_) => Err(coded("stop_unknown")),
        },
        ControlOp::GoalSet => host.op_goal_set(req),
        ControlOp::GoalClear => host.op_goal_clear(req),
        ControlOp::GoalAdvance => host.op_goal_advance(req).await,
        ControlOp::SwitchMode => host.op_switch_mode(req).await,
        ControlOp::HookAdd => host.op_hook_add(req),
        ControlOp::HookRemove => host.op_hook_remove(&req.hook_id),
        ControlOp::HookClear => host.op_hook_clear(),
        ControlOp::ReminderAdd => host.op_reminder_add(req),
        ControlOp::ReminderRemove => host.op_reminder_remove(&req.reminder_id),
        ControlOp::ReminderClear => host.op_reminder_clear(),
        ControlOp::ModelSet => host.op_model_set(req.model_ctrl.as_ref()),
        ControlOp::ModelRevert => host.op_model_revert(),
        ControlOp::Freeze => host.op_freeze(&req.reason).await,
        ControlOp::Unfreeze => host.op_unfreeze().await,
        ControlOp::Wait | ControlOp::Attach => Err(coded("unsupported_operation")),
    };
    let code = match result {
        Ok(()) => "ok".to_owned(),
        Err(e) => error_code(&e),
    };
    Response {
        code,
        state: host.snapshot(),
        runner,
        wait_delivery: None,
        interrupted_pids: if interrupted.is_empty() {
            GoSlice::default()
        } else {
            GoSlice::from(interrupted)
        },
    }
}

/// One control connection (UDS after peer ACL, or authenticated TLS).
async fn handle(host: Arc<Host>, io: BoxIo, permit: OwnedSemaphorePermit) {
    let timeout = io_timeout(&host);
    let (r, mut w) = tokio::io::split(io);
    let mut reader = BufReader::with_capacity(MAX_FRAME_BYTES, r);
    let frame = match tokio::time::timeout(timeout, ipc::read_frame(&mut reader)).await {
        Ok(Ok(Some(frame))) => frame,
        Ok(Err(e)) => {
            send(&mut w, &response(error_code(&e), State::default()), timeout).await;
            return;
        }
        _ => return,
    };
    let req: Request = match ipc::decode(&frame) {
        Ok(req) => req,
        Err(_) => {
            send(&mut w, &response("invalid_frame", State::default()), timeout).await;
            return;
        }
    };
    match req.parsed_op() {
        Some(ControlOp::Wait) => {
            drop(permit);
            serve_wait(host, reader, w, req).await;
        }
        Some(ControlOp::Attach) => {
            drop(permit);
            serve_attach(host, reader, w, req).await;
        }
        _ => {
            let resp = execute(&host, &req).await;
            send(&mut w, &resp, timeout).await;
            drop(permit);
        }
    }
}

struct WaiterGuard {
    host: Arc<Host>,
    id: u64,
}

impl Drop for WaiterGuard {
    fn drop(&mut self) {
        self.host.unregister_waiter(self.id);
    }
}

fn spawn_frame_reader(
    mut reader: BufReader<ReadHalf<BoxIo>>,
) -> (mpsc::Receiver<Vec<u8>>, tokio::task::JoinHandle<()>) {
    let (tx, rx) = mpsc::channel(16);
    let task = tokio::spawn(async move {
        while let Ok(Some(frame)) = ipc::read_frame(&mut reader).await {
            if tx.send(frame).await.is_err() {
                break;
            }
        }
    });
    (rx, task)
}

/// Tier-1 `wait`: deliver the queued interactive items, then require a
/// matching `WaitAck` before removing them. Unacked items are retained.
async fn serve_wait<W: AsyncWrite + Unpin>(
    host: Arc<Host>,
    reader: BufReader<ReadHalf<BoxIo>>,
    mut w: W,
    req: Request,
) {
    let timeout = io_timeout(&host);
    let state = host.snapshot();
    if !req.execution.is_empty() && req.execution != state.execution {
        send(&mut w, &response("stale_session", state), timeout).await;
        return;
    }
    let (id, notify) = match host.register_waiter() {
        Ok(v) => v,
        Err(e) => {
            send(&mut w, &response(error_code(&e), host.snapshot()), timeout).await;
            return;
        }
    };
    let _guard = WaiterGuard {
        host: host.clone(),
        id,
    };
    let (mut frames, reader_task) = spawn_frame_reader(reader);
    let deadline = (req.wait_timeout_ms > 0).then(|| {
        let ms = u64::try_from(req.wait_timeout_ms).unwrap_or(0);
        tokio::time::Instant::now() + Duration::from_millis(ms).min(MAX_WAIT)
    });
    let mut shutdown = host.shutdown_rx();
    loop {
        if let Some(delivery) = host.claim_for_wait() {
            let offer = Response {
                code: "ok".to_owned(),
                state: host.snapshot(),
                wait_delivery: Some(delivery.clone()),
                ..Response::default()
            };
            if !send(&mut w, &offer, timeout).await {
                host.release_wait();
                break;
            }
            match tokio::time::timeout(timeout, frames.recv()).await {
                Ok(Some(frame)) => match ipc::decode::<WaitAck>(&frame) {
                    Ok(ack) if ack.delivery_id == delivery.delivery_id => {
                        let code = match host.ack_wait(&delivery.items) {
                            Ok(()) => "acked".to_owned(),
                            Err(e) => error_code(&e),
                        };
                        send(&mut w, &response(code, host.snapshot()), timeout).await;
                    }
                    _ => host.release_wait(),
                },
                _ => host.release_wait(),
            }
            break;
        }
        let sleep = async {
            match deadline {
                Some(d) => tokio::time::sleep_until(d).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = notify.notified() => {}
            frame = frames.recv() => {
                if frame.is_none() {
                    break;
                }
            }
            () = sleep => {
                send(&mut w, &response("timeout", host.snapshot()), timeout).await;
                break;
            }
            () = crate::util::until_true(&mut shutdown) => break,
        }
    }
    reader_task.abort();
}

struct AttachGuard {
    host: Arc<Host>,
}

impl Drop for AttachGuard {
    fn drop(&mut self) {
        self.host.lock().attach_active = false;
    }
}

fn frame(kind: &str, data: Vec<u8>) -> AttachFrame {
    AttachFrame {
        kind: kind.to_owned(),
        data: if data.is_empty() {
            GoBytes::default()
        } else {
            GoBytes::from(data)
        },
        ..AttachFrame::default()
    }
}

/// Native PTY `attach`: replay, live output, input/resize/detach, exit.
async fn serve_attach<W: AsyncWrite + Unpin>(
    host: Arc<Host>,
    reader: BufReader<ReadHalf<BoxIo>>,
    mut w: W,
    req: Request,
) {
    let timeout = io_timeout(&host);
    let state = host.snapshot();
    if !req.execution.is_empty() && req.execution != state.execution {
        send(&mut w, &response("stale_session", state), timeout).await;
        return;
    }
    let feats = state.features.clone().unwrap_or_default();
    if state.access_mode == Some(WireAccessMode::Locked) || !feats.external_attach {
        send(&mut w, &response("access_locked", state), timeout).await;
        return;
    }
    let Some(Interactive::Native(session)) = host.interactive() else {
        send(&mut w, &response("attach_unsupported", state), timeout).await;
        return;
    };
    let busy = {
        let mut inner = host.lock();
        let busy = inner.attach_active;
        inner.attach_active = true;
        busy
    };
    if busy {
        send(&mut w, &response("attach_in_use", host.snapshot()), timeout).await;
        return;
    }
    let _guard = AttachGuard { host: host.clone() };
    // Atomically snapshot replay and subscribe BEFORE resizing so the child's
    // SIGWINCH redraw is captured in `output` without any drop or duplication.
    let (replay, mut output) = session.attach_snapshot();
    if req.attach_rows > 0 && req.attach_cols > 0 {
        let s = session.clone();
        let (rows, cols) = (req.attach_rows, req.attach_cols);
        match tokio::task::spawn_blocking(move || s.resize(rows, cols)).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                send(&mut w, &response(error_code(&e), host.snapshot()), timeout).await;
                return;
            }
            Err(_) => {
                send(&mut w, &response("resize_failed", host.snapshot()), timeout).await;
                return;
            }
        }
    } else {
        let s = session.clone();
        let _ = tokio::task::spawn_blocking(move || s.signal_winch()).await;
    }
    if !send(&mut w, &response("ok", host.snapshot()), timeout).await {
        return;
    }
    for chunk in replay.chunks(ATTACH_CHUNK) {
        if !send(&mut w, &frame("output", chunk.to_vec()), timeout).await {
            return;
        }
    }
    let (mut frames, reader_task) = spawn_frame_reader(reader);
    let mut exited = session.exited();
    let mut shutdown = host.shutdown_rx();
    // Coalesce live resize bursts so at most ONE blocking resize/scan runs at
    // a time while `output.recv()` keeps pumping concurrently with zero stalls.
    let mut resize_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut pending_resize: Option<(u16, u16)> = None;
    loop {
        let resize_done = async {
            match resize_task.as_mut() {
                Some(handle) => {
                    let _ = handle.await;
                }
                None => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            out = output.recv() => match out {
                Ok(data) => {
                    let mut ok = true;
                    for chunk in data.chunks(ATTACH_CHUNK) {
                        ok &= send(&mut w, &frame("output", chunk.to_vec()), timeout).await;
                    }
                    if !ok {
                        break;
                    }
                }
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => break,
            },
            incoming = frames.recv() => {
                let Some(raw) = incoming else { break };
                let Ok(f) = ipc::decode::<AttachFrame>(&raw) else { break };
                match f.kind.as_str() {
                    "input" => {
                        host.on_attach_input();
                        if session.write_input(&f.data).is_err() {
                            break;
                        }
                    }
                    "resize" => {
                        if resize_task.is_none() {
                            let s = session.clone();
                            let (rows, cols) = (f.rows, f.cols);
                            resize_task = Some(tokio::task::spawn_blocking(move || {
                                let _ = s.resize(rows, cols);
                            }));
                        } else {
                            pending_resize = Some((f.rows, f.cols));
                        }
                    }
                    "detach" => {
                        send(&mut w, &frame("detach", Vec::new()), timeout).await;
                        break;
                    }
                    _ => break,
                }
            }
            () = resize_done => {
                resize_task = None;
                if let Some((rows, cols)) = pending_resize.take() {
                    let s = session.clone();
                    resize_task = Some(tokio::task::spawn_blocking(move || {
                        let _ = s.resize(rows, cols);
                    }));
                }
            }
            () = crate::util::until_true(&mut exited) => {
                // Drain any final burst before announcing exit.
                while let Ok(data) = output.try_recv() {
                    send(&mut w, &frame("output", data), timeout).await;
                }
                send(&mut w, &frame("exit", Vec::new()), timeout).await;
                break;
            }
            () = crate::util::until_true(&mut shutdown) => {
                send(&mut w, &frame("exit", Vec::new()), timeout).await;
                break;
            }
        }
    }
    reader_task.abort();
}

async fn accept_loop(
    host: Arc<Host>,
    listener: UnixListener,
    acl: ListenAcl,
    tls: Option<(TcpListener, tokio_rustls::TlsAcceptor)>,
) {
    let slots = Arc::new(Semaphore::new(MAX_CONCURRENT_RPC));
    let mut shutdown = host.shutdown_rx();
    let (tcp, acceptor) = match tls {
        Some((l, a)) => (Some(l), Some(a)),
        None => (None, None),
    };
    loop {
        let tls_accept = async {
            match &tcp {
                Some(l) => l.accept().await.ok(),
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = crate::util::until_true(&mut shutdown) => break,
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else { continue };
                if ipc::peer_allowed(&stream, &acl).is_err() {
                    continue;
                }
                let Ok(permit) = slots.clone().acquire_owned().await else { break };
                tokio::spawn(handle(host.clone(), Box::new(stream), permit));
            }
            accepted = tls_accept => {
                let (Some((stream, _)), Some(acceptor)) = (accepted, acceptor.clone()) else { continue };
                let host = host.clone();
                let slots = slots.clone();
                tokio::spawn(async move {
                    let timeout = io_timeout(&host);
                    let Ok(Ok(tls)) = tokio::time::timeout(timeout, acceptor.accept(stream)).await else {
                        return;
                    };
                    let Ok(permit) = slots.acquire_owned().await else { return };
                    handle(host, Box::new(tls), permit).await;
                });
            }
        }
    }
    // Wait for in-flight non-streaming RPCs (notably `stop`, which triggers
    // shutdown before writing its response frame) to flush their reply before
    // `run()` tears down the daemon process.
    let drain = io_timeout(&host).max(Duration::from_secs(7));
    let _ = tokio::time::timeout(
        drain,
        slots.acquire_many(u32::try_from(MAX_CONCURRENT_RPC).unwrap_or(32)),
    )
    .await;
}

async fn dispatcher(host: Arc<Host>) {
    let mut shutdown = host.shutdown_rx();
    loop {
        tokio::select! {
            () = host.wake.notified() => {}
            () = tokio::time::sleep(Duration::from_millis(250)) => {}
            () = crate::util::until_true(&mut shutdown) => break,
        }
        if host.interactive().is_some() {
            let _ = host.flush_interactive().await;
        } else {
            for _ in 0..64 {
                if !matches!(host.deliver_one().await, Ok(true)) {
                    break;
                }
                // Give external script runners (e.g. `run_lead.sh` echoing
                // `applied` just before spawning its agent child) a brief
                // settle window so `deliver_one`'s descendant gate observes the
                // spawned child before piping the next queued notice.
                if host.external_runner_pid().is_some() && host.has_queued_records() {
                    tokio::select! {
                        () = tokio::time::sleep(Duration::from_millis(50)) => {}
                        () = crate::util::until_true(&mut shutdown) => break,
                    }
                }
            }
        }
    }
}

async fn ticker(host: Arc<Host>) {
    let period = if host.cfg.poll_interval.is_zero() {
        Duration::from_secs(1)
    } else {
        host.cfg.poll_interval.max(Duration::from_millis(50))
    };
    let mut shutdown = host.shutdown_rx();
    loop {
        tokio::select! {
            () = tokio::time::sleep(period) => {}
            () = crate::util::until_true(&mut shutdown) => break,
        }
        host.tick().await;
    }
}

fn drain_osc_reports(host: &Host, session: &crate::pty::NativeSession, expected_gen: u64) {
    let reports: Vec<_> = session
        .drain_osc_events()
        .into_iter()
        .filter_map(|ev| match ev {
            sanctuary_wire::Osc7501Event::Report(r) => Some(r),
            sanctuary_wire::Osc7501Event::Query => None,
        })
        .collect();
    if !reports.is_empty() {
        host.apply_osc7501_batch(reports, session.is_alive(), expected_gen);
    }
}

async fn watch_osc7501(host: Arc<Host>) {
    let mut shutdown = host.shutdown_rx();
    let mut gen_rx = host.interactive_gen();
    loop {
        if *shutdown.borrow() {
            break;
        }
        let current_gen = *gen_rx.borrow_and_update();
        let native = match host.interactive() {
            Some(Interactive::Native(s)) => Some(s),
            _ => None,
        };
        let Some(session) = native else {
            tokio::select! {
                res = gen_rx.changed() => {
                    if res.is_err() {
                        break;
                    }
                }
                () = tokio::time::sleep(Duration::from_millis(250)) => {}
                () = crate::util::until_true(&mut shutdown) => break,
            }
            continue;
        };
        let notify = session.osc_notify();
        let mut reader_done = session.reader_done();
        let mut exited = session.exited();
        loop {
            drain_osc_reports(&host, &session, current_gen);
            if *reader_done.borrow() || *gen_rx.borrow() != current_gen {
                break;
            }
            tokio::select! {
                () = notify.notified() => {}
                () = crate::util::until_true(&mut reader_done) => break,
                res = gen_rx.changed() => {
                    if res.is_err() {
                        return;
                    }
                    break;
                }
                () = crate::util::until_true(&mut exited) => {
                    let _ = tokio::time::timeout(
                        Duration::from_millis(250),
                        crate::util::until_true(&mut reader_done),
                    )
                    .await;
                    break;
                }
                () = crate::util::until_true(&mut shutdown) => return,
            }
        }
        // Drain any final OSC 7501 reports parsed before reader EOF, then wait
        // on the dedicated session-generation watch (never competing for
        // `host.wake`).
        drain_osc_reports(&host, &session, current_gen);
        if *gen_rx.borrow() != current_gen {
            continue;
        }
        tokio::select! {
            res = gen_rx.changed() => {
                if res.is_err() {
                    break;
                }
            }
            () = tokio::time::sleep(Duration::from_millis(250)) => {}
            () = crate::util::until_true(&mut shutdown) => break,
        }
    }
}

async fn watch_workload(host: Arc<Host>) {
    let mut shutdown = host.shutdown_rx();
    let runner = host.runner_exited();
    let native = match host.interactive() {
        Some(Interactive::Native(s)) => {
            let gen_rx = host.interactive_gen();
            let expected_gen = *gen_rx.borrow();
            Some((s, expected_gen))
        }
        _ => None,
    };
    let wait_runner = async {
        match runner {
            Some(mut rx) => {
                let _ = rx.wait_for(|e| *e).await;
            }
            None => std::future::pending::<()>().await,
        }
    };
    let wait_native = async {
        match &native {
            Some((s, _)) => {
                let mut exited = s.exited();
                let _ = exited.wait_for(|e| *e).await;
            }
            None => std::future::pending::<()>().await,
        }
    };
    tokio::select! {
        () = wait_runner => host.trigger_shutdown(),
        () = wait_native => {
            if let Some((session, expected_gen)) = native {
                let mut reader_done = session.reader_done();
                let _ = tokio::time::timeout(
                    Duration::from_millis(250),
                    crate::util::until_true(&mut reader_done),
                )
                .await;
                drain_osc_reports(&host, &session, expected_gen);
            }
            host.clear_transient_program_status();
            host.trigger_shutdown();
        }
        () = crate::util::until_true(&mut shutdown) => {}
    }
}

async fn watch_signals(host: Arc<Host>) {
    use tokio::signal::unix::{SignalKind, signal};
    let (Ok(mut term), Ok(mut int)) = (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) else {
        return;
    };
    let mut shutdown = host.shutdown_rx();
    tokio::select! {
        _ = term.recv() => host.trigger_shutdown(),
        _ = int.recv() => host.trigger_shutdown(),
        () = crate::util::until_true(&mut shutdown) => {}
    }
}

fn remove_quiet(path: &std::path::Path) {
    let _ = std::fs::remove_file(path);
}

async fn setup_tls(
    host: &Host,
) -> Result<Option<(TcpListener, tokio_rustls::TlsAcceptor)>, TransportError> {
    let remote = host.snapshot().access_mode == Some(WireAccessMode::Remote);
    let Some(addr) = host.cfg.tls_listen.as_deref().filter(|a| !a.trim().is_empty()) else {
        return Ok(None);
    };
    if !remote {
        return Ok(None);
    }
    let config = crate::tls::server_config(&host.cfg.home_dir.join("authorized_keys"))?;
    let listener = TcpListener::bind(addr).await?;
    Ok(Some((listener, tokio_rustls::TlsAcceptor::from(config))))
}

/// Address the TLS listener actually bound (for `127.0.0.1:0` configs).
pub(crate) fn tls_local_addr_file(cfg: &HostConfig) -> std::path::PathBuf {
    cfg.state_dir.join("tls.addr")
}

/// Full host lifecycle (`start` / `serve`).
pub(crate) async fn run(cfg: HostConfig) -> Result<(), TransportError> {
    if cfg.execution.trim().is_empty() || !sanctuary_wire::is_scalar(&cfg.execution) {
        return Err(coded("invalid_execution"));
    }
    sanctuary_store::validate_socket_path(&cfg.host_socket)?;
    if cfg.mode == sanctuary_wire::WireMode::Headless || cfg.spawn_runner {
        sanctuary_store::validate_socket_path(&cfg.runner_socket)?;
    }
    // Before touching any directory: a group-shared socket never lives in
    // (and never loosens) the private state directory.
    ipc::validate_acl(&cfg.socket_acl)?;
    ipc::check_socket_dir_separation(&cfg.host_socket, &cfg.socket_acl, &cfg.state_dir)?;
    if cfg.fresh && cfg.state_dir.is_dir() {
        // Never unlink state guarded by a live host.lock: take the lock first
        // (fails `host_already_active`), clear state and sockets while holding
        // it, then drop the lock file so the store starts a fresh execution.
        if sanctuary_store::is_lock_held(&cfg.state_dir)? {
            return Err(coded("host_already_active"));
        }
        let guard = sanctuary_store::HostLockGuard::acquire(&cfg.state_dir)?;
        remove_quiet(&cfg.state_dir.join("state.json"));
        remove_quiet(&cfg.host_socket);
        if cfg.spawn_runner {
            remove_quiet(&cfg.runner_socket);
        }
        remove_quiet(&cfg.state_dir.join("host.lock"));
        drop(guard);
    }
    if let Some(parent) = cfg.state_dir.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
    }
    let state_dir = cfg.state_dir.clone();
    let store = sanctuary_store::SessionStore::open(&state_dir)?;
    // A first start that fails before persisting anything must not leave a
    // bare host.lock behind (the store treats that as lost state).
    let abandon = |state_dir: &std::path::Path| {
        if !state_dir.join("state.json").exists() {
            remove_quiet(&state_dir.join("host.lock"));
        }
    };
    let prior = store.read()?;
    let (listener, acl) = match ipc::bind_socket(&cfg.host_socket, &cfg.socket_acl, Some(&cfg.state_dir)).await {
        Ok(bound) => bound,
        Err(e) => {
            drop(store);
            abandon(&state_dir);
            return Err(e);
        }
    };
    let socket = cfg.host_socket.clone();
    let host = match Host::new(cfg, store, prior) {
        Ok(host) => host,
        Err(e) => {
            remove_quiet(&socket);
            abandon(&state_dir);
            return Err(e);
        }
    };
    let started = async {
        host.start().await?;
        setup_tls(&host).await
    }
    .await;
    let tls = match started {
        Ok(tls) => tls,
        Err(e) => {
            host.close().await;
            drop(host);
            abandon(&state_dir);
            return Err(e);
        }
    };
    if let Some((l, _)) = &tls
        && let Ok(addr) = l.local_addr() {
            let _ = std::fs::write(tls_local_addr_file(&host.cfg), addr.to_string());
        }
    let tasks = [
        tokio::spawn(dispatcher(host.clone())),
        tokio::spawn(ticker(host.clone())),
        tokio::spawn(watch_osc7501(host.clone())),
        tokio::spawn(watch_workload(host.clone())),
        tokio::spawn(watch_signals(host.clone())),
    ];
    accept_loop(host.clone(), listener, acl, tls).await;
    host.trigger_shutdown();
    for task in &tasks {
        task.abort();
    }
    host.close().await;
    Ok(())
}
