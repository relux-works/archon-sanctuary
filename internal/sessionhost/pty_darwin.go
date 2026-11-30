//go:build darwin

package sessionhost

import (
	"bytes"
	"errors"
	"fmt"
	"os"
	"syscall"
	"unsafe"
)

func ptyIoctl(fd, request uintptr, arg unsafe.Pointer) error {
	if _, _, errno := syscall.Syscall(syscall.SYS_IOCTL, fd, request, uintptr(arg)); errno != 0 {
		return errno
	}
	return nil
}

// OpenPTY allocates a pseudo-terminal pair with the given size; a zero
// dimension selects 24 rows or 80 columns.
func OpenPTY(rows, cols uint16) (master *os.File, slave *os.File, err error) {
	master, err = os.OpenFile("/dev/ptmx", os.O_RDWR|syscall.O_CLOEXEC, 0)
	if err != nil {
		return nil, nil, err
	}
	defer func() {
		if err != nil {
			if slave != nil {
				_ = slave.Close()
			}
			_ = master.Close()
			master, slave = nil, nil
		}
	}()
	if err = ptyIoctl(master.Fd(), syscall.TIOCPTYGRANT, nil); err != nil {
		return master, nil, fmt.Errorf("pty grant: %w", err)
	}
	if err = ptyIoctl(master.Fd(), syscall.TIOCPTYUNLK, nil); err != nil {
		return master, nil, fmt.Errorf("pty unlock: %w", err)
	}
	var name [128]byte // size encoded in TIOCPTYGNAME
	if err = ptyIoctl(master.Fd(), syscall.TIOCPTYGNAME, unsafe.Pointer(&name[0])); err != nil {
		return master, nil, fmt.Errorf("pty name: %w", err)
	}
	end := bytes.IndexByte(name[:], 0)
	if end <= 0 {
		return master, nil, errors.New("pty name: not terminated")
	}
	slave, err = os.OpenFile(string(name[:end]), os.O_RDWR|syscall.O_NOCTTY|syscall.O_CLOEXEC, 0)
	if err != nil {
		return master, nil, err
	}
	if rows == 0 {
		rows = 24
	}
	if cols == 0 {
		cols = 80
	}
	if err = SetWinSize(master.Fd(), rows, cols); err != nil {
		return master, slave, fmt.Errorf("pty size: %w", err)
	}
	return master, slave, nil
}

type ptyWinsize struct {
	row, col, xpixel, ypixel uint16
}

// SetWinSize sets the window size of the terminal on fd.
func SetWinSize(fd uintptr, rows, cols uint16) error {
	ws := ptyWinsize{row: rows, col: cols}
	return ptyIoctl(fd, syscall.TIOCSWINSZ, unsafe.Pointer(&ws))
}

// GetWinSize reports the window size of the terminal on fd.
func GetWinSize(fd uintptr) (rows, cols uint16, err error) {
	var ws ptyWinsize
	if err := ptyIoctl(fd, syscall.TIOCGWINSZ, unsafe.Pointer(&ws)); err != nil {
		return 0, 0, err
	}
	return ws.row, ws.col, nil
}

// IsTerminal reports whether fd refers to a terminal.
func IsTerminal(fd uintptr) bool {
	var t syscall.Termios
	return ptyIoctl(fd, syscall.TIOCGETA, unsafe.Pointer(&t)) == nil
}

// MakeRaw puts the terminal on fd into raw mode (cfmakeraw) and returns its
// previous state.
func MakeRaw(fd uintptr) (*TermState, error) {
	var t syscall.Termios
	if err := ptyIoctl(fd, syscall.TIOCGETA, unsafe.Pointer(&t)); err != nil {
		return nil, err
	}
	state := &TermState{termios: t}
	t.Iflag &^= syscall.IGNBRK | syscall.BRKINT | syscall.PARMRK | syscall.ISTRIP |
		syscall.INLCR | syscall.IGNCR | syscall.ICRNL | syscall.IXON
	t.Oflag &^= syscall.OPOST
	t.Lflag &^= syscall.ECHO | syscall.ECHONL | syscall.ICANON | syscall.ISIG | syscall.IEXTEN
	t.Cflag &^= syscall.CSIZE | syscall.PARENB
	t.Cflag |= syscall.CS8
	t.Cc[syscall.VMIN] = 1
	t.Cc[syscall.VTIME] = 0
	if err := ptyIoctl(fd, syscall.TIOCSETA, unsafe.Pointer(&t)); err != nil {
		return nil, err
	}
	return state, nil
}

// RestoreTerm restores a state returned by MakeRaw; a nil state is a no-op.
func RestoreTerm(fd uintptr, state *TermState) error {
	if state == nil {
		return nil
	}
	t := state.termios
	return ptyIoctl(fd, syscall.TIOCSETA, unsafe.Pointer(&t))
}
