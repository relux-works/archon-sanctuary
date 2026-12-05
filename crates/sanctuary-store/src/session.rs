use crate::StoreError;
use nix::{
    errno::Errno,
    fcntl::{Flock, FlockArg},
    libc,
};
use sanctuary_wire::{
    MAX_FRAME_BYTES, MAX_RECORDS, State, WireInputState, digest_notice_mode, to_go_json_pretty,
    validate_notice,
};
use std::{
    collections::HashSet,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

/// Owns the open file description and releases flock on drop. Never unlinks
/// host.lock: unlinking it would let a second host lock a different inode.
#[derive(Debug)]
pub struct HostLockGuard {
    _lock: Flock<File>,
    fresh: bool,
}

impl HostLockGuard {
    pub fn acquire(state_dir: impl AsRef<Path>) -> Result<Self, StoreError> {
        let dir = state_dir.as_ref();
        check_directory(dir)?;
        let path = dir.join("host.lock");
        let mut options = OpenOptions::new();
        options
            .read(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        let (file, fresh) = match options.create_new(true).open(&path) {
            Ok(file) => (file, true),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (
                options
                    .create_new(false)
                    .open(path)
                    .map_err(StoreError::StateLockUnavailable)?,
                false,
            ),
            Err(error) => return Err(StoreError::StateLockUnavailable(error)),
        };
        check_lock(&file)?;
        match Flock::lock(file, FlockArg::LockExclusiveNonblock) {
            Ok(lock) => Ok(Self { _lock: lock, fresh }),
            Err((_, Errno::EWOULDBLOCK)) => Err(StoreError::HostAlreadyActive),
            Err((_, error)) => Err(StoreError::StateLockUnavailable(error.into())),
        }
    }
}

/// Read-only probe: never creates, removes, or truncates host.lock. A missing
/// lock is inactive; any other uncertain result is an error, never `false`.
pub fn is_lock_held(state_dir: impl AsRef<Path>) -> Result<bool, StoreError> {
    let dir = state_dir.as_ref();
    if !dir.is_absolute() {
        return Err(StoreError::InvalidStateDirectory);
    }
    if matches!(fs::symlink_metadata(dir), Err(error) if error.kind() == io::ErrorKind::NotFound) {
        return Ok(false);
    }
    check_directory(dir)?;
    let file = match OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dir.join("host.lock"))
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(StoreError::StateLockUnavailable(error)),
    };
    check_lock(&file)?;
    match Flock::lock(file, FlockArg::LockSharedNonblock) {
        Ok(_probe) => Ok(false),
        Err((_, Errno::EWOULDBLOCK)) => Ok(true),
        Err((_, error)) => Err(StoreError::StateLockUnavailable(error.into())),
    }
}

fn check_lock(file: &File) -> Result<(), StoreError> {
    let info = file.metadata().map_err(|_| StoreError::InvalidStateLock)?;
    if !info.is_file() || info.permissions().mode() & 0o7777 != 0o600 {
        return Err(StoreError::InvalidStateLock);
    }
    Ok(())
}

pub(crate) fn check_directory(dir: &Path) -> Result<(), StoreError> {
    if !dir.is_absolute() {
        return Err(StoreError::InvalidStateDirectory);
    }
    let info = fs::symlink_metadata(dir).map_err(|_| StoreError::StateDirectoryNotPrivate)?;
    if !info.is_dir() || info.permissions().mode() & 0o7777 != 0o700 {
        return Err(StoreError::StateDirectoryNotPrivate);
    }
    Ok(())
}

pub(crate) fn create_directory(dir: &Path, recursive: bool) -> Result<(), StoreError> {
    if !dir.is_absolute() {
        return Err(StoreError::InvalidStateDirectory);
    }
    match DirBuilder::new()
        .mode(0o700)
        .recursive(recursive)
        .create(dir)
    {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(StoreError::StateWriteFailed(error)),
    }
    check_directory(dir)
}

pub(crate) fn sync_directory(dir: &Path) -> Result<(), StoreError> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(dir)
        .and_then(|file| file.sync_all())
        .map_err(StoreError::StateSyncUnknown)
}

/// Strips trailing `/` bytes (except for root `"/"`) so `symlink_metadata`
/// inspects a symlink itself instead of following `link/` to its target.
fn trim_trailing_slashes(path: &Path) -> PathBuf {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let bytes = path.as_os_str().as_bytes();
    let mut end = bytes.len();
    while end > 1 && bytes[end - 1] == b'/' {
        end -= 1;
    }
    PathBuf::from(OsStr::from_bytes(&bytes[..end]))
}

/// Resolves a Sanctuary home directory for home-level ledger/config operations.
///
/// Legacy compat symlinks (e.g. `~/.archon/sanctuary -> ~/.curator/session-host`)
/// are followed fail-closed: trailing slashes are stripped before `lstat` so
/// `link/` cannot bypass symlink checks, every symlink hop is owned by the
/// current effective UID (capped at 8 hops), and the canonical target must be a
/// real directory owned by the current effective UID with strict `0700` mode.
/// Non-symlink directories must be owned by the current effective UID.
/// Leaf files inside the resolved directory keep `O_NOFOLLOW` enforcement.
pub(crate) fn resolve_home_dir(dir: &Path, create: bool) -> Result<Option<PathBuf>, StoreError> {
    use std::os::unix::fs::MetadataExt;
    const MAX_SYMLINK_HOPS: usize = 8;

    if !dir.is_absolute() {
        return Err(StoreError::InvalidStateDirectory);
    }
    let trimmed = trim_trailing_slashes(dir);
    let euid = nix::unistd::geteuid().as_raw();
    let meta = match fs::symlink_metadata(&trimmed) {
        Ok(m) => m,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if !create {
                return Ok(None);
            }
            DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&trimmed)
                .map_err(StoreError::StateWriteFailed)?;
            fs::symlink_metadata(&trimmed).map_err(|_| StoreError::StateDirectoryNotPrivate)?
        }
        Err(_) => return Err(StoreError::StateDirectoryNotPrivate),
    };

    if meta.file_type().is_symlink() {
        let mut cur = trimmed;
        let mut hops = 0usize;
        loop {
            let hop_meta =
                fs::symlink_metadata(&cur).map_err(|_| StoreError::StateDirectoryNotPrivate)?;
            if !hop_meta.file_type().is_symlink() {
                break;
            }
            if hop_meta.uid() != euid {
                return Err(StoreError::StateDirectoryNotPrivate);
            }
            hops += 1;
            if hops > MAX_SYMLINK_HOPS {
                return Err(StoreError::StateDirectoryNotPrivate);
            }
            let target = fs::read_link(&cur).map_err(|_| StoreError::StateDirectoryNotPrivate)?;
            let next = if target.is_absolute() {
                target
            } else {
                cur.parent()
                    .ok_or(StoreError::StateDirectoryNotPrivate)?
                    .join(target)
            };
            cur = trim_trailing_slashes(&next);
        }
        let resolved =
            fs::canonicalize(&cur).map_err(|_| StoreError::StateDirectoryNotPrivate)?;
        let opened = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&resolved)
            .map_err(|_| StoreError::StateDirectoryNotPrivate)?;
        let target_meta = opened
            .metadata()
            .map_err(|_| StoreError::StateDirectoryNotPrivate)?;
        if !target_meta.is_dir()
            || target_meta.uid() != euid
            || target_meta.permissions().mode() & 0o7777 != 0o700
        {
            return Err(StoreError::StateDirectoryNotPrivate);
        }
        return Ok(Some(resolved));
    }

    if !meta.is_dir() || meta.uid() != euid {
        return Err(StoreError::StateDirectoryNotPrivate);
    }
    Ok(Some(trimmed))
}

#[derive(Debug)]
pub struct SessionStore {
    dir: PathBuf,
    lock: HostLockGuard,
}

impl SessionStore {
    /// Create a private directory if needed, then exclusively lock it.
    pub fn open(state_dir: impl AsRef<Path>) -> Result<Self, StoreError> {
        let dir = state_dir.as_ref();
        create_directory(dir, false)?;
        Ok(Self {
            dir: dir.to_owned(),
            lock: HostLockGuard::acquire(dir)?,
        })
    }

    pub fn state_dir(&self) -> &Path {
        &self.dir
    }

    /// `None` is possible only for a newly created host.lock. Losing state.json
    /// from an existing session must not be interpreted as a fresh execution.
    pub fn read(&self) -> Result<Option<State>, StoreError> {
        check_directory(&self.dir)?;
        match fs::symlink_metadata(self.dir.join("state.pending")) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            _ => return Err(StoreError::StateUpdateUnknown),
        }
        let data = match read_private(&self.dir.join("state.json"), MAX_FRAME_BYTES) {
            Ok(Some(data)) => data,
            Ok(None) if self.lock.fresh => return Ok(None),
            Ok(None) => return Err(StoreError::StateMissing),
            Err(error) => return Err(error),
        };
        let state: State = serde_json::from_slice(&data).map_err(|_| StoreError::StateCorrupt)?;
        validate_state(&state)?;
        Ok(Some(state))
    }

    pub fn write(&self, state: &State) -> Result<(), StoreError> {
        // A lower bound rejects oversized interactive queues before allocating
        // JSON. Do not evict here: only the host/core can authorize removal of
        // undelivered items. The exact escaped/indented size is checked below.
        let mut queued_bytes = 0usize;
        for item in state.pending_interactive.iter() {
            queued_bytes = queued_bytes
                .saturating_add(r#"{"id":"","source":"","prompt":"","created_at":""}"#.len());
            for text in [&item.id, &item.source, &item.prompt, &item.created_at] {
                queued_bytes = queued_bytes.saturating_add(text.len());
            }
            if queued_bytes > MAX_FRAME_BYTES {
                return Err(StoreError::StateCapacityExceeded);
            }
        }
        // Capacity, including the final newline and Go HTML expansion, is
        // checked BEFORE the marker. Failure here cannot poison an old state.
        let mut data = to_go_json_pretty(state).map_err(|_| StoreError::StateCapacityExceeded)?;
        data.push('\n');
        if data.len() > MAX_FRAME_BYTES {
            return Err(StoreError::StateCapacityExceeded);
        }
        validate_state(state)?;
        check_directory(&self.dir)?;
        check_destination(&self.dir, "state.json")?;
        let pending_path = self.dir.join("state.pending");
        let mut pending = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&pending_path)
            .map_err(StoreError::StateWriteFailed)?;
        pending
            .write_all(b"update-in-progress\n")
            .and_then(|()| pending.sync_all())
            .map_err(StoreError::StateSyncUnknown)?;
        sync_directory(&self.dir)?;
        // Any error from this point retains state.pending, even after rename.
        atomic_write(&self.dir, "state.json", data.as_bytes())?;
        fs::remove_file(pending_path).map_err(StoreError::StateSyncUnknown)?;
        sync_directory(&self.dir)
    }
}

pub(crate) fn read_private(path: &Path, limit: usize) -> Result<Option<Vec<u8>>, StoreError> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(StoreError::StateUnreadable(error)),
    };
    let info = file.metadata().map_err(StoreError::StateUnreadable)?;
    if !info.is_file() || info.permissions().mode() & 0o7777 != 0o600 {
        return Err(StoreError::StateNotPrivate);
    }
    if info.len() > limit as u64 {
        return Err(StoreError::StateCapacityExceeded);
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(StoreError::StateUnreadable)?;
    if bytes.len() > limit {
        return Err(StoreError::StateCapacityExceeded);
    }
    Ok(Some(bytes))
}

pub(crate) fn atomic_write(dir: &Path, name: &str, bytes: &[u8]) -> Result<(), StoreError> {
    check_directory(dir)?;
    check_destination(dir, name)?;
    atomic_write_unchecked(dir, name, bytes)
}

pub(crate) fn check_destination(dir: &Path, name: &str) -> Result<(), StoreError> {
    match fs::symlink_metadata(dir.join(name)) {
        Ok(info) if !info.is_file() || info.permissions().mode() & 0o7777 != 0o600 => {
            return Err(StoreError::StateNotPrivate);
        }
        Ok(_) => (),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(StoreError::StateWriteFailed(error)),
    }
    Ok(())
}

pub(crate) fn atomic_write_unchecked(
    dir: &Path,
    name: &str,
    bytes: &[u8],
) -> Result<(), StoreError> {
    let mut temporary = tempfile::Builder::new()
        .prefix(".state-")
        .tempfile_in(dir)
        .map_err(StoreError::StateWriteFailed)?;
    temporary
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(StoreError::StateWriteFailed)?;
    temporary
        .write_all(bytes)
        .and_then(|()| temporary.as_file().sync_all())
        .map_err(StoreError::StateWriteFailed)?;
    temporary
        .persist(dir.join(name))
        .map_err(|error| StoreError::StateWriteFailed(error.error))?;
    sync_directory(dir)
}

/// Journal integrity only: never mutate or renumber records during validation.
pub fn validate_state(state: &State) -> Result<(), StoreError> {
    let version_valid = match state.version {
        1 => state.notice_mode.is_empty() && state.admission.is_none(),
        2 => state.notice_mode.is_empty() && state.admission.is_some(),
        3 | 4 => {
            state.notice_mode == "work-reference"
                && state.admission.is_none()
                && state.protocol.is_some()
        }
        _ => false,
    };
    if !version_valid
        || state.execution.is_empty()
        || state.epoch == 0
        || state.fence.is_none()
        || state.input_state.is_none()
        || (state.input_state == Some(WireInputState::SecurityStop) && !state.security_stopped)
        || state.records.len() > MAX_RECORDS
    {
        return Err(StoreError::StateCorrupt);
    }
    if (state.version == 4) != state.notification.is_some()
        || (!state.debug_attach && state.debug.is_some())
        || (state.version == 2 && !valid_admission(state.admission.as_ref()))
    {
        return Err(StoreError::StateCorrupt);
    }
    if let Some(protocol) = &state.protocol {
        use sha2::{Digest, Sha256};
        let count = protocol.pending.len() as u64;
        if count > protocol.wire_sequence {
            return Err(StoreError::StateCorrupt);
        }
        let mut keys = HashSet::new();
        for (index, action) in protocol.pending.iter().enumerate() {
            if action.sequence != protocol.wire_sequence - count + index as u64 + 1
                || action.key.is_empty()
                || !keys.insert(&action.key)
                || action.data.is_empty()
                || action.digest != hex::encode(Sha256::digest(&*action.data))
            {
                return Err(StoreError::StateCorrupt);
            }
        }
    } else if state.records.iter().any(|r| {
        r.native_accepted
            || !r.native_session.is_empty()
            || !r.native_turn.is_empty()
            || !r.native_receipt.is_empty()
            || !r.outcome.is_empty()
    }) {
        return Err(StoreError::StateCorrupt);
    }
    let mut seen = HashSet::new();
    let mut previous: u64 = 0;
    for record in state.records.iter() {
        if validate_notice(&record.notice).is_err()
            || !seen.insert(&record.notice.id)
            || record.sequence == 0
            || (previous != 0 && previous.checked_add(1) != Some(record.sequence))
            || record.digest
                != digest_notice_mode(&state.notice_mode, &record.notice, &state.selection)
        {
            return Err(StoreError::StateCorrupt);
        }
        previous = record.sequence;
    }
    if state.sequence != previous {
        return Err(StoreError::StateCorrupt);
    }
    Ok(())
}

// Opaque admission evidence is retained verbatim; reject incomplete structural envelopes.
fn valid_admission(raw: Option<&sanctuary_wire::GoRawJson>) -> bool {
    let Some(value) = raw.and_then(|r| serde_json::from_str::<serde_json::Value>(r.get()).ok())
    else {
        return false;
    };
    let record = &value["record"];
    let lease = &value["lease"];
    let binding = &record["binding"];
    let required = [
        "execution",
        "registration",
        "operation",
        "session",
        "profile",
        "environment",
        "permissions",
        "runtime",
        "vendor",
        "model",
        "effort",
        "native_release",
        "native_session",
        "runner_instance",
        "plan_digest",
        "profile_lock",
        "profile_fragment",
        "transport",
        "workspace",
        "home",
        "runner_socket",
    ];
    let consistent = [
        "registration",
        "session",
        "generation",
        "home",
        "profile",
        "profile_lock",
        "environment",
    ];
    record["version"].as_u64() == Some(1)
        && lease["version"].as_u64() == Some(1)
        && record["revision"].as_u64().is_some_and(|n| n > 0)
        && lease["revision"].as_u64().is_some_and(|n| n > 0)
        && record["lifecycle"].as_str() == Some("started")
        && lease["disposition"].as_str() == Some("bound")
        && required
            .iter()
            .all(|key| binding[*key].as_str().is_some_and(|s| !s.is_empty()))
        && binding["generation"].as_u64().is_some_and(|n| n > 0)
        && binding["runner"].is_object()
        && binding["harness"].is_object()
        && consistent.iter().all(|key| binding[*key] == lease[*key])
        && ["id", "acquire_id", "started_at"]
            .iter()
            .all(|key| lease[*key].as_str().is_some_and(|s| !s.is_empty()))
        && lease["pid"].as_u64().is_some_and(|n| n > 0)
}
