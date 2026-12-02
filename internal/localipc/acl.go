package localipc

import (
	"errors"
	"fmt"
	"net"
	"os"
	"os/user"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"syscall"
)

// ListenOptions configures optional group-scoped cross-UID Unix socket binding.
// Zero values preserve the legacy strict same-UID 0600 private socket behavior.
type ListenOptions struct {
	SocketGroup string
	SocketMode  os.FileMode
}

// ListenACL captures the resolved kernel peer authorization policy for a bound
// Unix listener.
type ListenACL struct {
	AllowGroup bool
	GroupName  string
	AllowedGID uint32
	Mode       os.FileMode
}

// ParseSocketMode validates an opt-in Unix socket permission mode string.
// Only 0600 (same-UID private) and 0660 (shared IPC group) are admitted;
// world-accessible modes (0666, 0644, etc.) are hard-refused.
func ParseSocketMode(raw string) (os.FileMode, error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return 0, nil
	}
	parsed, err := strconv.ParseUint(trimmed, 8, 32)
	if err != nil {
		return 0, fmt.Errorf("invalid_socket_mode")
	}
	mode := os.FileMode(parsed)
	if mode != 0o600 && mode != 0o660 {
		return 0, fmt.Errorf("invalid_socket_mode")
	}
	return mode, nil
}

// ResolveGroupGID resolves a POSIX group name (or numeric GID string) to its
// numeric GID.
func ResolveGroupGID(groupName string) (uint32, error) {
	trimmed := strings.TrimSpace(groupName)
	if trimmed == "" {
		return 0, errors.New("invalid_socket_group")
	}
	if grp, err := user.LookupGroup(trimmed); err == nil {
		if gid, perr := strconv.ParseUint(grp.Gid, 10, 32); perr == nil {
			return uint32(gid), nil
		}
	}
	if gid, err := strconv.ParseUint(trimmed, 10, 32); err == nil {
		return uint32(gid), nil
	}
	return 0, fmt.Errorf("unknown_socket_group:%s", trimmed)
}

// UIDInGroup reports whether OS user uid is a member of POSIX group gid via
// OS directory/NSS group lookup (handles macOS >16 supplementary groups and
// Linux SO_PEERCRED primary-only GID reporting).
func UIDInGroup(uid uint32, gid uint32) bool {
	u, err := user.LookupId(strconv.FormatUint(uint64(uid), 10))
	if err != nil {
		return false
	}
	want := strconv.FormatUint(uint64(gid), 10)
	if u.Gid == want {
		return true
	}
	gids, err := u.GroupIds()
	if err != nil {
		return false
	}
	return slices.Contains(gids, want)
}

func selfInGroup(gid uint32) bool {
	if uint32(os.Getgid()) == gid || uint32(os.Getegid()) == gid {
		return true
	}
	if groups, err := os.Getgroups(); err == nil {
		for _, g := range groups {
			if g >= 0 && uint32(g) == gid {
				return true
			}
		}
	}
	return UIDInGroup(uint32(os.Getuid()), gid)
}

// PeerAllowed checks kernel-authenticated peer credentials against acl on the
// server side of an accepted Unix domain socket connection.
func PeerAllowed(conn *net.UnixConn, acl ListenACL) (uint32, error) {
	uid, gids, err := PeerCreds(conn)
	if err != nil {
		return 0, err
	}
	if uid == uint32(os.Getuid()) {
		return uid, nil
	}
	if !acl.AllowGroup {
		return 0, errors.New("peer_refused")
	}
	if slices.Contains(gids, acl.AllowedGID) || UIDInGroup(uid, acl.AllowedGID) {
		return uid, nil
	}
	return 0, errors.New("peer_refused")
}

// VerifyClientPeer checks kernel-authenticated server credentials on the client
// side of a dialed Unix domain socket. Same-UID peers always pass; cross-UID
// peers pass ONLY when socketPath is a non-world-accessible 0660 group socket
// inside a non-world-accessible directory, owned by the kernel-authenticated
// peer UID, and both client and server belong to the socket's POSIX group.
func VerifyClientPeer(socketPath string, conn *net.UnixConn) error {
	peerUID, peerGIDs, err := PeerCreds(conn)
	if err != nil {
		return errors.New("host_peer_refused")
	}
	if peerUID == uint32(os.Getuid()) {
		return nil
	}
	sockInfo, err := os.Lstat(socketPath)
	if err != nil || sockInfo.Mode()&os.ModeSocket == 0 {
		return errors.New("host_peer_refused")
	}
	sockPerm := sockInfo.Mode().Perm()
	// Refuse any world-accessible socket or non-0660 cross-UID socket.
	if sockPerm&0o007 != 0 || sockPerm&0o060 != 0o060 {
		return errors.New("host_peer_refused")
	}
	parentInfo, err := os.Lstat(filepath.Dir(socketPath))
	if err != nil || !parentInfo.IsDir() || parentInfo.Mode().Perm()&0o007 != 0 {
		return errors.New("host_peer_refused")
	}
	st, ok := sockInfo.Sys().(*syscall.Stat_t)
	if !ok {
		return errors.New("host_peer_refused")
	}
	// Prevent confused-deputy spoofing: the listening process UID must own the socket.
	if st.Uid != peerUID {
		return errors.New("host_peer_refused")
	}
	sockGID := st.Gid
	if !selfInGroup(sockGID) {
		return errors.New("host_peer_refused")
	}
	if !slices.Contains(peerGIDs, sockGID) && !UIDInGroup(peerUID, sockGID) {
		return errors.New("host_peer_refused")
	}
	return nil
}

// EnsureGroupSocketDir ensures dir exists with mode 0770 (no world bits) and
// group ownership set to groupName (works as non-root if caller belongs to group).
func EnsureGroupSocketDir(dir, groupName string) (uint32, error) {
	gid, err := ResolveGroupGID(groupName)
	if err != nil {
		return 0, err
	}
	if err := os.MkdirAll(dir, 0o770); err != nil {
		return 0, err
	}
	if err := os.Chown(dir, -1, int(gid)); err != nil {
		// Allow existing parent dirs already owned by another UID in the same group
		// (e.g. root:haligward-ipc 2770) as long as group matches and world bits are 0.
		if info, serr := os.Lstat(dir); serr != nil {
			return 0, err
		} else if st, ok := info.Sys().(*syscall.Stat_t); !ok || st.Gid != gid || info.Mode().Perm()&0o007 != 0 {
			return 0, err
		}
		return gid, nil
	}
	if err := os.Chmod(dir, 0o770); err != nil {
		return 0, err
	}
	return gid, nil
}
