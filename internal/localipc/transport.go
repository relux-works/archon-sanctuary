// Package localipc contains the private, bounded transport of the fixture prototype.
package localipc

import (
	"bufio"
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"path/filepath"
)

const MaxFrame = 64 << 10

func Read(reader *bufio.Reader, value any) error {
	line, err := reader.ReadSlice('\n')
	if err != nil {
		return err
	}
	return Decode(bytes.NewReader(line), value)
}

// ReadCompat reads one bounded newline-delimited JSON frame while ignoring
// unknown additive fields. Use for client-side response decoding so rolling
// daemon upgrades never break older clients; keep Read/Decode for strict
// inbound requests.
func ReadCompat(reader *bufio.Reader, value any) error {
	line, err := reader.ReadSlice('\n')
	if err != nil {
		return err
	}
	return DecodeCompat(bytes.NewReader(line), value)
}

func Write(writer io.Writer, value any) error {
	data, err := json.Marshal(value)
	if err != nil {
		return err
	}
	if len(data)+1 > MaxFrame {
		return errors.New("frame_too_large")
	}
	data = append(data, '\n')
	n, err := writer.Write(data)
	if err == nil && n != len(data) {
		return io.ErrShortWrite
	}
	return err
}

// Decode accepts exactly one closed JSON object per line, with a fixed byte cap.
func Decode(reader io.Reader, value any) error {
	return decodeFrame(reader, value, false)
}

// DecodeCompat accepts exactly one bounded JSON object while ignoring unknown
// additive fields from newer peers.
func DecodeCompat(reader io.Reader, value any) error {
	return decodeFrame(reader, value, true)
}

func decodeFrame(reader io.Reader, value any, allowUnknown bool) error {
	data, err := io.ReadAll(io.LimitReader(reader, MaxFrame+1))
	if err != nil {
		return err
	}
	if len(data) > MaxFrame {
		return errors.New("frame_too_large")
	}
	decoder := json.NewDecoder(bytes.NewReader(data))
	if !allowUnknown {
		decoder.DisallowUnknownFields()
	}
	if err := decoder.Decode(value); err != nil {
		return errors.New("invalid_frame")
	}
	if err := decoder.Decode(new(any)); err != io.EOF {
		return errors.New("invalid_frame")
	}
	return nil
}

// Listen refuses occupied paths; it never removes somebody else's socket.
func Listen(path string) (*net.UnixListener, error) {
	ln, _, err := ListenWithOptions(path, ListenOptions{})
	return ln, err
}

// ListenWithOptions binds a Unix domain socket at path with strict fail-closed
// permissions. By default (empty SocketGroup and 0/0600 SocketMode) it enforces
// a private 0700 parent directory and 0600 same-UID socket. When SocketGroup is
// specified with mode 0660 (or omitted mode, defaulting to 0660), it enforces a
// non-world-accessible parent directory, sets socket group ownership to
// SocketGroup, and sets mode 0660.
func ListenWithOptions(path string, opts ListenOptions) (*net.UnixListener, ListenACL, error) {
	if !filepath.IsAbs(path) || len(path) > 100 {
		return nil, ListenACL{}, fmt.Errorf("invalid_socket_path")
	}
	group := opts.SocketGroup
	mode := opts.SocketMode
	if mode != 0 && mode != 0o600 && mode != 0o660 {
		return nil, ListenACL{}, errors.New("invalid_socket_mode")
	}
	if mode == 0o660 && group == "" {
		return nil, ListenACL{}, errors.New("socket_group_required")
	}
	if group == "" {
		mode = 0o600
	} else if mode == 0 {
		mode = 0o660
	}

	parent, err := os.Lstat(filepath.Dir(path))
	if err != nil || !parent.IsDir() {
		return nil, ListenACL{}, errors.New("socket_directory_not_private")
	}
	if group == "" {
		if parent.Mode().Perm()&0o077 != 0 {
			return nil, ListenACL{}, errors.New("socket_directory_not_private")
		}
	} else {
		// Group-shared socket directory MUST NEVER have world access bits.
		if parent.Mode().Perm()&0o007 != 0 {
			return nil, ListenACL{}, errors.New("socket_directory_not_private")
		}
	}

	var acl ListenACL
	acl.Mode = mode
	if group != "" {
		gid, gerr := ResolveGroupGID(group)
		if gerr != nil {
			return nil, ListenACL{}, gerr
		}
		acl.AllowGroup = mode == 0o660
		acl.GroupName = group
		acl.AllowedGID = gid
	}

	listener, err := net.ListenUnix("unix", &net.UnixAddr{Name: path, Net: "unix"})
	if err != nil {
		return nil, ListenACL{}, err
	}
	if group != "" {
		if err := os.Chown(path, -1, int(acl.AllowedGID)); err != nil {
			listener.Close()
			_ = os.Remove(path)
			return nil, ListenACL{}, err
		}
	}
	if err := os.Chmod(path, mode); err != nil {
		listener.Close()
		_ = os.Remove(path)
		return nil, ListenACL{}, err
	}
	return listener, acl, nil
}
