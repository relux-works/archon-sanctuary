//! Test-only fixture binary (never shipped): the internal nop runner, a host
//! launched from a JSON fixture config, nested detach and early-exit probes.

use sanctuary_transport::{
    DetachConfig, HostConfig, prepare_detached_child_process, run_host, run_nop_runner,
    spawn_detached,
};
use sanctuary_wire::{WireAccessMode, WireInputState, WireInteractiveBackend, WireMode};
use serde::Deserialize;
use std::{path::PathBuf, process::ExitCode, time::Duration};

#[derive(Deserialize, Default)]
#[serde(default)]
struct Fixture {
    execution: String,
    home: PathBuf,
    mode: String,
    backend: String,
    cmd: Option<String>,
    access: String,
    tls_listen: Option<String>,
    input_state: Option<String>,
    fresh: bool,
    env_probe: Option<PathBuf>,
}

fn config(path: &str) -> Result<HostConfig, String> {
    let raw = std::fs::read(path).map_err(|e| e.to_string())?;
    let fx: Fixture = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
    let mut cfg = HostConfig::for_session(&fx.home, &fx.execution).map_err(|e| e.to_string())?;
    if fx.mode == "interactive" {
        cfg.mode = WireMode::Interactive;
    }
    if fx.backend == "tmux" {
        cfg.interactive_backend = WireInteractiveBackend::Tmux;
    }
    cfg.access_mode = match fx.access.as_str() {
        "locked" => WireAccessMode::Locked,
        "remote" => WireAccessMode::Remote,
        _ => WireAccessMode::Local,
    };
    cfg.cmd = fx.cmd;
    cfg.tls_listen = fx.tls_listen;
    cfg.fresh = fx.fresh;
    cfg.input_state = fx.input_state.and_then(|s| s.parse::<WireInputState>().ok());
    if let Some(probe) = fx.env_probe {
        let detached = |k: &str| std::env::var(k).unwrap_or_else(|_| "<unset>".to_owned());
        let sid = nix::unistd::getsid(None).ok();
        let leader = sid == Some(nix::unistd::getpid());
        let text = format!(
            "HALIGWARD_SANCTUARY_DETACHED={}\nARCHON_SANCTUARY_DETACHED={}\nsession_leader={leader}\n",
            detached("HALIGWARD_SANCTUARY_DETACHED"),
            detached("ARCHON_SANCTUARY_DETACHED"),
        );
        std::fs::write(probe, text).map_err(|e| e.to_string())?;
    }
    Ok(cfg)
}

fn runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())
}

fn run(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("__nop-runner") => run_nop_runner().map_err(|e| e.to_string()),
        Some("host") => {
            if args.iter().any(|a| a == "--detached-child") {
                prepare_detached_child_process().map_err(|e| e.to_string())?;
            }
            let path = args.get(1).ok_or("missing config")?;
            let cfg = config(path)?;
            runtime()?
                .block_on(run_host(cfg))
                .map_err(|e| format!("{}: {e}", e.code()))
        }
        Some("exit-early") => {
            eprintln!("boom: fixture refused to start");
            Err("exit-early".to_owned())
        }
        Some("detach") => {
            // Nested `--detach` from inside an already-detached environment.
            let path = args.get(1).ok_or("missing config")?;
            let cfg = config(path)?;
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let detach = DetachConfig {
                exe,
                args: vec!["host".to_owned(), path.clone(), "--detached-child".to_owned()],
                socket_path: cfg.host_socket.clone(),
                log_path: cfg.state_dir.with_extension("log"),
                stdin_plan: None,
                ready_timeout: Duration::from_secs(10),
                extra_env: Vec::new(),
            };
            let receipt = runtime()?
                .block_on(spawn_detached(detach))
                .map_err(|e| format!("{}: {e}", e.code()))?;
            println!("{}", receipt.host_pid);
            Ok(())
        }
        _ => Err("usage: sanctuary-transport-fixture __nop-runner|host|exit-early|detach".to_owned()),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(3)
        }
    }
}
