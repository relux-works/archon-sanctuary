//! Real subprocess fixtures. Every command gets an empty, isolated environment,
//! an explicit home/socket/state/workspace, and a bounded deadline. Only child
//! processes created by these fixtures are signalled during cleanup.
use anyhow::{Context, Result, bail, ensure};
use nix::{
    sys::signal::{Signal, kill, killpg},
    unistd::Pid,
};
use sanctuary_wire::{MAX_FRAME_BYTES, Response};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{OpenOptionsExt, PermissionsExt},
        net::UnixStream,
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};
mod bench;
mod tls;
mod vectors;
pub use bench::benchmark;
const SHORT: Duration = Duration::from_secs(3);
const START: Duration = Duration::from_secs(8);

pub struct Fixture {
    pub root: tempfile::TempDir,
    pub home: PathBuf,
}
impl Fixture {
    pub fn new() -> Result<Self> {
        let root = crate::shell::temporary()?;
        let home = root.path().join("h");
        fs::create_dir(&home)?;
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700))?;
        Ok(Self { root, home })
    }
    pub fn command(&self, binary: &Path) -> Command {
        let mut c = Command::new(binary);
        c.env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("HOME", self.root.path())
            .env("TMPDIR", "/tmp")
            .env("HALIGWARD_SANCTUARY_HOME", &self.home)
            .env("ARCHON_SANCTUARY_HOME", &self.home)
            .env("CURATOR_SESSION_HOST_HOME", &self.home)
            .env("HALIGWARD_CONFIG", self.root.path().join("machine.json"))
            .current_dir(self.root.path())
            .stdin(Stdio::null())
            .process_group(0);
        c
    }
    pub fn paths(&self, execution: &str) -> (PathBuf, PathBuf) {
        let state = self.home.join("sessions").join(execution);
        let socket = state.join("host.sock");
        (state, socket)
    }
    pub fn plan(&self, binary: &Path, execution: &str) -> Result<PathBuf> {
        let path = self.root.path().join(format!("{execution}-plan.json"));
        write_private(
            &path,
            &serde_json::to_vec(
                &json!({"binary":binary,"args":["__nop-runner"],"cwd":self.root.path(),"env":[]}),
            )?,
        )?;
        Ok(path)
    }
    pub fn host_args(&self, binary: &Path, execution: &str, extra: &[&str]) -> Result<Vec<String>> {
        let (state, socket) = self.paths(execution);
        // Go `start` requires an existing 0700 session directory when explicit
        // --socket/--runner/--state flags are all supplied.
        let sessions = self.home.join("sessions");
        if !sessions.exists() {
            fs::create_dir(&sessions)?;
            fs::set_permissions(&sessions, fs::Permissions::from_mode(0o700))?;
        }
        if !state.exists() {
            fs::create_dir(&state)?;
            fs::set_permissions(&state, fs::Permissions::from_mode(0o700))?;
        }
        let plan = self.plan(binary, execution)?;
        let mut args = vec![
            "start".into(),
            "--home".into(),
            path(&self.home),
            "--execution".into(),
            execution.into(),
            "--socket".into(),
            path(&socket),
            "--runner".into(),
            path(&state.join("runner.sock")),
            "--state".into(),
            path(&state),
            "--workspace".into(),
            path(self.root.path()),
            "--adapter=json-fixture".into(),
            "--input-state=idle".into(),
            "--auto-supervisor-hook=false".into(),
            "--poll-interval=10ms".into(),
            "--plan".into(),
            path(&plan),
        ];
        args.extend(extra.iter().map(|s| s.to_string()));
        Ok(args)
    }
    pub fn execute(&self, binary: &Path, args: &[String], timeout: Duration) -> Result<Output> {
        let mut command = self.command(binary);
        command.args(args);
        self.execute_command(command, timeout)
    }
    pub fn execute_command(&self, mut command: Command, timeout: Duration) -> Result<Output> {
        let stdout = tempfile::NamedTempFile::new_in(self.root.path())?;
        let stderr = tempfile::NamedTempFile::new_in(self.root.path())?;
        command.stdout(stdout.reopen()?).stderr(stderr.reopen()?);
        let mut child = OwnedChild(command.spawn()?);
        let status = wait_child(&mut child.0, timeout)?;
        let mut out = Vec::new();
        stdout.reopen()?.take(1_048_577).read_to_end(&mut out)?;
        let mut err = Vec::new();
        stderr.reopen()?.take(1_048_577).read_to_end(&mut err)?;
        ensure!(
            out.len() <= 1_048_576 && err.len() <= 1_048_576,
            "fixture command output exceeded 1 MiB"
        );
        Ok(Output {
            status,
            stdout: out,
            stderr: err,
        })
    }
    pub fn cli(&self, binary: &Path, execution: &str, args: &[&str]) -> Result<Value> {
        let (_, socket) = self.paths(execution);
        let mut args = args.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        args.extend([
            "--home".into(),
            path(&self.home),
            "--execution".into(),
            execution.into(),
            "--socket".into(),
            path(&socket),
        ]);
        let output = self.execute(binary, &args, Duration::from_secs(10))?;
        output.json()
    }
    pub fn script(&self, name: &str, body: &str) -> Result<PathBuf> {
        let p = self.root.path().join(name);
        write_private(&p, format!("#!/bin/sh\nset -eu\n{body}\n").as_bytes())?;
        fs::set_permissions(&p, fs::Permissions::from_mode(0o700))?;
        Ok(p)
    }
}
pub fn path(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}
fn write_private(p: &Path, bytes: &[u8]) -> Result<()> {
    let mut f = fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(p)?;
    f.write_all(bytes)?;
    Ok(())
}
pub struct Output {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}
impl Output {
    pub fn json(&self) -> Result<Value> {
        ensure!(
            self.status.success(),
            "CLI exit {}: {} {}",
            self.status,
            String::from_utf8_lossy(&self.stderr),
            String::from_utf8_lossy(&self.stdout)
        );
        let v: Value = serde_json::from_slice(&self.stdout).context("CLI stdout is not JSON")?;
        if let Some(code) = v.get("code").and_then(Value::as_str) {
            ensure!(code == "ok", "CLI returned {v}");
        }
        Ok(v)
    }
}
struct OwnedChild(Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        // Never signal a reaped PID: it could have been reused. A running or
        // unreaped child still reserves its PID and fixture process group.
        if matches!(self.0.try_wait(), Ok(None)) {
            if let Ok(pid) = i32::try_from(self.0.id()) {
                let _ = killpg(Pid::from_raw(pid), Signal::SIGKILL);
            }
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}
fn wait_child(child: &mut Child, timeout: Duration) -> Result<ExitStatus> {
    let until = Instant::now() + timeout;
    loop {
        if let Some(s) = child.try_wait()? {
            return Ok(s);
        }
        ensure!(Instant::now() < until, "subprocess deadline exceeded");
        thread::sleep(Duration::from_micros(200));
    }
}
pub struct Daemon<'a> {
    pub fixture: &'a Fixture,
    pub execution: String,
    pub socket: PathBuf,
    pub state: PathBuf,
    child: Option<OwnedChild>,
    detached: Option<i32>,
}
impl<'a> Daemon<'a> {
    pub fn start(
        fixture: &'a Fixture,
        binary: &Path,
        execution: &str,
        extra: &[&str],
    ) -> Result<Self> {
        let args = fixture.host_args(binary, execution, extra)?;
        let log = fixture.root.path().join(format!("{execution}-host.log"));
        let log = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(log)?;
        let mut command = fixture.command(binary);
        command.args(args).stdout(log.try_clone()?).stderr(log);
        let child = OwnedChild(command.spawn()?);
        let (state, socket) = fixture.paths(execution);
        let mut daemon = Self {
            fixture,
            execution: execution.into(),
            socket,
            state,
            child: Some(child),
            detached: None,
        };
        let ready = eventually(START, || {
            if let Some(child) = &mut daemon.child {
                ensure!(
                    child.0.try_wait()?.is_none(),
                    "daemon exited before readiness"
                );
            }
            match daemon.status() {
                Ok(s) => Ok(s["code"] == "ok"),
                Err(_) => Ok(false),
            }
        });
        ready.with_context(|| {
            format!(
                "{} startup: {}",
                binary.display(),
                fs::read_to_string(fixture.root.path().join(format!("{execution}-host.log")))
                    .unwrap_or_default()
            )
        })?;
        Ok(daemon)
    }
    fn from_receipt(fixture: &'a Fixture, execution: &str, receipt: &Value) -> Result<Self> {
        let pid = i32::try_from(
            receipt["host_pid"]
                .as_u64()
                .context("detach receipt lacks host_pid")?,
        )?;
        ensure!(pid > 1, "invalid owned host PID");
        let (state, socket) = fixture.paths(execution);
        ensure!(
            receipt["socket"].as_str() == Some(path(&socket).as_str()),
            "detach receipt wrong socket"
        );
        let daemon = Self {
            fixture,
            execution: execution.into(),
            socket,
            state,
            child: None,
            detached: Some(pid),
        };
        ensure!(
            daemon.status()?["state"]["execution"] == execution,
            "detached host is not live"
        );
        Ok(daemon)
    }
    pub fn status(&self) -> Result<Value> {
        rpc(&self.socket, &json!({"op":"status"}))
    }
    pub fn request(&self, mut request: Value) -> Result<Value> {
        if request.get("epoch").is_none() {
            let status = self.status()?;
            request["execution"] = status["state"]["execution"].clone();
            request["epoch"] = status["state"]["epoch"].clone();
        }
        let response = rpc(&self.socket, &request)?;
        ensure!(
            response["code"] == "ok",
            "request {request} returned {response}"
        );
        Ok(response)
    }
    pub fn enqueue(&self, id: &str, urgent: bool) -> Result<Value> {
        self.request(json!({"op":"enqueue","notice":{"id":id,"prompt":format!("notice {id}"),"urgent":urgent}}))
    }
    pub fn stop(&mut self) -> Result<()> {
        self.request(json!({"op":"stop"}))?;
        if let Some(child) = &mut self.child {
            ensure!(
                wait_child(&mut child.0, SHORT)?.success(),
                "host exited unsuccessfully on stop"
            );
        } else {
            eventually(SHORT, || Ok(UnixStream::connect(&self.socket).is_err()))?;
        }
        Ok(())
    }
    pub fn crash(&mut self) {
        self.child.take();
        if let Some(pid) = self.detached.take() {
            let _ = killpg(Pid::from_raw(pid), Signal::SIGKILL);
        }
    }
}
impl Drop for Daemon<'_> {
    fn drop(&mut self) {
        let stopped = self.request(json!({"op":"stop"})).is_ok();
        if let Some(pid) = self.detached.take() {
            if stopped {
                let _ = eventually(SHORT, || Ok(UnixStream::connect(&self.socket).is_err()));
            }
            // A detached PID cannot be reaped here. Confirm the fixture's
            // private state path in argv before signalling that owned group.
            if let Ok(out) = self.fixture.execute(
                Path::new("/bin/ps"),
                &["-o".into(), "command=".into(), "-p".into(), pid.to_string()],
                SHORT,
            ) && out.status.success()
                && String::from_utf8_lossy(&out.stdout).contains(&path(&self.state))
            {
                let _ = killpg(Pid::from_raw(pid), Signal::SIGKILL);
            }
        }
        // Graceful stop closes PTYs in their own sessions. OwnedChild is the
        // final fallback for this fixture's still-running host/runner group.
    }
}
pub fn eventually(timeout: Duration, mut predicate: impl FnMut() -> Result<bool>) -> Result<()> {
    let until = Instant::now() + timeout;
    loop {
        if predicate()? {
            return Ok(());
        }
        ensure!(
            Instant::now() < until,
            "condition did not hold within {timeout:?}"
        );
        thread::sleep(Duration::from_millis(20));
    }
}
fn connect(socket: &Path) -> Result<UnixStream> {
    let stream = UnixStream::connect(socket)?;
    stream.set_read_timeout(Some(SHORT))?;
    stream.set_write_timeout(Some(SHORT))?;
    Ok(stream)
}
fn send(stream: &mut impl Write, value: &Value) -> Result<()> {
    serde_json::to_writer(&mut *stream, value)?;
    stream.write_all(b"\n")?;
    stream.flush()?;
    Ok(())
}
fn read_frame(reader: &mut impl BufRead) -> Result<Value> {
    let mut raw = Vec::new();
    reader
        .take(MAX_FRAME_BYTES as u64 + 1)
        .read_until(b'\n', &mut raw)?;
    ensure!(
        raw.len() <= MAX_FRAME_BYTES && raw.last() == Some(&b'\n'),
        "invalid/truncated response frame ({} bytes)",
        raw.len()
    );
    // Decode against the pinned additive-compatible public response schema.
    let value: Value = serde_json::from_slice(&raw)?;
    let _: Response = serde_json::from_value(value.clone())?;
    Ok(value)
}
pub fn rpc(socket: &Path, value: &Value) -> Result<Value> {
    let mut stream = connect(socket)?;
    send(&mut stream, value)?;
    read_frame(&mut BufReader::new(stream))
}
fn raw_rpc(socket: &Path, bytes: &[u8]) -> Result<Value> {
    let mut stream = connect(socket)?;
    // A server may reject oversized input before accepting all remaining bytes.
    let write = stream.write_all(bytes);
    let response = read_frame(&mut BufReader::new(stream));
    match response {
        Ok(response) => Ok(response),
        Err(e) => {
            write?;
            Err(e)
        }
    }
}
fn open_wait(d: &Daemon<'_>) -> Result<BufReader<UnixStream>> {
    let mut stream = connect(&d.socket)?;
    send(
        &mut stream,
        &json!({"op":"wait","execution":d.execution,"wait_timeout_ms":3000}),
    )?;
    Ok(BufReader::new(stream))
}
fn ack(reader: &mut BufReader<UnixStream>, response: &Value) -> Result<()> {
    let id = response["wait_delivery"]["delivery_id"]
        .as_str()
        .context("missing delivery_id")?;
    send(reader.get_mut(), &json!({"delivery_id":id}))
}
fn pending(s: &Value, id: &str) -> bool {
    s["state"]["pending_interactive"]
        .as_array()
        .is_some_and(|a| a.iter().any(|v| v["id"] == id))
}
fn contains_id(value: &Value, field: &str, id: &str) -> bool {
    value["state"][field]
        .as_array()
        .is_some_and(|a| a.iter().any(|v| v["id"] == id))
}

pub fn run_vector(id: &str, rust: Option<&Path>, go: Option<&Path>) -> Result<()> {
    let rust = rust.context("--rust-bin required")?;
    match id {
        "SHELL-V03" => vectors::strict_uds(rust),
        "SHELL-V04" => vectors::wait_ack(rust),
        "SHELL-V05" => tls::mtls(rust),
        "SHELL-V06" => vectors::detach(rust),
        "SHELL-V07" => vectors::reclaim(rust),
        "SHELL-V08" => vectors::soak(rust),
        "SHELL-V09" => vectors::scars(rust),
        "SHELL-V10" => vectors::interop(rust, go.context("--go-bin required")?),
        _ => bail!("unknown live vector {id}"),
    }
}
