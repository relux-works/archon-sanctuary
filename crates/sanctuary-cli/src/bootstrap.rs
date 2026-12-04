//! Safe exec-time environment changes. Rust 2024 makes process-global env
//! mutation unsafe; a re-exec with Command.env_remove/env keeps it safe even
//! when linked into a multithreaded application.
use crate::{CliError, Result, commands::provider, first_env, host};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{io::Read, os::unix::process::CommandExt, path::PathBuf, process::Command};
const BRIDGE: &str = "sanctuary-provider-bridge";
#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct Context {
    executable: String,
    prefix: Vec<String>,
    env: std::collections::BTreeMap<String, String>,
    native_release: String,
    permission_policy: String,
}

pub fn bootstrap(args: &[String]) -> Result<()> {
    if args.first().is_some_and(|s| s == "driver")
        && let Some(invoked) = std::env::args_os().next().map(PathBuf::from)
        && invoked.file_name().is_some_and(|name| name == BRIDGE)
    {
        let raw = std::fs::read(invoked.with_file_name("context.json"))?;
        let context: Context = serde_json::from_slice(&raw)
            .map_err(|_| CliError::runtime("runtime_provider_invalid_context"))?;
        let args = driver_args(args, &context.native_release, &context.permission_policy)?;
        let error = Command::new(&context.executable)
            .args(context.prefix)
            .args(args)
            .envs(context.env)
            .exec();
        return Err(CliError::runtime(format!(
            "runtime_provider_unavailable: {error}"
        )));
    }
    if !args.first().is_some_and(|s| s == "start" || s == "serve") {
        return Ok(());
    }
    let f = host::flags(&args[1..])?;
    let scrub = f.boolean("__detached-child", false)
        && [
            "HALIGWARD_SANCTUARY_DETACHED",
            "ARCHON_SANCTUARY_DETACHED",
            "CURATOR_SANCTUARY_DETACHED",
        ]
        .iter()
        .any(|key| std::env::var_os(key).is_some());
    if !scrub {
        return Ok(());
    }
    let mut command = Command::new(std::env::current_exe()?);
    command.args(args);
    for key in [
        "HALIGWARD_SANCTUARY_DETACHED",
        "ARCHON_SANCTUARY_DETACHED",
        "CURATOR_SANCTUARY_DETACHED",
    ] {
        command.env_remove(key);
    }
    Err(command.exec().into())
}
pub(crate) fn provider_bridge(f: &crate::args::Flags) -> Result<(tempfile::TempDir, String)> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, symlink};
    let (executable, prefix, env) = resolve_provider(provider(f))?;
    let context = Context {
        executable,
        prefix,
        env,
        native_release: f.string("native-release"),
        permission_policy: f.string("codex-policy"),
    };
    let dir = tempfile::Builder::new()
        .prefix("sanctuary-provider-")
        .tempdir()?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dir.path().join("context.json"))?;
    file.write_all(&serde_json::to_vec(&context)?)?;
    let bridge = dir.path().join(BRIDGE);
    symlink(std::env::current_exe()?, &bridge)?;
    Ok((dir, bridge.to_string_lossy().into_owned()))
}
fn resolve_provider(
    override_path: Option<String>,
) -> Result<(
    String,
    Vec<String>,
    std::collections::BTreeMap<String, String>,
)> {
    if let Some(path) = override_path {
        return Ok((path, Vec::new(), Default::default()));
    }
    let explicit = first_env(&["HALIGWARD_CONFIG", "ARCHON_CONFIG", "CURATOR_CONFIG"]);
    let brand_home = first_env(&["HALIGWARD_HOME", "ARCHON_HOME", "CURATOR_HOME"]);
    let path = if !explicit.is_empty() {
        PathBuf::from(explicit)
    } else if !brand_home.is_empty() {
        PathBuf::from(brand_home).join("config.json")
    } else {
        let home = first_env(&["HOME"]);
        if home.is_empty() {
            return Err(CliError::runtime("runtime_provider_home_required"));
        }
        let home = PathBuf::from(home);
        [".haligward", ".archon", ".curator"]
            .iter()
            .map(|p| home.join(p).join("config.json"))
            .find(|p| p.exists())
            .unwrap_or_else(|| home.join(".haligward/config.json"))
    };
    let raw = match std::fs::File::open(path) {
        Ok(file) => {
            let mut raw = Vec::new();
            file.take(MAX as u64 + 1).read_to_end(&mut raw)?;
            if raw.len() > MAX {
                return Err(CliError::runtime("runtime_provider_invalid_config"));
            }
            raw
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(("haligward-pantheon".into(), Vec::new(), Default::default()));
        }
        Err(e) => return Err(e.into()),
    };
    let doc: Value = serde_json::from_slice(&raw)?;
    let cfg = &doc["providers"]["runtime_provider"];
    if cfg["enabled"] == false {
        return Err(CliError::runtime("runtime_provider_unavailable: disabled"));
    }
    let executable = cfg["executable"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("haligward-pantheon")
        .to_owned();
    let prefix = if cfg["args"].is_null() {
        Vec::new()
    } else {
        serde_json::from_value(cfg["args"].clone())?
    };
    let env = if cfg["env"].is_null() {
        Default::default()
    } else {
        serde_json::from_value(cfg["env"].clone())?
    };
    Ok((executable, prefix, env))
}
const MAX: usize = sanctuary_wire::MAX_RUNTIME_PROVIDER_RESPONSE;
// Bridge the two Go driver fields absent from pinned HostConfig, without
// changing its public API or using shell interpolation. Transport retains
// ownership of timeouts and the <=256 KiB response bound after this exec.
pub(crate) fn driver_args(args: &[String], release: &str, policy: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--config" || arg == "-config" {
            let raw = iter
                .next()
                .ok_or_else(|| CliError::runtime("runtime_provider_invalid_config"))?;
            let mut cfg: Value = serde_json::from_str(raw)?;
            if !cfg.is_object() {
                return Err(CliError::runtime("runtime_provider_invalid_config"));
            }
            if !release.is_empty() {
                cfg["NativeRelease"] = Value::String(release.into());
            }
            out.push(arg.clone());
            out.push(serde_json::to_string(&cfg)?);
        } else if arg == "--permission-policy" || arg == "-permission-policy" {
            let value = iter
                .next()
                .ok_or_else(|| CliError::runtime("runtime_provider_invalid_config"))?;
            if policy.is_empty() {
                out.push(arg.clone());
                out.push(value.clone());
            }
        } else {
            out.push(arg.clone());
        }
    }
    if !policy.is_empty() {
        out.push("--permission-policy".into());
        out.push(policy.into());
    }
    Ok(out)
}
