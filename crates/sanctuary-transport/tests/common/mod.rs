//! Shared helpers for `/tmp`-isolated transport integration tests. Every
//! session home is a fresh `tempfile` directory under `/tmp`; no test touches
//! a live operator home.
#![allow(dead_code)]

use sanctuary_transport::{ControlClient, HostConfig, TransportError, run_host};
use sanctuary_wire::{Notice, Request, Response, State};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio::task::JoinHandle;

pub type TestResult = Result<(), Box<dyn std::error::Error>>;
pub type Res<T> = Result<T, Box<dyn std::error::Error>>;

pub fn tmp_home() -> Res<tempfile::TempDir> {
    Ok(tempfile::Builder::new()
        .prefix("sanctuary-test-")
        .tempdir_in("/tmp")?)
}

pub fn cfg(home: &Path, execution: &str) -> Res<HostConfig> {
    let mut cfg = HostConfig::for_session(home, execution)?;
    cfg.poll_interval = Duration::from_millis(100);
    cfg.io_timeout = Duration::from_secs(3);
    Ok(cfg)
}

pub struct Running {
    pub cfg: HostConfig,
    pub handle: JoinHandle<Result<(), TransportError>>,
}

pub fn client(cfg: &HostConfig) -> ControlClient {
    ControlClient::unix(&cfg.host_socket, Duration::from_secs(5))
}

pub async fn status(cfg: &HostConfig) -> Res<Response> {
    let req = Request {
        op: "status".to_owned(),
        ..Request::default()
    };
    Ok(client(cfg).request(&req).await?)
}

/// Starts `run_host` in-process and waits for a healthy `status`.
pub async fn start(cfg: HostConfig) -> Res<Running> {
    let handle = tokio::spawn(run_host(cfg.clone()));
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if handle.is_finished() {
            return match handle.await? {
                Ok(()) => Err("host exited before becoming ready".into()),
                Err(e) => Err(Box::new(e)),
            };
        }
        if let Ok(resp) = status(&cfg).await
            && resp.code == "ok"
        {
            return Ok(Running { cfg, handle });
        }
        if Instant::now() > deadline {
            return Err("host never became ready".into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Sends `op` with the live execution/epoch, letting `edit` fill the request.
pub async fn call(cfg: &HostConfig, op: &str, edit: impl FnOnce(&mut Request)) -> Res<Response> {
    let st = status(cfg).await?.state;
    let mut req = Request {
        op: op.to_owned(),
        execution: st.execution,
        epoch: st.epoch,
        ..Request::default()
    };
    edit(&mut req);
    Ok(client(cfg).request(&req).await?)
}

pub fn notice(id: &str, prompt: &str) -> Notice {
    Notice {
        id: id.to_owned(),
        reference: id.to_owned(),
        prompt: prompt.to_owned(),
        ..Notice::default()
    }
}

pub async fn enqueue(cfg: &HostConfig, id: &str, prompt: &str) -> Res<Response> {
    let n = notice(id, prompt);
    call(cfg, "enqueue", |r| r.notice = n).await
}

/// Polls `status` until `pred` holds or `timeout` elapses.
pub async fn wait_state(cfg: &HostConfig, timeout: Duration, pred: impl Fn(&State) -> bool) -> Res<State> {
    let deadline = Instant::now() + timeout;
    loop {
        let st = status(cfg).await?.state;
        if pred(&st) {
            return Ok(st);
        }
        if Instant::now() > deadline {
            return Err(format!("condition not reached; last state: {}", sanctuary_wire::to_go_json(&st)?).into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Polls until `status` answers `ok` (tolerating a socket not yet bound).
pub async fn wait_ready(cfg: &HostConfig, timeout: Duration) -> TestResult {
    let deadline = Instant::now() + timeout;
    loop {
        if matches!(status(cfg).await, Ok(ref r) if r.code == "ok") {
            return Ok(());
        }
        if Instant::now() > deadline {
            return Err("host never became ready".into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// `stop` and wait for `run_host` to return.
pub async fn stop(running: Running) -> Res<Response> {
    let resp = call(&running.cfg, "stop", |_| {}).await?;
    tokio::time::timeout(Duration::from_secs(10), running.handle).await???;
    Ok(resp)
}

pub fn fixture_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_sanctuary-transport-fixture"))
}

pub fn write_fixture(dir: &Path, value: &serde_json::Value) -> Res<PathBuf> {
    let path = dir.join(format!("fixture-{}.json", std::process::id()));
    std::fs::write(&path, serde_json::to_vec(value)?)?;
    Ok(path)
}
