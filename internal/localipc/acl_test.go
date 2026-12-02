package localipc

import (
	"net"
	"os"
	"path/filepath"
	"strconv"
	"syscall"
	"testing"
)

func TestParseSocketModeAndGroupACLValidation(t *testing.T) {
	// Valid modes.
	for _, tc := range []struct {
		raw  string
		want os.FileMode
	}{
		{"", 0},
		{"0600", 0o600},
		{"600", 0o600},
		{"0660", 0o660},
		{"660", 0o660},
	} {
		got, err := ParseSocketMode(tc.raw)
		if err != nil || got != tc.want {
			t.Fatalf("ParseSocketMode(%q) = (%o, %v), want (%o, nil)", tc.raw, got, err, tc.want)
		}
	}
	// Forbidden modes (never allow world-readable/writable sockets).
	for _, bad := range []string{"0666", "0644", "0777", "0606", "not-octal"} {
		if _, err := ParseSocketMode(bad); err == nil {
			t.Fatalf("ParseSocketMode(%q) unexpectedly succeeded", bad)
		}
	}

	// 0660 without SocketGroup MUST fail closed.
	dir := filepath.Join(t.TempDir(), "priv")
	if err := os.MkdirAll(dir, 0o700); err != nil {
		t.Fatal(err)
	}
	if _, _, err := ListenWithOptions(filepath.Join(dir, "h.sock"), ListenOptions{SocketMode: 0o660}); err == nil {
		t.Fatalf("expected 0660 without SocketGroup to be refused")
	}

	// Default Listen (no SocketGroup) refuses 0770 directory.
	grpDir := filepath.Join(t.TempDir(), "grp")
	if err := os.MkdirAll(grpDir, 0o770); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(grpDir, 0o770); err != nil {
		t.Fatal(err)
	}
	if _, err := Listen(filepath.Join(grpDir, "h.sock")); err == nil {
		t.Fatalf("default Listen must refuse 0770 directory")
	}

	// World-accessible 0775 directory MUST be refused even with SocketGroup set!
	worldDir := filepath.Join(t.TempDir(), "world")
	if err := os.MkdirAll(worldDir, 0o775); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(worldDir, 0o775); err != nil {
		t.Fatal(err)
	}
	myGIDStr := strconv.Itoa(os.Getgid())
	if _, _, err := ListenWithOptions(filepath.Join(worldDir, "h.sock"), ListenOptions{
		SocketGroup: myGIDStr,
		SocketMode:  0o660,
	}); err == nil {
		t.Fatalf("ListenWithOptions must refuse world-accessible 0775 parent directory")
	}

	// Valid group-scoped 0770 dir + 0660 socket succeeds and sets group + 0660 permissions.
	baseTmp, err := os.MkdirTemp("/tmp", "ipc-acl-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(baseTmp) })
	sockDir := filepath.Join(baseTmp, "run")
	gid, err := EnsureGroupSocketDir(sockDir, myGIDStr)
	if err != nil || gid != uint32(os.Getgid()) {
		t.Fatalf("EnsureGroupSocketDir err=%v gid=%d", err, gid)
	}
	sockPath := filepath.Join(sockDir, "host.sock")
	ln, acl, err := ListenWithOptions(sockPath, ListenOptions{
		SocketGroup: myGIDStr,
		SocketMode:  0o660,
	})
	if err != nil {
		t.Fatalf("ListenWithOptions valid 0660 err = %v", err)
	}
	defer ln.Close()

	if !acl.AllowGroup || acl.AllowedGID != uint32(os.Getgid()) || acl.Mode != 0o660 {
		t.Fatalf("unexpected ACL: %+v", acl)
	}
	info, err := os.Lstat(sockPath)
	if err != nil || info.Mode().Perm() != 0o660 {
		t.Fatalf("socket mode = %o err=%v, want 0660", info.Mode().Perm(), err)
	}
	st, ok := info.Sys().(*syscall.Stat_t)
	if !ok || st.Gid != uint32(os.Getgid()) {
		t.Fatalf("socket gid mismatch: st=%+v want=%d", st, os.Getgid())
	}

	// Dial and verify both PeerAllowed and VerifyClientPeer succeed cleanly.
	done := make(chan error, 1)
	go func() {
		srvConn, aerr := ln.AcceptUnix()
		if aerr != nil {
			done <- aerr
			return
		}
		defer srvConn.Close()
		_, perr := PeerAllowed(srvConn, acl)
		done <- perr
	}()
	cliConn, err := net.DialUnix("unix", nil, &net.UnixAddr{Name: sockPath, Net: "unix"})
	if err != nil {
		t.Fatalf("DialUnix err = %v", err)
	}
	defer cliConn.Close()
	if err := VerifyClientPeer(sockPath, cliConn); err != nil {
		t.Fatalf("VerifyClientPeer err = %v", err)
	}
	if err := <-done; err != nil {
		t.Fatalf("server PeerAllowed err = %v", err)
	}
}
