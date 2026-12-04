//! UDS NDJSON framing, socket ACLs, kernel peer-credential checks and safe
//! stale-socket reclaim (`SPEC-008`, `HS-RSHELL-004`, `HS-RSHELL-006`).

use crate::{SocketAcl, TransportError, util::coded};
use nix::unistd::{Gid, Group, Uid, User, getegid, getgid, getuid};
use sanctuary_wire::{MAX_FRAME_BYTES, to_go_json};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs,
    io::ErrorKind,
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::Path,
    time::Duration,
};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt},
    net::{UnixListener, UnixStream},
};

/// Object-safe duplex byte stream (UDS or TLS 1.3).
pub(crate) trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}
pub(crate) type BoxIo = Box<dyn Io>;

/// Reads one `\n`-terminated frame of at most `MAX_FRAME_BYTES` (newline included).
/// `Ok(None)` is a clean EOF before the first byte.
pub(crate) async fn read_frame<R: AsyncBufRead + Unpin>(
    reader: &mut R,
) -> Result<Option<Vec<u8>>, TransportError> {
    let mut frame = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if frame.is_empty() {
                return Ok(None);
            }
            return Err(coded("invalid_frame"));
        }
        if let Some(pos) = available.iter().position(|b| *b == b'\n') {
            let take = pos + 1;
            if frame.len() + take > MAX_FRAME_BYTES {
                reader.consume(take);
                return Err(coded("frame_too_large"));
            }
            frame.extend_from_slice(&available[..take]);
            reader.consume(take);
            return Ok(Some(frame));
        }
        let n = available.len();
        if frame.len() + n > MAX_FRAME_BYTES {
            reader.consume(n);
            return Err(coded("frame_too_large"));
        }
        frame.extend_from_slice(available);
        reader.consume(n);
    }
}

/// Strict decode: exactly one JSON value; unknown-field policy is the type's own
/// (`Request`/`WaitAck`/`AttachFrame` deny unknown fields).
pub(crate) fn decode<T: DeserializeOwned>(frame: &[u8]) -> Result<T, TransportError> {
    serde_json::from_slice(frame).map_err(|_| coded("invalid_frame"))
}

pub(crate) fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>, TransportError> {
    let mut data = to_go_json(value)?.into_bytes();
    if data.len() + 1 > MAX_FRAME_BYTES {
        return Err(coded("frame_too_large"));
    }
    data.push(b'\n');
    Ok(data)
}

pub(crate) async fn write_frame<W: AsyncWrite + Unpin, T: Serialize>(
    writer: &mut W,
    value: &T,
) -> Result<(), TransportError> {
    let data = encode(value)?;
    writer.write_all(&data).await?;
    writer.flush().await?;
    Ok(())
}

/// Effective listener policy after validation.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ListenAcl {
    pub allow_group: bool,
    pub gid: Option<u32>,
    pub mode: u32,
}

pub(crate) fn resolve_group_gid(name: &str) -> Result<u32, TransportError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(coded("invalid_socket_group"));
    }
    if let Ok(Some(group)) = Group::from_name(trimmed) {
        return Ok(group.gid.as_raw());
    }
    trimmed
        .parse::<u32>()
        .map_err(|_| TransportError::coded("unknown_socket_group", trimmed))
}

/// NSS membership: primary group or supplementary member list.
pub(crate) fn uid_in_group(uid: u32, gid: u32) -> bool {
    let Ok(Some(user)) = User::from_uid(Uid::from_raw(uid)) else {
        return false;
    };
    if user.gid.as_raw() == gid {
        return true;
    }
    match Group::from_gid(Gid::from_raw(gid)) {
        Ok(Some(group)) => group.mem.iter().any(|member| member == &user.name),
        _ => false,
    }
}

fn self_in_group(gid: u32) -> bool {
    if getgid().as_raw() == gid || getegid().as_raw() == gid {
        return true;
    }
    uid_in_group(getuid().as_raw(), gid)
}

/// Side-effect-free ACL validation (mode/group), run before `host.lock`.
pub(crate) fn validate_acl(acl: &SocketAcl) -> Result<(), TransportError> {
    let group = acl.socket_group.as_deref().map(str::trim).filter(|g| !g.is_empty());
    match acl.socket_mode {
        0 | 0o600 => Ok(()),
        0o660 if group.is_some() => Ok(()),
        0o660 => Err(coded("socket_group_required")),
        _ => Err(coded("invalid_socket_mode")),
    }
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// A group-shared (`0660`) socket needs a `0770` directory; that directory
/// must never be the private (`0700`) session `state_dir`, whose privacy the
/// `SessionStore` depends on. Cross-UID sockets belong in a separate run
/// directory such as `/opt/haligward/run/<exec>/host.sock`.
pub(crate) fn check_socket_dir_separation(
    socket: &Path,
    acl: &SocketAcl,
    state_dir: &Path,
) -> Result<(), TransportError> {
    let group = acl.socket_group.as_deref().map(str::trim).filter(|g| !g.is_empty());
    let shared = acl.socket_mode == 0o660 || (acl.socket_mode == 0 && group.is_some());
    if !shared {
        return Ok(());
    }
    let parent = socket.parent().ok_or_else(|| coded("invalid_socket_path"))?;
    if same_dir(parent, state_dir) {
        return Err(TransportError::coded(
            "socket_directory_not_private",
            "a 0660 socket must not live in the 0700 state directory; use a separate 0770 run directory",
        ));
    }
    Ok(())
}

/// Validates the ACL request and the socket's parent directory. With
/// `state_dir`, a group-shared socket inside it is refused before any
/// permission change.
pub(crate) fn prepare_socket_dir(
    path: &Path,
    acl: &SocketAcl,
    state_dir: Option<&Path>,
) -> Result<ListenAcl, TransportError> {
    sanctuary_store::validate_socket_path(path)?;
    validate_acl(acl)?;
    if let Some(state_dir) = state_dir {
        check_socket_dir_separation(path, acl, state_dir)?;
    }
    let group = acl
        .socket_group
        .as_deref()
        .map(str::trim)
        .filter(|g| !g.is_empty());
    let mode = match acl.socket_mode {
        0 => {
            if group.is_some() {
                0o660
            } else {
                0o600
            }
        }
        0o600 | 0o660 => acl.socket_mode,
        _ => return Err(coded("invalid_socket_mode")),
    };
    if mode == 0o660 && group.is_none() {
        return Err(coded("socket_group_required"));
    }
    let parent = path.parent().ok_or_else(|| coded("invalid_socket_path"))?;
    let mut listen = ListenAcl {
        allow_group: false,
        gid: None,
        mode,
    };
    if let Some(group) = group {
        let gid = resolve_group_gid(group)?;
        listen.gid = Some(gid);
        listen.allow_group = mode == 0o660;
        // Opt-in shared directory: 0770 + group ownership (never world bits).
        let info = fs::symlink_metadata(parent).map_err(|_| coded("socket_directory_not_private"))?;
        if !info.is_dir() {
            return Err(coded("socket_directory_not_private"));
        }
        if info.gid() != gid {
            nix::unistd::chown(parent, None, Some(Gid::from_raw(gid)))
                .map_err(|e| TransportError::coded("socket_directory_not_private", e.to_string()))?;
        }
        fs::set_permissions(parent, fs::Permissions::from_mode(0o770))?;
        let info = fs::symlink_metadata(parent)?;
        if info.permissions().mode() & 0o007 != 0 {
            return Err(coded("socket_directory_not_private"));
        }
    } else {
        let info = fs::symlink_metadata(parent).map_err(|_| coded("socket_directory_not_private"))?;
        if !info.is_dir() || info.permissions().mode() & 0o077 != 0 {
            return Err(coded("socket_directory_not_private"));
        }
    }
    Ok(listen)
}

/// Outcome of probing an existing socket path.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SocketProbe {
    Absent,
    Stale,
    Live,
}

/// Non-destructive liveness probe: a refused/missing endpoint is stale, an
/// accepting (or unresponsive) listener is live.
pub(crate) async fn probe_socket(path: &Path) -> Result<SocketProbe, TransportError> {
    let info = match fs::symlink_metadata(path) {
        Ok(info) => info,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(SocketProbe::Absent),
        Err(e) => return Err(e.into()),
    };
    if !info.file_type().is_socket() {
        return Err(TransportError::coded(
            "invalid_socket_path",
            "socket path is occupied by a non-socket file",
        ));
    }
    match tokio::time::timeout(Duration::from_millis(500), UnixStream::connect(path)).await {
        Ok(Ok(_)) => Ok(SocketProbe::Live),
        Ok(Err(e))
            if e.kind() == ErrorKind::ConnectionRefused || e.kind() == ErrorKind::NotFound =>
        {
            Ok(SocketProbe::Stale)
        }
        Ok(Err(e)) => Err(e.into()),
        Err(_) => Ok(SocketProbe::Live),
    }
}

/// Binds a control/runner socket. MUST be called only while the caller holds
/// the exclusive `host.lock` (`HS-RSHELL-006`): only then is a stale socket
/// file safely unlinked; a live listener is refused with `host_already_active`.
pub(crate) async fn bind_socket(
    path: &Path,
    acl: &SocketAcl,
    state_dir: Option<&Path>,
) -> Result<(UnixListener, ListenAcl), TransportError> {
    let listen = prepare_socket_dir(path, acl, state_dir)?;
    match probe_socket(path).await? {
        SocketProbe::Absent => {}
        SocketProbe::Stale => match fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        },
        SocketProbe::Live => return Err(coded("host_already_active")),
    }
    let listener = UnixListener::bind(path)?;
    let finish = || -> Result<(), TransportError> {
        if let Some(gid) = listen.gid {
            nix::unistd::chown(path, None, Some(Gid::from_raw(gid)))
                .map_err(|e| TransportError::coded("socket_group_chown_failed", e.to_string()))?;
        }
        fs::set_permissions(path, fs::Permissions::from_mode(listen.mode))?;
        Ok(())
    };
    if let Err(e) = finish() {
        drop(listener);
        let _ = fs::remove_file(path);
        return Err(e);
    }
    Ok((listener, listen))
}

/// Server-side kernel peer check (`LOCAL_PEERCRED` / `SO_PEERCRED`): same UID,
/// or — only in opt-in `0660` mode — a member of the socket group.
pub(crate) fn peer_allowed(stream: &UnixStream, acl: &ListenAcl) -> Result<u32, TransportError> {
    let cred = stream.peer_cred().map_err(|_| coded("peer_refused"))?;
    let uid = cred.uid();
    if uid == getuid().as_raw() {
        return Ok(uid);
    }
    let Some(gid) = acl.gid.filter(|_| acl.allow_group) else {
        return Err(coded("peer_refused"));
    };
    if cred.gid() == gid || uid_in_group(uid, gid) {
        return Ok(uid);
    }
    Err(coded("peer_refused"))
}

/// Client anti-squatting check: a cross-UID endpoint must be a group-shared
/// `0660` socket owned by the peer UID in a non-world-accessible directory.
pub(crate) fn verify_client_peer(path: &Path, stream: &UnixStream) -> Result<(), TransportError> {
    let refused = || coded("host_peer_refused");
    let cred = stream.peer_cred().map_err(|_| refused())?;
    let peer_uid = cred.uid();
    if peer_uid == getuid().as_raw() {
        return Ok(());
    }
    let info = fs::symlink_metadata(path).map_err(|_| refused())?;
    if !info.file_type().is_socket() {
        return Err(refused());
    }
    let perm = info.permissions().mode() & 0o777;
    if perm & 0o007 != 0 || perm & 0o060 != 0o060 {
        return Err(refused());
    }
    let parent = path.parent().ok_or_else(refused)?;
    let parent_info = fs::symlink_metadata(parent).map_err(|_| refused())?;
    if !parent_info.is_dir() || parent_info.permissions().mode() & 0o007 != 0 {
        return Err(refused());
    }
    if info.uid() != peer_uid {
        return Err(refused());
    }
    let gid = info.gid();
    if !self_in_group(gid) {
        return Err(refused());
    }
    if cred.gid() != gid && !uid_in_group(peer_uid, gid) {
        return Err(refused());
    }
    Ok(())
}

/// Dials a host socket and applies the anti-squatting check.
pub(crate) async fn connect_unix(path: &Path, timeout: Duration) -> Result<UnixStream, TransportError> {
    let stream = match tokio::time::timeout(timeout, UnixStream::connect(path)).await {
        Ok(Ok(stream)) => stream,
        Ok(Err(e)) => return Err(TransportError::coded("host_unavailable", e.to_string())),
        Err(_) => return Err(TransportError::coded("host_unavailable", "connect timeout")),
    };
    verify_client_peer(path, &stream)?;
    Ok(stream)
}
