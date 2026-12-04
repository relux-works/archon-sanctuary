use super::*;
use std::{
    os::fd::{AsFd, AsRawFd},
    os::unix::net::UnixListener,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

pub(super) fn strict_uds(binary: &Path) -> Result<()> {
    let fixture = Fixture::new()?;
    let mut daemon = Daemon::start(&fixture, binary, "strict", &[])?;
    let before = daemon.status()?;
    for raw in [
        b"{\"op\":\"status\",\"unknown\":true}\n".as_slice(),
        b"{\"op\":\"enqueue\",\"notice\":{\"id\":\"x\",\"prompt\":\"x\",\"unknown\":true}}\n",
        b"{\"op\":\"goal.set\",\"goal\":{\"steps\":[{\"objective\":\"x\",\"unknown\":true}]}}\n",
    ] {
        ensure!(
            raw_rpc(&daemon.socket, raw)?["code"] == "invalid_frame",
            "unknown fields accepted"
        );
    }
    let mut oversized = b"{\"op\":\"status\",\"execution\":\"".to_vec();
    oversized.resize(MAX_FRAME_BYTES + 1, b'x');
    oversized.extend_from_slice(b"\"}\n");
    ensure!(
        raw_rpc(&daemon.socket, &oversized)?["code"] == "frame_too_large",
        "oversized frame accepted"
    );
    ensure!(
        rpc(&daemon.socket, &json!({"op":"not_an_operation"}))?["code"] == "unsupported_operation",
        "unknown op admitted"
    );
    let response = rpc(
        &daemon.socket,
        &json!({"op":"enqueue","execution":"strict","epoch":0,"notice":{"id":"stale","prompt":"x"}}),
    )?;
    ensure!(
        response["code"] == "stale_session",
        "stale epoch admitted: {response}"
    );
    let after = daemon.status()?;
    ensure!(
        after["state"]["sequence"] == before["state"]["sequence"]
            && after["state"]["records"] == before["state"]["records"],
        "negative frames mutated state"
    );
    daemon.stop()
}
fn interactive<'a>(fixture: &'a Fixture, binary: &Path, name: &str) -> Result<Daemon<'a>> {
    let script = fixture.script(
        &format!("{name}-tty"),
        "printf '> human draft'; exec /bin/cat",
    )?;
    Daemon::start(
        fixture,
        binary,
        name,
        &[
            "--mode=interactive",
            "--interactive-backend=native",
            "--cmd",
            &path(&script),
        ],
    )
}
pub(super) fn wait_ack(binary: &Path) -> Result<()> {
    let fixture = Fixture::new()?;
    let mut daemon = interactive(&fixture, binary, "wait")?;
    let mut waiter = open_wait(&daemon)?;
    eventually(SHORT, || {
        Ok(daemon.status()?["state"]["wait_subscribers"]
            .as_i64()
            .unwrap_or(0)
            > 0)
    })?;
    for _ in 0..12 {
        let started = Instant::now();
        ensure!(daemon.status()?["code"] == "ok", "status while waiting");
        ensure!(
            started.elapsed() < Duration::from_millis(500),
            "wait starved status"
        );
    }
    daemon.enqueue("unacked", false)?;
    let response = read_frame(&mut waiter)?;
    ensure!(
        response["code"] == "ok"
            && response["wait_delivery"]["items"]
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v["id"] == "unacked")),
        "wait omitted notice"
    );
    ensure!(pending(&daemon.status()?, "unacked"), "dequeued before ACK");
    drop(waiter);
    eventually(SHORT, || {
        Ok(daemon.status()?["state"]["wait_subscribers"]
            .as_i64()
            .unwrap_or(0)
            == 0)
    })?;
    ensure!(
        pending(&daemon.status()?, "unacked"),
        "disconnect lost unacked notice"
    );
    let mut waiter = open_wait(&daemon)?;
    let response = read_frame(&mut waiter)?;
    ack(&mut waiter, &response)?;
    eventually(SHORT, || Ok(!pending(&daemon.status()?, "unacked")))?;
    drop(waiter);
    let mut urgent = open_wait(&daemon)?;
    eventually(SHORT, || {
        Ok(daemon.status()?["state"]["wait_subscribers"]
            .as_i64()
            .unwrap_or(0)
            > 0)
    })?;
    daemon.enqueue("urgent", true)?;
    let response = read_frame(&mut urgent)?;
    ensure!(
        response["wait_delivery"]["items"]
            .as_array()
            .is_some_and(|items| items
                .iter()
                .any(|i| i["id"] == "urgent" && i["urgent"] == true)),
        "urgent wait delivery missing"
    );
    ack(&mut urgent, &response)?;
    eventually(SHORT, || Ok(!pending(&daemon.status()?, "urgent")))?;
    drop(urgent);
    let (_, socket) = fixture.paths("wait");
    let out = fixture.execute(
        binary,
        &[
            "wait".into(),
            "--home".into(),
            path(&fixture.home),
            "--socket".into(),
            path(&socket),
            "--execution=wait".into(),
            "--timeout=100ms".into(),
        ],
        SHORT,
    )?;
    ensure!(
        out.status.code() == Some(124),
        "wait timeout exit was {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    ensure!(
        serde_json::from_slice::<Value>(&out.stdout)?["code"] == "timeout",
        "wait timeout JSON"
    );
    daemon.stop()
}

pub(super) fn detach(binary: &Path) -> Result<()> {
    use nix::{
        fcntl::{FcntlArg, FdFlag, OFlag, fcntl},
        poll::{PollFd, PollFlags, poll},
        unistd::pipe,
    };
    let fixture = Fixture::new()?;
    // Intentionally inheritable >=3 write FD; stdio is redirected to separate
    // files so this detects arbitrary descriptor leakage, not just stdout.
    let (read, write) = pipe()?;
    ensure!(write.as_raw_fd() >= 3, "fixture pipe fd is not >=3");
    fcntl(write.as_raw_fd(), FcntlArg::F_SETFD(FdFlag::empty()))?;
    fcntl(read.as_raw_fd(), FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))?;
    let args = fixture.host_args(binary, "detach", &["--detach"])?;
    let mut command = fixture.command(binary);
    command
        .args(args)
        .env("HALIGWARD_SANCTUARY_DETACHED", "1")
        .env("ARCHON_SANCTUARY_DETACHED", "1");
    let receipt = fixture.execute_command(command, START)?.json()?;
    let mut daemon = Daemon::from_receipt(&fixture, "detach", &receipt)?;
    drop(write);
    fcntl(read.as_raw_fd(), FcntlArg::F_SETFL(OFlag::O_NONBLOCK))?;
    let mut polls = [PollFd::new(
        read.as_fd(),
        PollFlags::POLLIN | PollFlags::POLLHUP,
    )];
    ensure!(
        poll(&mut polls, 1000u16)? > 0,
        "inherited pipe never reached EOF while daemon alive"
    );
    let mut byte = [0u8; 1];
    ensure!(
        nix::unistd::read(read.as_raw_fd(), &mut byte)? == 0,
        "inherited FD is not closed"
    );
    ensure!(
        daemon.status()?["code"] == "ok",
        "daemon died during EOF check"
    );
    // A hook subprocess is a true descendant of the detached host. It starts a
    // second detached host with captured stdin plan, exercising nested detach.
    let inner_plan = fixture.plan(binary, "nested")?;
    let nested_receipt = fixture.root.path().join("nested-receipt.json");
    let (state, socket) = fixture.paths("nested");
    let script=fixture.script("nested-launch",&format!("test -z \"${{HALIGWARD_SANCTUARY_DETACHED:-}}\"\ntest -z \"${{ARCHON_SANCTUARY_DETACHED:-}}\"\n{} start --home {} --execution nested --state {} --socket {} --runner {} --workspace {} --adapter json-fixture --input-state idle --auto-supervisor-hook=false --detach < {} > {}",quote(binary),quote(&fixture.home),quote(&state),quote(&socket),quote(&state.join("runner.sock")),quote(fixture.root.path()),quote(&inner_plan),quote(&nested_receipt)))?;
    daemon.request(json!({"op":"hook.add","hook":{"id":"nested","events":["goal_completed"],"command":path(&script),"once":true}}))?;
    goal(&daemon, 2)?;
    daemon.request(json!({"op":"goal.advance"}))?;
    daemon.request(json!({"op":"goal.advance"}))?;
    eventually(Duration::from_secs(12), || {
        Ok(fs::read(&nested_receipt)
            .ok()
            .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
            .is_some_and(|v| v["code"] == "ok"))
    })?;
    let receipt: Value = serde_json::from_slice(&fs::read(&nested_receipt)?)?;
    let mut nested = Daemon::from_receipt(&fixture, "nested", &receipt)?;
    nested.stop()?;
    // Valid arguments but a child that cannot initialize must never emit ok.
    let bad_plan = fixture.root.path().join("missing-executable-plan.json");
    write_private(
        &bad_plan,
        &serde_json::to_vec(
            &json!({"binary":fixture.root.path().join("absent-executable"),"cwd":fixture.root.path(),"args":[],"env":[]}),
        )?,
    )?;
    let mut args = fixture.host_args(binary, "early", &["--detach"])?;
    args.extend(["--plan".into(), path(&bad_plan)]);
    let bad = fixture.execute(binary, &args, START)?;
    ensure!(!bad.status.success(), "early child exit produced success");
    ensure!(
        !serde_json::from_slice::<Value>(&bad.stdout).is_ok_and(|v| v["code"] == "ok"),
        "false detached receipt"
    );
    ensure!(
        String::from_utf8_lossy(&bad.stdout).contains("daemon_start_failed")
            || String::from_utf8_lossy(&bad.stderr).contains("daemon_start_failed"),
        "missing daemon_start_failed"
    );
    ensure!(
        !fixture.paths("early").1.exists(),
        "socket survived failed startup"
    );
    daemon.stop()
}
fn quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
}
fn goal(daemon: &Daemon<'_>, steps: usize) -> Result<()> {
    let steps = (0..steps)
        .map(|n| json!({"objective":format!("step {n}")}))
        .collect::<Vec<_>>();
    daemon.request(json!({"op":"goal.set","goal":{"objective":"fixture goal","steps":steps,"grace_ms":600000,"max_nudges":10}}))?;
    Ok(())
}
fn applied(daemon: &Daemon<'_>, sequence: u64) -> Result<()> {
    eventually(SHORT, || {
        let s = daemon.status()?;
        Ok(s["state"]["sequence"].as_u64() == Some(sequence)
            && s["state"]["records"]
                .as_array()
                .and_then(|a| a.last())
                .is_some_and(|r| r["state"] == "applied"))
    })
}
fn add_retained(daemon: &Daemon<'_>) -> Result<()> {
    goal(daemon, 3)?;
    daemon.request(json!({"op":"hook.add","hook":{"id":"keep-hook","events":["goal_completed"],"command":"/usr/bin/true","once":false}}))?;
    daemon.request(json!({"op":"reminder.add","reminder":{"id":"keep-reminder","prompt":"remember","trigger_event":"goal_completed","enabled":true,"once":false}}))?;
    Ok(())
}
pub(super) fn reclaim(binary: &Path) -> Result<()> {
    let fixture = Fixture::new()?;
    let mut old = Daemon::start(&fixture, binary, "reclaim", &[])?;
    add_retained(&old)?;
    old.enqueue("retained", false)?;
    applied(&old, 1)?;
    let before = old.status()?;
    let collision = fixture.execute(
        binary,
        &fixture.host_args(binary, "reclaim", &["--fresh"])?,
        START,
    )?;
    ensure!(
        !collision.status.success(),
        "--fresh stole a live host lock"
    );
    ensure!(
        String::from_utf8_lossy(&collision.stderr).contains("host_already_active"),
        "wrong fresh refusal: {}",
        String::from_utf8_lossy(&collision.stderr)
    );
    ensure!(
        old.status()?["state"]["epoch"] == before["state"]["epoch"],
        "fresh modified active epoch"
    );
    old.crash();
    for name in ["host.sock", "runner.sock"] {
        let socket = old.state.join(name);
        if !socket.exists() {
            drop(UnixListener::bind(&socket)?);
        }
        ensure!(
            UnixStream::connect(&socket).is_err(),
            "crashed socket still active"
        );
    }
    let mut new = Daemon::start(&fixture, binary, "reclaim", &[])?;
    continuity(&before, &new.status()?)?;
    new.enqueue("after-restart", false)?;
    applied(&new, 2)?;
    new.stop()
}
fn continuity(before: &Value, after: &Value) -> Result<()> {
    let a = &before["state"];
    let b = &after["state"];
    ensure!(
        b["epoch"].as_u64() > a["epoch"].as_u64(),
        "restart did not increase epoch"
    );
    for key in ["sequence", "records", "wake_hooks", "reminders"] {
        ensure!(
            a[key] == b[key],
            "handoff changed {key}: before={} after={}",
            a[key],
            b[key]
        );
    }
    ensure!(
        a["goal"]["spec"] == b["goal"]["spec"]
            && a["goal"]["current_index"] == b["goal"]["current_index"],
        "GoalChain continuity lost"
    );
    Ok(())
}
pub(super) fn soak(binary: &Path) -> Result<()> {
    let fixture = Fixture::new()?;
    let mut daemon = Daemon::start(&fixture, binary, "soak", &[])?;
    for sequence in 1..=205 {
        let response = daemon.enqueue(&format!("soak-{sequence}"), false)?;
        ensure!(
            response["state"]["sequence"].as_u64() == Some(sequence),
            "nonmonotonic assigned sequence"
        );
        applied(&daemon, sequence)?;
        check_sequences(&daemon.status()?)?;
    }
    let runner = daemon.request(json!({"op":"observe"}))?;
    ensure!(
        runner["runner"]["writes"]
            .as_u64()
            .is_some_and(|n| n >= 205),
        "runner did not apply >200 writes: {runner}"
    );
    // Exercise event-reminder coalescing after the legacy lifetime ceilings.
    daemon.request(json!({"op":"reminder.add","reminder":{"id":"coalesce","prompt":"remind","trigger_event":"goal_step","enabled":true,"once":false}}))?;
    goal(&daemon, 5)?;
    let before = daemon.status()?;
    for _ in 0..3 {
        daemon.request(json!({"op":"goal.advance"}))?;
        check_sequences(&daemon.status()?)?;
    }
    let after = daemon.status()?;
    ensure!(
        after["state"]["sequence"].as_u64() >= before["state"]["sequence"].as_u64(),
        "coalescing reset sequence"
    );
    if let (Some(old), Some(new)) = (
        before["state"]["records"].as_array(),
        after["state"]["records"].as_array(),
    ) {
        for a in old {
            if let Some(b) = new.iter().find(|b| b["notice"]["id"] == a["notice"]["id"]) {
                ensure!(
                    a["sequence"] == b["sequence"],
                    "coalescing renumbered retained record"
                );
            }
        }
    }
    daemon.stop()
}
fn check_sequences(response: &Value) -> Result<()> {
    let records = response["state"]["records"]
        .as_array()
        .context("records missing")?;
    ensure!(records.len() <= 32, "uncompacted mailbox");
    let mut prev = None;
    for r in records {
        let seq = r["sequence"].as_u64().context("sequence missing")?;
        if let Some(n) = prev {
            ensure!(seq == n + 1, "noncontiguous record sequences");
        }
        prev = Some(seq);
    }
    if let Some(n) = prev {
        ensure!(
            response["state"]["sequence"].as_u64() == Some(n),
            "state sequence diverged from tail"
        );
    }
    Ok(())
}

struct Target {
    stop: Arc<AtomicBool>,
    attempts: Arc<AtomicUsize>,
    thread: Option<thread::JoinHandle<Result<()>>>,
}
impl Target {
    fn start(socket: &Path) -> Result<Self> {
        let listener = UnixListener::bind(socket)?;
        fs::set_permissions(socket, fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let attempts = Arc::new(AtomicUsize::new(0));
        let flag = stop.clone();
        let count = attempts.clone();
        let thread = thread::spawn(move || {
            while !flag.load(Ordering::Relaxed) {
                let (mut stream, _) = match listener.accept() {
                    Ok(c) => c,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                        continue;
                    }
                    Err(e) => return Err(e.into()),
                };
                stream.set_read_timeout(Some(SHORT))?;
                stream.set_write_timeout(Some(SHORT))?;
                let mut reader = BufReader::new(stream.try_clone()?);
                let mut raw = String::new();
                reader
                    .by_ref()
                    .take(MAX_FRAME_BYTES as u64)
                    .read_line(&mut raw)?;
                let request: Value = serde_json::from_str(&raw)?;
                let code =
                    if request["op"] == "enqueue" && count.fetch_add(1, Ordering::Relaxed) == 0 {
                        "stale_session"
                    } else {
                        "ok"
                    };
                send(
                    &mut stream,
                    &json!({"code":code,"state":{"execution":"target","epoch":2}}),
                )?;
            }
            Ok(())
        });
        Ok(Self {
            stop,
            attempts,
            thread: Some(thread),
        })
    }
}
impl Drop for Target {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
struct OwnedNativePid(i32);
pub(super) fn scars(binary: &Path) -> Result<()> {
    let fixture = Fixture::new()?;
    let target_path = fixture.root.path().join("target.sock");
    let target = Target::start(&target_path)?;
    let mut daemon = Daemon::start(&fixture, binary, "scars", &[])?;
    daemon.request(json!({"op":"hook.add","hook":{"id":"retry","events":["goal_step"],"target_socket":target_path,"target_execution":"target","once":true}}))?;
    daemon.request(json!({"op":"hook.add","hook":{"id":"failed","events":["goal_step"],"target_socket":fixture.root.path().join("missing.sock"),"target_execution":"missing","once":true}}))?;
    daemon.request(json!({"op":"reminder.add","reminder":{"id":"repeat","prompt":"event reminder","trigger_event":"goal_step","enabled":true,"once":false}}))?;
    goal(&daemon, 4)?;
    daemon.request(json!({"op":"goal.advance"}))?;
    eventually(Duration::from_secs(12), || {
        let started = Instant::now();
        let s = daemon.status()?;
        ensure!(
            started.elapsed() < Duration::from_millis(500),
            "WakeHook backoff stalled status"
        );
        ensure!(
            contains_id(&s, "wake_hooks", "failed"),
            "failed once hook removed before confirmed delivery"
        );
        Ok(target.attempts.load(Ordering::Relaxed) >= 2 && !contains_id(&s, "wake_hooks", "retry"))
    })?;
    eventually(Duration::from_secs(12), || {
        let s = daemon.status()?;
        Ok(s["state"]["wake_hooks"].as_array().is_some_and(|hooks| {
            hooks.iter().any(|h| {
                h["id"] == "failed"
                    && h["last_delivery_error"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty())
            })
        }))
    })?;
    daemon.request(json!({"op":"goal.advance"}))?;
    eventually(SHORT, || {
        let s = daemon.status()?;
        Ok(s["state"]["reminders"].as_array().is_some_and(|a| {
            a.iter()
                .any(|r| r["id"] == "repeat" && r["fired_count"].as_i64().is_some_and(|n| n >= 2))
        }))
    })?;
    daemon.request(json!({"op":"goal.set","goal":{"objective":"slow check","check_cmd":"/bin/sleep 2; /usr/bin/false","grace_ms":1,"max_nudges":10}}))?;
    for _ in 0..10 {
        let start = Instant::now();
        daemon.request(json!({"op":"goal.status"}))?;
        ensure!(
            start.elapsed() < Duration::from_millis(500),
            "read-only goal.status executed CheckCmd synchronously"
        );
    }
    daemon.stop()?;
    let pid_file = fixture.root.path().join("pty.pid");
    let script = fixture.script(
        "native-child",
        &format!("echo $$ > {}; exec /bin/cat", quote(&pid_file)),
    )?;
    let mut native = Daemon::start(
        &fixture,
        binary,
        "native",
        &[
            "--mode=interactive",
            "--interactive-backend=native",
            "--cmd",
            &path(&script),
        ],
    )?;
    eventually(SHORT, || Ok(pid_file.exists()))?;
    let pid = OwnedNativePid(fs::read_to_string(&pid_file)?.trim().parse()?);
    ensure!(
        pid.0 > 1 && kill(Pid::from_raw(pid.0), None).is_ok(),
        "native PTY child not alive"
    );
    native.stop()?;
    eventually(SHORT, || Ok(kill(Pid::from_raw(pid.0), None).is_err()))?;
    Ok(())
}

pub(super) fn interop(rust: &Path, go: &Path) -> Result<()> {
    crate::harness::distinct_binaries(Some(go), Some(rust))?;
    for (server, client, label) in [(go, rust, "go-rust"), (rust, go, "rust-go")] {
        let fixture = Fixture::new()?;
        let mut daemon = Daemon::start(&fixture, server, label, &[])?;
        let status = fixture.cli(client, label, &["status"])?;
        ensure!(status["state"]["execution"] == label, "cross-engine status");
        fixture.cli(
            client,
            label,
            &["enqueue", "--id=interop", "--prompt=<>& interop"],
        )?;
        applied(&daemon, 1)?;
        let state: Response = serde_json::from_value(daemon.status()?)?;
        let record = state
            .state
            .records
            .first()
            .context("enqueue missing record")?;
        ensure!(
            record.digest
                == sanctuary_wire::digest_notice_mode(
                    &state.state.notice_mode,
                    &record.notice,
                    &state.state.selection
                ),
            "live Go/Rust digest mismatch"
        );
        fixture.cli(
            client,
            label,
            &[
                "goal",
                "set",
                "--objective=interop goal",
                "--step=one",
                "--step=two",
                "--grace-ms=600000",
            ],
        )?;
        let goal = fixture.cli(client, label, &["goal", "status"])?;
        ensure!(
            goal["state"]["goal"]["state"] == "active",
            "cross-engine goal status"
        );
        let goal = fixture.cli(client, label, &["goal", "advance"])?;
        ensure!(
            goal["state"]["goal"]["current_index"] == 1,
            "cross-engine goal advance"
        );
        fixture.cli(
            client,
            label,
            &[
                "hooks",
                "add",
                "--id=interop-hook",
                "--command=/usr/bin/true",
                "--on=goal_completed",
            ],
        )?;
        let hooks = fixture.cli(client, label, &["hooks", "list"])?;
        ensure!(
            hooks
                .as_array()
                .is_some_and(|a| a.iter().any(|h| h["id"] == "interop-hook")),
            "cross-engine hook list"
        );
        fixture.cli(
            client,
            label,
            &[
                "reminders",
                "add",
                "--id=interop-reminder",
                "--prompt=remember",
                "--on=goal_completed",
            ],
        )?;
        let reminders = fixture.cli(client, label, &["reminders", "list"])?;
        ensure!(
            reminders["reminders"]
                .as_array()
                .is_some_and(|a| a.iter().any(|r| r["id"] == "interop-reminder")),
            "cross-engine reminders"
        );
        fixture.cli(client, label, &["freeze", "--reason=interop"])?;
        ensure!(
            daemon.status()?["state"]["frozen"] == true,
            "cross-engine freeze"
        );
        fixture.cli(client, label, &["unfreeze"])?;
        ensure!(
            daemon.status()?["state"]["frozen"] != true,
            "cross-engine unfreeze"
        );
        fixture.cli(client, label, &["stop"])?;
        if let Some(child) = &mut daemon.child {
            wait_child(&mut child.0, SHORT)?;
        }
        let mut interactive = interactive(&fixture, server, "cross-wait")?;
        thread::scope(|scope| -> Result<()> {
            let waiter =
                scope.spawn(|| fixture.cli(client, "cross-wait", &["wait", "--timeout=3s"]));
            eventually(SHORT, || {
                Ok(interactive.status()?["state"]["wait_subscribers"]
                    .as_i64()
                    .unwrap_or(0)
                    > 0)
            })?;
            interactive.enqueue("cross-notice", true)?;
            let delivery = waiter
                .join()
                .map_err(|_| anyhow::anyhow!("wait CLI worker failed"))??;
            ensure!(
                delivery["code"] == "ok" && delivery["count"].as_u64().is_some_and(|n| n > 0),
                "cross-engine wait ACK"
            );
            eventually(SHORT, || {
                Ok(!pending(&interactive.status()?, "cross-notice"))
            })?;
            Ok(())
        })?;
        if server == rust {
            interactive.stop()?;
        } else {
            // Go's legacy native PTY stop RPC returns ok without reaping the
            // PTY child (the scar fixed by HS-RSHELL-007); verify ok and reap.
            let stopped = interactive.request(json!({"op":"stop"}))?;
            ensure!(stopped["code"] == "ok", "go native stop returned {stopped}");
            interactive.crash();
        }
    }
    // 1) Go writes state.json -> crash -> Rust reclaims stale sockets & dead
    // runner, verifies Go digests, bumps epoch, preserves state, and applies #2.
    {
        let fixture = Fixture::new()?;
        let mut first = Daemon::start(&fixture, go, "handoff", &[])?;
        first.enqueue("handoff-notice", false)?;
        applied(&first, 1)?;
        add_retained(&first)?;
        let before = first.status()?;
        first.crash();
        let persisted = sanctuary_store::SessionStore::open(&first.state)?;
        let state = persisted.read()?.context("handoff state missing")?;
        ensure!(
            state.epoch == before["state"]["epoch"].as_u64().context("epoch missing")?,
            "disk epoch mismatch"
        );
        drop(persisted);
        let mut second = Daemon::start(&fixture, rust, "handoff", &[])?;
        continuity(&before, &second.status()?)?;
        second.enqueue("post-handoff", false)?;
        applied(&second, 2)?;
        second.stop()?;
    }
    // 2) Rust writes state.json -> Go `list` & `doctor --json` decode Rust's
    // state.json with zero corrupt_state_json findings and matching fields.
    // (Go `start` cannot reclaim a dead runner_instance or stale socket.)
    {
        let fixture = Fixture::new()?;
        let mut first = Daemon::start(&fixture, rust, "handoff", &[])?;
        first.enqueue("handoff-notice", false)?;
        applied(&first, 1)?;
        add_retained(&first)?;
        let before = first.status()?;
        first.crash();
        for name in ["host.sock", "runner.sock"] {
            let _ = fs::remove_file(first.state.join(name));
        }
        let listed = fixture
            .execute(
                go,
                &["list".into(), "--home".into(), path(&fixture.home)],
                SHORT,
            )?
            .json()?;
        let summary = listed
            .as_array()
            .and_then(|a| a.iter().find(|s| s["execution"] == "handoff"))
            .context("Go list omitted Rust handoff session")?;
        ensure!(
            summary["epoch"] == before["state"]["epoch"]
                && summary["fence"] == "open"
                && summary["input_state"] == "idle"
                && summary["goal_status"] == "active",
            "Go list disagreed with Rust state.json: {summary}"
        );
        let doc = fixture.execute(
            go,
            &[
                "doctor".into(),
                "--home".into(),
                path(&fixture.home),
                "--execution=handoff".into(),
                "--check-clis=false".into(),
                "--json".into(),
            ],
            SHORT,
        )?;
        let report: Value =
            serde_json::from_slice(&doc.stdout).context("Go doctor stdout is not JSON")?;
        let corrupt = report["findings"]
            .as_array()
            .is_some_and(|a| a.iter().any(|f| f["code"] == "corrupt_state_json"));
        ensure!(
            !corrupt,
            "Go doctor reported corrupt_state_json on Rust state.json: {report}"
        );
    }
    Ok(())
}
