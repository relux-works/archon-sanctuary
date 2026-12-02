package localipc

import (
	"net"
	"syscall"
)

func PeerUID(conn *net.UnixConn) (uint32, error) {
	uid, _, err := PeerCreds(conn)
	return uid, err
}

// PeerCreds returns the kernel-authenticated peer UID and primary GID via
// Linux SO_PEERCRED.
func PeerCreds(conn *net.UnixConn) (uint32, []uint32, error) {
	raw, err := conn.SyscallConn()
	if err != nil {
		return 0, nil, err
	}
	var cred *syscall.Ucred
	var socketErr error
	err = raw.Control(func(fd uintptr) {
		cred, socketErr = syscall.GetsockoptUcred(int(fd), syscall.SOL_SOCKET, syscall.SO_PEERCRED)
	})
	if err != nil {
		return 0, nil, err
	}
	if socketErr != nil {
		return 0, nil, socketErr
	}
	return cred.Uid, []uint32{cred.Gid}, nil
}
