use crate::{
    StoreError,
    session::{atomic_write, atomic_write_unchecked, resolve_home_dir, sync_directory},
};
pub use sanctuary_wire::GlobalConfig;
use sanctuary_wire::{
    Features, GoSlice, MAX_FRAME_BYTES, Selection, StandaloneTmuxFreezeRecord, WireAccessMode,
    WireInteractiveBackend, WireScrollMode, to_go_json_pretty, validate_selection,
};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

pub fn default_features_for_access(access: WireAccessMode) -> Features {
    let external = access != WireAccessMode::Locked;
    Features {
        auto_unstuck: true,
        auto_supervisor_hook: true,
        goal_chain: true,
        agent_self_goals: true,
        wake_hooks: true,
        reminders: true,
        model_switch: true,
        live_mode_switch: external,
        external_attach: external,
        external_prompt: external,
        external_goals: external,
        interactive_backend: Some(WireInteractiveBackend::Native),
        interactive_scrollback_lines: 50_000,
        interactive_scroll_mode: Some(WireScrollMode::Native),
        interactive_detach_key: "ctrl-] d".to_owned(),
    }
}

pub fn default_global_config() -> GlobalConfig {
    GlobalConfig {
        default_access: WireAccessMode::Local,
        max_access: WireAccessMode::Remote,
        features: default_features_for_access(WireAccessMode::Local),
    }
}

fn normalize_config(mut config: GlobalConfig) -> Result<GlobalConfig, StoreError> {
    let features = &mut config.features;
    features
        .interactive_backend
        .get_or_insert(WireInteractiveBackend::Native);
    features
        .interactive_scroll_mode
        .get_or_insert(WireScrollMode::Native);
    if features.interactive_scrollback_lines == 0 {
        features.interactive_scrollback_lines = 50_000;
    }
    if !(100..=500_000).contains(&features.interactive_scrollback_lines) {
        return Err(StoreError::InvalidFeatureValue);
    }
    features.interactive_detach_key = normalize_detach_key(&features.interactive_detach_key)?;
    // Config persistence must not raise the global access ceiling implicitly.
    if sanctuary_core::types::access_rank(config.default_access.into())
        > sanctuary_core::types::access_rank(config.max_access.into())
    {
        return Err(StoreError::AccessExceedsGlobalCeiling);
    }
    Ok(config)
}

fn normalize_detach_key(value: &str) -> Result<String, StoreError> {
    let lower = value.trim().to_lowercase();
    if lower.is_empty() {
        return Ok("ctrl-] d".into());
    }
    if lower == "none" || lower == "off" {
        return Ok("none".into());
    }
    let parts: Vec<_> = lower.split_whitespace().collect();
    let ctrl = |s: &str| {
        s.len() == 6
            && s.starts_with("ctrl-")
            && matches!(
                s.as_bytes()[5],
                b'a'..=b'z' | b'[' | b'\\' | b']' | b'^' | b'_'
            )
    };
    if parts.is_empty() || parts.len() > 2 || !ctrl(parts[0]) {
        return Err(StoreError::InvalidDetachKey);
    }
    let second = parts.get(1).copied().unwrap_or("d");
    if !ctrl(second) && !(second.len() == 1 && (0x21..=0x7e).contains(&second.as_bytes()[0])) {
        return Err(StoreError::InvalidDetachKey);
    }
    Ok(format!("{} {}", parts[0], second))
}

fn read_home_file(dir: &Path, name: &str) -> Result<Option<Vec<u8>>, StoreError> {
    let Some(resolved) = resolve_home_dir(dir, false)? else {
        return Ok(None);
    };
    let path = resolved.join(name);
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(&path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) if e.raw_os_error() == Some(nix::libc::ELOOP) => {
            return Err(StoreError::StateNotPrivate);
        }
        Err(e) => return Err(StoreError::StateUnreadable(e)),
    };
    let info = file.metadata().map_err(StoreError::StateUnreadable)?;
    if !info.is_file() {
        return Err(StoreError::StateNotPrivate);
    }
    let mut data = Vec::new();
    file.take(MAX_FRAME_BYTES as u64 + 1)
        .read_to_end(&mut data)
        .map_err(StoreError::StateUnreadable)?;
    if data.len() > MAX_FRAME_BYTES {
        return Err(StoreError::StateCapacityExceeded);
    }
    Ok(Some(data))
}

fn check_home_leaf(dir: &Path, name: &str) -> Result<(), StoreError> {
    match fs::symlink_metadata(dir.join(name)) {
        Ok(info) if !info.is_file() => Err(StoreError::StateNotPrivate),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(StoreError::StateWriteFailed(error)),
    }
}

fn write_home(dir: &Path, name: &str, data: &[u8]) -> Result<(), StoreError> {
    let resolved = resolve_home_dir(dir, true)?.ok_or(StoreError::StateDirectoryNotPrivate)?;
    check_home_leaf(&resolved, name)?;
    atomic_write_unchecked(&resolved, name, data)
}

fn overlay(base: &mut serde_json::Value, supplied: serde_json::Value) {
    if let (serde_json::Value::Object(base), serde_json::Value::Object(supplied)) =
        (&mut *base, &supplied)
    {
        for (key, value) in supplied {
            if let Some(existing) = base.get_mut(key) {
                overlay(existing, value.clone());
            } else {
                base.insert(key.clone(), value.clone());
            }
        }
    } else if !supplied.is_null() {
        *base = supplied;
    }
}

pub fn load_global_config(home_dir: impl AsRef<Path>) -> Result<GlobalConfig, StoreError> {
    let Some(raw) = read_home_file(home_dir.as_ref(), "config.json")? else {
        return Ok(default_global_config());
    };
    let mut supplied: serde_json::Value =
        serde_json::from_slice(&raw).map_err(|_| StoreError::StateCorrupt)?;
    for (key, fallback) in [("default_access", "local"), ("max_access", "remote")] {
        if let Some(value) = supplied.get_mut(key) {
            if let Some(raw) = value.as_str() {
                let normalized = raw.trim().to_lowercase();
                let normalized = if normalized.is_empty() {
                    fallback
                } else {
                    &normalized
                };
                if !["locked", "local", "remote"].contains(&normalized) {
                    return Err(StoreError::UnsupportedAccessMode);
                }
                *value = normalized.into();
            } else if !value.is_null() {
                return Err(StoreError::UnsupportedAccessMode);
            }
        }
    }
    for key in ["interactive_backend", "interactive_scroll_mode"] {
        if let Some(value) = supplied.get_mut("features").and_then(|f| f.get_mut(key))
            && let Some(raw) = value.as_str()
        {
            let normalized = raw.trim().to_lowercase();
            *value = if normalized.is_empty() {
                "native".into()
            } else {
                normalized.into()
            };
        }
    }
    let mut value =
        serde_json::to_value(default_global_config()).map_err(|_| StoreError::StateCorrupt)?;
    overlay(&mut value, supplied);
    normalize_config(serde_json::from_value(value).map_err(|_| StoreError::InvalidFeatureValue)?)
}

pub fn save_global_config(
    home_dir: impl AsRef<Path>,
    config: &GlobalConfig,
) -> Result<(), StoreError> {
    let config = normalize_config(config.clone())?;
    let mut raw = to_go_json_pretty(&config).map_err(|_| StoreError::StateCorrupt)?;
    raw.push('\n');
    let dir = home_dir.as_ref();
    write_home(dir, "config.json", raw.as_bytes())
}

/// Scalar validation is also what makes Go's %q quoting safe to source in a
/// shell: no dollar expansion, backticks, quotes, whitespace or escapes occur.
pub fn selection_env(selection: &Selection) -> Result<String, StoreError> {
    validate_selection(selection).map_err(|_| StoreError::InvalidModelSelection)?;
    let mut result = String::new();
    for prefix in ["HALIGWARD", "ARCHON"] {
        result.push_str(&format!(
            "{prefix}_VENDOR=\"{}\"\n{prefix}_MODEL=\"{}\"\n{prefix}_REASONING=\"{}\"\n",
            selection.vendor, selection.model, selection.reasoning
        ));
    }
    Ok(result)
}

pub fn write_selection_env(
    state_dir: impl AsRef<Path>,
    selection: &Selection,
) -> Result<(), StoreError> {
    let content = selection_env(selection)?;
    atomic_write(state_dir.as_ref(), "selection.env", content.as_bytes())
}

pub fn load_frozen_tmux(
    home_dir: impl AsRef<Path>,
) -> Result<GoSlice<StandaloneTmuxFreezeRecord>, StoreError> {
    match read_home_file(home_dir.as_ref(), "frozen-tmux.json")? {
        None => Ok(GoSlice::default()),
        Some(raw) => serde_json::from_slice(&raw).map_err(|_| StoreError::StateCorrupt),
    }
}

pub fn save_frozen_tmux(
    home_dir: impl AsRef<Path>,
    records: &GoSlice<StandaloneTmuxFreezeRecord>,
) -> Result<(), StoreError> {
    let raw = to_go_json_pretty(records).map_err(|_| StoreError::StateCorrupt)?;
    if raw.len() > MAX_FRAME_BYTES {
        return Err(StoreError::StateCapacityExceeded);
    }
    let dir = home_dir.as_ref();
    write_home(dir, "frozen-tmux.json", raw.as_bytes())
}

/// Ledger cleanup only. Resuming processes belongs to the host, after it has
/// verified process identity; persistence never signals stored PIDs.
pub fn remove_frozen_tmux(home_dir: impl AsRef<Path>) -> Result<(), StoreError> {
    let Some(resolved) = resolve_home_dir(home_dir.as_ref(), false)? else {
        return Ok(());
    };
    let path = resolved.join("frozen-tmux.json");
    match fs::symlink_metadata(&path) {
        Ok(info) if !info.is_file() => return Err(StoreError::StateNotPrivate),
        Ok(_) => (),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(StoreError::StateWriteFailed(error)),
    }
    match fs::remove_file(&path) {
        Ok(()) => sync_directory(&resolved),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(StoreError::StateWriteFailed(error)),
    }
}
