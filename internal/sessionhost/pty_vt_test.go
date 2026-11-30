//go:build darwin || linux

package sessionhost_test

import (
	"bytes"
	"errors"
	"io"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"sync"
	"syscall"
	"testing"
	"time"

	"github.com/relux-works/haligward-sanctuary/internal/sessionhost"
)

type ptyOutput struct {
	mu   sync.Mutex
	buf  bytes.Buffer
	done chan struct{} // closed when the master reports EOF or an error
}

func drainPTY(master io.Reader) *ptyOutput {
	o := &ptyOutput{done: make(chan struct{})}
	go func() {
		defer close(o.done)
		chunk := make([]byte, 1024)
		for {
			n, err := master.Read(chunk)
			o.mu.Lock()
			o.buf.Write(chunk[:n])
			o.mu.Unlock()
			if err != nil {
				return
			}
		}
	}()
	return o
}

func (o *ptyOutput) String() string {
	o.mu.Lock()
	defer o.mu.Unlock()
	return o.buf.String()
}

func (o *ptyOutput) waitFor(t *testing.T, want string) {
	t.Helper()
	deadline := time.Now().Add(10 * time.Second)
	for !strings.Contains(o.String(), want) {
		if time.Now().After(deadline) {
			t.Fatalf("timed out waiting for %q in %q", want, o.String())
		}
		time.Sleep(5 * time.Millisecond)
	}
}

// Proves, on a real PTY of the host platform: sizing, terminal detection, the
// raw/restore termios round trip, and a /bin/sh child with a controlling
// terminal, two-way I/O, a closed parent-side slave, EOF after exit and the
// documented refusals on non-terminals and bad commands.
func TestPTYOpenSpawnResizeAndRawTermios(t *testing.T) {
	master, slave, err := sessionhost.OpenPTY(0, 0)
	if err != nil {
		t.Fatal(err)
	}
	defer master.Close()
	defer slave.Close()

	checkSize := func(rows, cols uint16) {
		t.Helper()
		r, c, err := sessionhost.GetWinSize(slave.Fd())
		if err != nil || r != rows || c != cols {
			t.Fatalf("GetWinSize = %d,%d,%v; want %d,%d", r, c, err, rows, cols)
		}
	}
	checkSize(24, 80)
	if err := sessionhost.SetWinSize(master.Fd(), 40, 132); err != nil {
		t.Fatal(err)
	}
	checkSize(40, 132)
	if !sessionhost.IsTerminal(slave.Fd()) {
		t.Fatal("slave is not a terminal")
	}

	// Each MakeRaw returns the state it found, which makes states observable.
	snapshot := func() *sessionhost.TermState {
		t.Helper()
		state, err := sessionhost.MakeRaw(slave.Fd())
		if err != nil {
			t.Fatal(err)
		}
		return state
	}
	lflag := func(s *sessionhost.TermState) uint64 {
		return reflect.ValueOf(s).Elem().Field(0).FieldByName("Lflag").Uint()
	}
	const cooked = uint64(syscall.ECHO | syscall.ICANON | syscall.ISIG)
	original := snapshot()
	raw := snapshot()
	if lflag(original)&cooked != cooked || lflag(raw)&cooked != 0 {
		t.Fatalf("lflag original=%#x raw=%#x", lflag(original), lflag(raw))
	}
	if err := sessionhost.RestoreTerm(slave.Fd(), original); err != nil {
		t.Fatal(err)
	}
	restored := snapshot()
	if !reflect.DeepEqual(original, restored) {
		t.Fatalf("restored termios differs:\n%+v\n%+v", original, restored)
	}
	if err := sessionhost.RestoreTerm(slave.Fd(), original); err != nil {
		t.Fatal(err)
	}
	if err := sessionhost.RestoreTerm(slave.Fd(), nil); err != nil {
		t.Fatalf("nil restore: %v", err)
	}

	plain, err := os.CreateTemp(t.TempDir(), "plain")
	if err != nil {
		t.Fatal(err)
	}
	defer plain.Close()
	if sessionhost.IsTerminal(plain.Fd()) {
		t.Fatal("regular file reported as terminal")
	}
	if state, err := sessionhost.MakeRaw(plain.Fd()); err == nil || state != nil {
		t.Fatalf("MakeRaw on a file = %v, %v", state, err)
	}
	if _, _, err := sessionhost.GetWinSize(plain.Fd()); err == nil {
		t.Fatal("GetWinSize on a file succeeded")
	}
	for _, command := range [][]string{nil, {""}, {filepath.Join(t.TempDir(), "missing")}} {
		m, c, err := sessionhost.StartPTYCommand("", command, nil, 0, 0)
		if err == nil || m != nil || c != nil {
			t.Fatalf("StartPTYCommand(%q) = %v, %v, %v", command, m, c, err)
		}
	}

	dir, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	script := `: </dev/tty && [ -t 0 ] && [ -t 1 ] && [ -t 2 ] && echo has-tty; stty size; pwd -P; echo ready; read line; echo "got:$line:$TERM:$COLORTERM"`
	for _, tc := range []struct {
		env  []string
		want string
	}{
		{[]string{"PATH=/usr/bin:/bin"}, "got:ping:xterm-256color:truecolor"},
		{[]string{"PATH=/usr/bin:/bin", "TERM=vt100", "COLORTERM=24bit"}, "got:ping:vt100:24bit"},
	} {
		child, cmd, err := sessionhost.StartPTYCommand(dir, []string{"/bin/sh", "-c", script}, tc.env, 30, 100)
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() {
			_ = child.Close()
			if cmd.ProcessState == nil {
				_ = cmd.Process.Kill()
				_ = cmd.Wait()
			}
		})
		// Checked directly: EOF alone would not show it on every platform.
		if _, err := cmd.Stdin.(*os.File).Stat(); !errors.Is(err, os.ErrClosed) {
			t.Fatalf("parent still holds the slave: %v", err)
		}
		out := drainPTY(child)
		out.waitFor(t, "ready")
		for _, want := range []string{"has-tty", "30 100", dir} {
			if !strings.Contains(out.String(), want) {
				t.Fatalf("missing %q in %q", want, out.String())
			}
		}
		if _, err := child.Write([]byte("ping\r")); err != nil {
			t.Fatal(err)
		}
		out.waitFor(t, tc.want)
		select {
		case <-out.done:
		case <-time.After(10 * time.Second):
			t.Fatal("no EOF from master after child output")
		}
		if err := cmd.Wait(); err != nil {
			t.Fatalf("child exit: %v", err)
		}
	}
}

// Proves exact retention before wrap, and that after wrap the replay starts at
// a line boundary outside escape sequences (empty when no such boundary).
func TestRingBufferWrapLineAlignment(t *testing.T) {
	for _, tc := range []struct {
		name     string
		capacity int
		writes   []string
		want     string
	}{
		{"unwrapped partial line", 16, []string{"abc", "\ndef"}, "abc\ndef"},
		{"exactly full", 8, []string{"abc\ndefg"}, "abc\ndefg"},
		{"wrapped mid line", 10, []string{"first\n", "second\n", "x"}, "second\nx"},
		{"wrapped on boundary", 8, []string{"old\n", "abc\ndef\n"}, "abc\ndef\n"},
		{"single oversized write", 6, []string{"0123456789\nab\n"}, "ab\n"},
		{"cut inside CSI", 9, []string{"\x1b[31mred\nok\n"}, "ok\n"},
		{"newline inside CSI", 8, []string{"\x1b[3\n1mx\nok\n"}, "ok\n"},
		{"newline inside OSC", 12, []string{"\x1b]0;ti\ntle\x07z\nok\n"}, "ok\n"},
		{"newline inside DCS", 12, []string{"\x1bPqq\nrr\x1b\\z\nok\n"}, "ok\n"},
		{"no boundary", 4, []string{"abcdefgh"}, ""},
	} {
		ring := sessionhost.NewRingBuffer(tc.capacity)
		for _, w := range tc.writes {
			ring.Write([]byte(w))
		}
		if got := string(ring.Bytes()); got != tc.want {
			t.Errorf("%s: Bytes() = %q, want %q", tc.name, got, tc.want)
		}
	}

	ring := sessionhost.NewRingBuffer(0)
	data := bytes.Repeat([]byte("a"), 256<<10)
	ring.Write(data)
	got := ring.Bytes()
	if !bytes.Equal(got, data) {
		t.Fatalf("default capacity retained %d bytes", len(got))
	}
	got[0] = 'z'
	if ring.Bytes()[0] != 'a' {
		t.Fatal("Bytes() exposes internal storage")
	}
	ring.Write([]byte("\nz"))
	if got := string(ring.Bytes()); got != "z" {
		t.Fatalf("after exceeding default capacity: %d bytes", len(got))
	}
}

// Proves the chord is detected whole or split, every other input (including
// mouse reports) is forwarded unchanged, and unknown key specs are refused.
func TestDetachFilter(t *testing.T) {
	for spec, want := range map[string]byte{"": 0x1d, "ctrl-]": 0x1d, "ctrl-b": 0x02, "ctrl-a": 0x01, `ctrl-\`: 0x1c, "none": 0, "off": 0} {
		prefix, enabled, err := sessionhost.ParseDetachKey(spec)
		if err != nil || prefix != want || enabled != (want != 0) {
			t.Errorf("ParseDetachKey(%q) = %#x,%v,%v", spec, prefix, enabled, err)
		}
	}
	for _, spec := range []string{"ctrl-x", "CTRL-B", "d", " "} {
		prefix, enabled, err := sessionhost.ParseDetachKey(spec)
		if err == nil || err.Error() != "invalid_detach_key" || enabled || prefix != 0 {
			t.Errorf("ParseDetachKey(%q) = %#x,%v,%v", spec, prefix, enabled, err)
		}
	}

	mouse := "\x1b[<64;10;5M\x1b[M`!!d\r\x03"
	for _, tc := range []struct {
		name     string
		spec     string
		reads    []string
		want     string
		detached bool
	}{
		{"single read", "", []string{"ab\x1ddtail"}, "ab", true},
		{"uppercase", "", []string{"\x1dD"}, "", true},
		{"split reads", "", []string{"ab\x1d", "", "dz"}, "ab", true},
		{"literal prefix", "", []string{"a\x1d\x1db"}, "a\x1db", false},
		{"literal split, then d", "", []string{"\x1d", "\x1dd"}, "\x1dd", false},
		{"other byte", "", []string{"\x1dx"}, "\x1dx", false},
		{"other byte split", "", []string{"\x1d", "x"}, "\x1dx", false},
		{"mouse and keys", "", []string{mouse}, mouse, false},
		{"ctrl-b", "ctrl-b", []string{"\x1dd\x02", "d"}, "\x1dd", true},
		{"none", "none", []string{"\x1dd\x00d", "\x1d"}, "\x1dd\x00d\x1d", false},
	} {
		prefix, enabled, err := sessionhost.ParseDetachKey(tc.spec)
		if err != nil {
			t.Fatal(err)
		}
		filter := sessionhost.NewDetachFilter(prefix, enabled)
		var got []byte
		detached := false
		for _, read := range tc.reads {
			forward, d := filter.Feed([]byte(read))
			got = append(got, forward...)
			detached = detached || d
		}
		if string(got) != tc.want || detached != tc.detached {
			t.Errorf("%s: forward=%q detached=%v, want %q %v", tc.name, got, detached, tc.want, tc.detached)
		}
	}
}

// Proves, for the listed sequences, that rendering is identical when fed whole
// or byte by byte, leaks no escapes or OSC payloads, and yields the expected
// IsTmuxInputReady verdicts. It is not a full xterm conformance claim.
func TestVTScreenANSIStrippingAndPromptCapture(t *testing.T) {
	render := func(t *testing.T, rows, cols int, input string) string {
		t.Helper()
		whole := sessionhost.NewVTScreen(rows, cols)
		whole.Write([]byte(input))
		split := sessionhost.NewVTScreen(rows, cols)
		for i := range len(input) {
			split.Write([]byte{input[i]})
		}
		got := whole.PlainText()
		if other := split.PlainText(); other != got {
			t.Fatalf("byte-wise feed differs: %q vs %q", other, got)
		}
		return got
	}
	for _, tc := range []struct {
		name       string
		rows, cols int
		in, want   string
	}{
		{"sgr", 0, 0, "\x1b[1;38;2;10;20;30mred\x1b[0m \x1b[38:5:1mx\x1b[m", "red x"},
		{"osc and strings", 0, 0, "\x1b]0;title\x07a\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\\x1bPsecret\x1b\\b", "alinkb"},
		{"cr overwrite", 0, 0, "loading...\rdone\x1b[K", "done"},
		{"positioning", 5, 20, "\x1b[3;5Hmid\x1b[1;1Htop\x1b[2B\x1b[1Gl\x1b[5;1fend", "top\n\nl   mid\n\nend"},
		{"relative moves", 4, 20, "abc\x1b[2DZ\x1b[CY\x1b[Ex\x1b[Fq\x1b[4Gk", "qZck\nx"},
		{"unicode", 0, 0, "Привет ❯ › ─── │ ⠋⠙⠹", "Привет ❯ › ─── │ ⠋⠙⠹"},
		{"combining and wide", 2, 6, "и\u0306 世界!x", "и\u0306 世界\n!x"},
		{"controls", 0, 0, "ab\bc\td\x07", "ac      d"},
		{"edit chars", 0, 20, "abcdef\r\x1b[2P\x1b[1@_\x1b[3G\x1b[2X", "_c  f"},
		{"edit lines", 4, 10, "a\r\nb\r\nc\x1b[2;1H\x1b[L-\x1b[1;1H\x1b[M", "-\nb\nc"},
		{"erase", 3, 10, "one\r\ntwo\r\nsix\x1b[2;2H\x1b[1J\x1b[3;2H\x1b[J", "\n  o\ns"},
		{"save restore", 0, 20, "ab\x1b7\x1b[5Cz\x1b8c\x1b[s\x1b[3;3H\x1b[uD", "abcD   z"},
		{"private csi ignored", 0, 0, "ab\x1b[s\x1b[?u\x1b[<u\x1b[>4;2mcd", "abcd"},
		{"scroll region", 4, 10, "head\x1b[2;3r\x1b[2;1Ha\r\nb\r\nc\x1b[4;1Hfoot", "head\nb\nc\nfoot"},
		{"scrollback", 2, 10, "1\r\n2\r\n3\r\n4", "1\n2\n3\n4"},
		{"erase scrollback", 2, 10, "1\r\n2\r\n3\x1b[3J", "2\n3"},
		{"alternate hides primary", 3, 10, "main\x1b[?1049h\x1b[Halt", "alt"},
		{"alternate restores", 3, 10, "main\x1b[?1049h\x1b[2J\x1b[3;3Hx\x1b[?1049l!", "main!"},
		{"mode 47", 3, 10, "m\x1b[?47halt\x1b[?47l", "m"},
		{"reset", 2, 10, "1\r\n2\r\n3\x1bcnew", "new"},
		{"charset and cancel", 0, 0, "\x1b(Ba\x1b[3\x18b\x1b]x\x18c", "abc"},
		{"invalid utf8", 0, 0, "a\xff\xe2b", "a��b"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			if got := render(t, tc.rows, tc.cols, tc.in); got != tc.want {
				t.Errorf("PlainText() = %q, want %q", got, tc.want)
			}
		})
	}

	rule := strings.Repeat("─", 40)
	for _, prompt := range []string{"❯", "›", ">"} {
		base := "\x1b]0;busy esc to interrupt\x07\x1b[32mДобро пожаловать\x1b[0m\r\n" + rule + "\r\n\x1b[1m" + prompt + "\x1b[0m "
		footer := "\r\n\r\n"
		if prompt != "›" {
			footer = "\r\n" + rule
		}
		back := "\x1b[3;3H"
		for _, tc := range []struct {
			input, reason string
			ready         bool
		}{
			{base + footer + back, "input_empty", true},
			{base + footer + back + "черновик человека", "user_typing", false},
		} {
			text := render(t, 10, 60, tc.input)
			if strings.ContainsRune(text, '\x1b') || strings.Contains(text, "busy") {
				t.Fatalf("escape or title leaked: %q", text)
			}
			ready, reason := sessionhost.IsTmuxInputReady(text)
			if ready != tc.ready || reason != tc.reason {
				t.Errorf("prompt %s: IsTmuxInputReady = %v,%q, want %v,%q in %q", prompt, ready, reason, tc.ready, tc.reason, text)
			}
		}
	}

	screen := sessionhost.NewVTScreen(-1, 0)
	if r, c := screen.Size(); r != 24 || c != 80 {
		t.Fatalf("default size = %d,%d", r, c)
	}
	for i := range 500 {
		screen.Write([]byte(strings.Repeat("x", i%3+1) + "\r\n"))
	}
	// 200 scrollback lines plus 23 non-empty screen lines.
	if n := len(strings.Split(screen.PlainText(), "\n")); n != 223 {
		t.Fatalf("retained %d lines", n)
	}
	screen.Write([]byte("\x1b[2J\x1b[3J\x1b[H0123456789\r\nkeep"))
	screen.Resize(1, 6)
	screen.Resize(0, -1)
	if r, c := screen.Size(); r != 1 || c != 6 {
		t.Fatalf("size after resize = %d,%d", r, c)
	}
	if got := screen.PlainText(); got != "0123456789\nkeep" {
		t.Fatalf("after shrink: %q", got)
	}
	screen.Resize(3, 20)
	screen.Write([]byte("!"))
	if got := screen.PlainText(); got != "0123456789\nkeep!" {
		t.Fatalf("after grow: %q", got)
	}

	// Hostile parameters and tiny screens must neither panic nor hang.
	tiny := sessionhost.NewVTScreen(1, 1)
	tiny.Write([]byte("世a\x1b[999999999999C\x1b[99999@\x1b[99999P\x1b[99999L\x1b[99999M\x1b[99999S\x1b[99999T\x1b[99999bz\x1b[9;9r\x1b[" + strings.Repeat("1;", 5000) + "H"))
	var wg sync.WaitGroup
	for range 4 {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for i := range 50 {
				tiny.Write([]byte("a\r\n"))
				tiny.Resize(i%3+1, i%5+1)
				_ = tiny.PlainText()
			}
		}()
	}
	wg.Wait()
}
