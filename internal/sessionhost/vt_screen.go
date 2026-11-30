package sessionhost

import (
	"slices"
	"strconv"
	"strings"
	"sync"
	"unicode"
	"unicode/utf8"
)

const (
	vtDefaultRows   = 24
	vtDefaultCols   = 80
	vtMaxDimension  = 2000 // bounds memory for absurd window sizes
	vtMaxScrollback = 200
	vtMaxCSILength  = 256
	vtMaxParam      = 65535
)

// vtCell is one screen cell. r == 0 marks the right half of a wide rune.
type vtCell struct {
	r    rune
	comb string // combining marks attached to r
}

type vtCursor struct {
	x, y     int
	wrapNext bool
}

type vtBuffer struct {
	lines [][]vtCell
	saved vtCursor
}

type vtState uint8

const (
	vtGround vtState = iota
	vtEscape
	vtEscapeInter
	vtCSI
	vtOSC
	vtString
)

// VTScreen is a thread-safe ANSI/VT100/xterm screen model that renders terminal
// output to plain text. Colors and other attributes are discarded.
type VTScreen struct {
	mu         sync.Mutex
	rows, cols int

	primary, alternate vtBuffer
	inAlternate        bool
	cur                vtCursor
	top, bottom        int // scroll region, inclusive
	autowrap           bool
	last               rune // last printed rune, for REP
	scrollback         []string

	// Parser state survives across Write calls.
	state     vtState
	stringEsc bool // ESC seen inside OSC or a control string
	csi       []byte
	utf       []byte
}

// NewVTScreen returns a blank screen; a dimension of zero or less selects 24
// rows or 80 columns.
func NewVTScreen(rows, cols int) *VTScreen {
	if rows <= 0 {
		rows = vtDefaultRows
	}
	if cols <= 0 {
		cols = vtDefaultCols
	}
	s := &VTScreen{rows: min(rows, vtMaxDimension), cols: min(cols, vtMaxDimension)}
	s.reset()
	return s
}

func (s *VTScreen) reset() {
	s.primary = vtBuffer{lines: s.blankLines(s.rows)}
	s.alternate = vtBuffer{lines: s.blankLines(s.rows)}
	s.inAlternate = false
	s.cur = vtCursor{}
	s.top, s.bottom = 0, s.rows-1
	s.autowrap = true
	s.last = 0
	s.scrollback = nil
	s.state, s.stringEsc = vtGround, false
	s.csi, s.utf = s.csi[:0], s.utf[:0]
}

func (s *VTScreen) blankLine() []vtCell {
	line := make([]vtCell, s.cols)
	for i := range line {
		line[i].r = ' '
	}
	return line
}

func (s *VTScreen) blankLines(n int) [][]vtCell {
	lines := make([][]vtCell, n)
	for i := range lines {
		lines[i] = s.blankLine()
	}
	return lines
}

func (s *VTScreen) buffer() *vtBuffer {
	if s.inAlternate {
		return &s.alternate
	}
	return &s.primary
}

// Write feeds terminal output to the screen. Chunks may split runes and escape
// sequences at any byte.
func (s *VTScreen) Write(p []byte) {
	s.mu.Lock()
	defer s.mu.Unlock()
	for _, b := range p {
		s.feed(b)
	}
}

func (s *VTScreen) feed(b byte) {
	if len(s.utf) > 0 {
		if b&0xc0 == 0x80 {
			s.utf = append(s.utf, b)
			if utf8.FullRune(s.utf) {
				r, _ := utf8.DecodeRune(s.utf)
				s.utf = s.utf[:0]
				s.print(r)
			}
			return
		}
		s.utf = s.utf[:0]
		s.print(utf8.RuneError) // truncated rune; b is processed below
	}

	if b == 0x18 || b == 0x1a { // CAN, SUB
		s.state, s.stringEsc = vtGround, false
		return
	}
	if s.state == vtOSC || s.state == vtString {
		// Payloads are discarded without being buffered.
		if s.stringEsc {
			s.stringEsc = false
			s.state = vtEscape
			if b == '\\' {
				s.state = vtGround
				return
			}
			// Any other byte aborts the string and starts a new escape.
		} else {
			if b == 0x1b {
				s.stringEsc = true
			} else if b == 0x07 && s.state == vtOSC {
				s.state = vtGround
			}
			return
		}
	}
	if b == 0x1b {
		s.state = vtEscape
		return
	}
	if b < 0x20 {
		s.control(b) // C0 controls act even inside a sequence
		return
	}
	if b == 0x7f {
		return
	}
	if b >= 0x80 {
		s.state = vtGround
		if b >= 0xc2 && b <= 0xf4 {
			s.utf = append(s.utf, b)
		} else {
			s.print(utf8.RuneError)
		}
		return
	}

	switch s.state {
	case vtGround:
		s.print(rune(b))
	case vtEscape:
		s.escape(b)
	case vtEscapeInter:
		if b >= 0x30 {
			s.state = vtGround // charset designation and similar: ignored
		}
	case vtCSI:
		if b >= 0x40 {
			s.state = vtGround
			if len(s.csi) <= vtMaxCSILength {
				s.dispatchCSI(b)
			}
		} else if len(s.csi) <= vtMaxCSILength {
			s.csi = append(s.csi, b)
		}
	}
}

func (s *VTScreen) control(b byte) {
	switch b {
	case '\r':
		s.cur.x, s.cur.wrapNext = 0, false
	case '\n', '\v', '\f':
		s.lineFeed()
	case '\b':
		if s.cur.x > 0 {
			s.cur.x--
		}
		s.cur.wrapNext = false
	case '\t':
		s.cur.x = min((s.cur.x/8+1)*8, s.cols-1)
		s.cur.wrapNext = false
	}
	// BEL and the remaining controls have no visible effect.
}

func (s *VTScreen) escape(b byte) {
	s.state = vtGround
	switch {
	case b == '[':
		s.state, s.csi = vtCSI, s.csi[:0]
	case b == ']':
		s.state = vtOSC
	case b == 'P' || b == 'X' || b == '^' || b == '_':
		s.state = vtString
	case b >= 0x20 && b <= 0x2f:
		s.state = vtEscapeInter
	case b == '7':
		s.saveCursor()
	case b == '8':
		s.restoreCursor()
	case b == 'c':
		s.reset()
	case b == 'D':
		s.lineFeed()
	case b == 'E':
		s.cur.x = 0
		s.lineFeed()
	case b == 'M': // reverse index
		s.cur.wrapNext = false
		if s.cur.y == s.top {
			s.scrollDown(s.top, s.bottom, 1)
		} else if s.cur.y > 0 {
			s.cur.y--
		}
	}
}

func (s *VTScreen) saveCursor() { s.buffer().saved = s.cur }

func (s *VTScreen) restoreCursor() {
	s.cur = s.buffer().saved
	s.cur.x = min(s.cur.x, s.cols-1)
	s.cur.y = min(s.cur.y, s.rows-1)
}

func (s *VTScreen) dispatchCSI(final byte) {
	body := string(s.csi)
	var private byte
	if body != "" && body[0] >= '<' && body[0] <= '?' {
		private, body = body[0], body[1:]
	}
	// Sequences with intermediate bytes are different commands: ignore them.
	if strings.IndexFunc(body, func(r rune) bool { return r < '0' }) >= 0 {
		return
	}
	var params []int
	for _, field := range strings.Split(body, ";") {
		n, err := strconv.Atoi(field)
		if err != nil || n < 0 {
			n = 0
		}
		params = append(params, min(n, vtMaxParam))
	}
	if private != 0 {
		if private == '?' && (final == 'h' || final == 'l') {
			for _, mode := range params {
				s.setPrivateMode(mode, final == 'h')
			}
		}
		return
	}

	raw := func(i int) int {
		if i < len(params) {
			return params[i]
		}
		return 0
	}
	arg := func(i int) int { return max(raw(i), 1) }
	moveTo := func(y, x int) {
		s.cur.y = max(0, min(y, s.rows-1))
		s.cur.x = max(0, min(x, s.cols-1))
		s.cur.wrapNext = false
	}
	up := func(n int) int {
		limit := 0
		if s.cur.y >= s.top {
			limit = s.top
		}
		return max(s.cur.y-n, limit)
	}
	down := func(n int) int {
		limit := s.rows - 1
		if s.cur.y <= s.bottom {
			limit = s.bottom
		}
		return min(s.cur.y+n, limit)
	}
	inRegion := s.cur.y >= s.top && s.cur.y <= s.bottom

	switch final {
	case 'A':
		moveTo(up(arg(0)), s.cur.x)
	case 'B':
		moveTo(down(arg(0)), s.cur.x)
	case 'C':
		moveTo(s.cur.y, s.cur.x+arg(0))
	case 'D':
		moveTo(s.cur.y, s.cur.x-arg(0))
	case 'E':
		moveTo(down(arg(0)), 0)
	case 'F':
		moveTo(up(arg(0)), 0)
	case 'G', '`':
		moveTo(s.cur.y, arg(0)-1)
	case 'd':
		moveTo(arg(0)-1, s.cur.x)
	case 'H', 'f':
		moveTo(arg(0)-1, arg(1)-1)
	case 'J':
		s.eraseDisplay(raw(0))
	case 'K':
		s.eraseLine(raw(0))
	case 'X':
		s.erase(s.cur.y, s.cur.x, s.cur.x+arg(0))
		s.cur.wrapNext = false
	case 'P':
		line := s.buffer().lines[s.cur.y]
		n := min(arg(0), s.cols-s.cur.x)
		copy(line[s.cur.x:], line[s.cur.x+n:])
		s.erase(s.cur.y, s.cols-n, s.cols)
		s.repairWide(s.cur.y)
		s.cur.wrapNext = false
	case '@':
		line := s.buffer().lines[s.cur.y]
		n := min(arg(0), s.cols-s.cur.x)
		copy(line[s.cur.x+n:], line[s.cur.x:])
		s.erase(s.cur.y, s.cur.x, s.cur.x+n)
		s.repairWide(s.cur.y)
		s.cur.wrapNext = false
	case 'L':
		if inRegion {
			s.scrollDown(s.cur.y, s.bottom, arg(0))
			s.cur.x, s.cur.wrapNext = 0, false
		}
	case 'M':
		if inRegion {
			s.scrollUp(s.cur.y, s.bottom, arg(0), false)
			s.cur.x, s.cur.wrapNext = 0, false
		}
	case 'S':
		s.scrollUp(s.top, s.bottom, arg(0), s.top == 0)
	case 'T':
		s.scrollDown(s.top, s.bottom, arg(0))
	case 'b': // repeat the preceding rune
		if s.last != 0 {
			for range min(arg(0), s.rows*s.cols) {
				s.print(s.last)
			}
		}
	case 's':
		s.saveCursor()
	case 'u':
		s.restoreCursor()
	case 'r':
		top, bottom := arg(0)-1, s.rows-1
		if raw(1) > 0 {
			bottom = min(raw(1), s.rows) - 1
		}
		if top < bottom {
			s.top, s.bottom = top, bottom
			moveTo(0, 0)
		}
	}
	// 'm' (SGR) and unknown finals are discarded.
}

func (s *VTScreen) setPrivateMode(mode int, on bool) {
	switch mode {
	case 7:
		s.autowrap = on
		s.cur.wrapNext = false
	case 47, 1047, 1049:
		if on == s.inAlternate {
			return
		}
		if on {
			if mode == 1049 {
				s.saveCursor()
			}
			s.inAlternate = true
			s.alternate = vtBuffer{lines: s.blankLines(s.rows)}
		} else {
			s.inAlternate = false
			if mode == 1049 {
				s.restoreCursor()
			}
		}
		s.top, s.bottom = 0, s.rows-1
		s.cur.wrapNext = false
	}
}

func (s *VTScreen) lineFeed() {
	s.cur.wrapNext = false
	if s.cur.y == s.bottom {
		s.scrollUp(s.top, s.bottom, 1, s.top == 0)
	} else if s.cur.y < s.rows-1 {
		s.cur.y++
	}
}

// scrollUp shifts lines [top,bottom] up by n. With keep set, lines leaving the
// primary screen are added to the scrollback.
func (s *VTScreen) scrollUp(top, bottom, n int, keep bool) {
	lines := s.buffer().lines
	for range min(n, bottom-top+1) {
		if keep && !s.inAlternate {
			s.pushScrollback(lines[top])
		}
		copy(lines[top:bottom], lines[top+1:bottom+1])
		lines[bottom] = s.blankLine()
	}
}

func (s *VTScreen) scrollDown(top, bottom, n int) {
	lines := s.buffer().lines
	for range min(n, bottom-top+1) {
		copy(lines[top+1:bottom+1], lines[top:bottom])
		lines[top] = s.blankLine()
	}
}

func (s *VTScreen) pushScrollback(line []vtCell) {
	s.scrollback = append(s.scrollback, vtText(line))
	if over := len(s.scrollback) - vtMaxScrollback; over > 0 {
		s.scrollback = slices.Delete(s.scrollback, 0, over)
	}
}

func (s *VTScreen) print(r rune) {
	if r >= 0x80 && r < 0xa0 {
		return // C1 controls
	}
	width := vtRuneWidth(r)
	if width == 0 {
		s.combine(r)
		return
	}
	width = min(width, s.cols)
	if s.autowrap && (s.cur.wrapNext || s.cur.x+width > s.cols) {
		s.cur.x = 0
		s.lineFeed()
	}
	s.cur.x = min(s.cur.x, s.cols-width)
	s.erase(s.cur.y, s.cur.x, s.cur.x+width)
	line := s.buffer().lines[s.cur.y]
	line[s.cur.x] = vtCell{r: r}
	if width == 2 {
		line[s.cur.x+1] = vtCell{}
	}
	s.last = r
	if s.cur.x+width >= s.cols {
		s.cur.x = s.cols - 1
		s.cur.wrapNext = s.autowrap // wrap only when the next rune arrives
	} else {
		s.cur.x += width
		s.cur.wrapNext = false
	}
}

func (s *VTScreen) combine(r rune) {
	x := s.cur.x
	if !s.cur.wrapNext {
		x--
	}
	line := s.buffer().lines[s.cur.y]
	if x > 0 && line[x].r == 0 {
		x--
	}
	if x >= 0 && len(line[x].comb) < 32 {
		line[x].comb += string(r)
	}
}

// erase blanks columns [from,to) of row y, including both halves of any wide
// rune the range touches.
func (s *VTScreen) erase(y, from, to int) {
	line := s.buffer().lines[y]
	from, to = max(from, 0), min(to, s.cols)
	if from >= to {
		return
	}
	if from > 0 && line[from].r == 0 {
		from--
	}
	for to < s.cols && line[to].r == 0 {
		to++
	}
	for x := from; x < to; x++ {
		line[x] = vtCell{r: ' '}
	}
}

// repairWide blanks halves of wide runes separated by a character shift.
func (s *VTScreen) repairWide(y int) {
	line := s.buffer().lines[y]
	for x := 0; x < len(line); x++ {
		switch {
		case line[x].r == 0:
			line[x] = vtCell{r: ' '} // right half without a left half
		case vtRuneWidth(line[x].r) == 2:
			if x+1 < len(line) && line[x+1].r == 0 {
				x++
			} else {
				line[x] = vtCell{r: ' '}
			}
		}
	}
}

func (s *VTScreen) eraseLine(mode int) {
	switch mode {
	case 0:
		s.erase(s.cur.y, s.cur.x, s.cols)
	case 1:
		s.erase(s.cur.y, 0, s.cur.x+1)
	case 2:
		s.erase(s.cur.y, 0, s.cols)
	default:
		return
	}
	s.cur.wrapNext = false
}

func (s *VTScreen) eraseDisplay(mode int) {
	from, to := 0, 0
	switch mode {
	case 0:
		s.eraseLine(0)
		from, to = s.cur.y+1, s.rows
	case 1:
		s.eraseLine(1)
		from, to = 0, s.cur.y
	case 2:
		from, to = 0, s.rows
	case 3:
		s.scrollback = nil
		return
	default:
		return
	}
	for y := from; y < to; y++ {
		s.erase(y, 0, s.cols)
	}
	s.cur.wrapNext = false
}

// Resize changes the screen dimensions without reflowing text. A dimension of
// zero or less is left unchanged.
func (s *VTScreen) Resize(rows, cols int) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if rows <= 0 {
		rows = s.rows
	}
	if cols <= 0 {
		cols = s.cols
	}
	rows, cols = min(rows, vtMaxDimension), min(cols, vtMaxDimension)
	if rows == s.rows && cols == s.cols {
		return
	}
	// The primary cursor is the saved one while the alternate screen is up.
	primaryCursor, alternateCursor := &s.cur, &s.alternate.saved
	if s.inAlternate {
		primaryCursor, alternateCursor = &s.primary.saved, &s.cur
	}
	s.cols = cols
	s.resizeBuffer(&s.primary, primaryCursor, rows, true)
	s.resizeBuffer(&s.alternate, alternateCursor, rows, false)
	s.rows = rows
	s.top, s.bottom = 0, rows-1
	for _, c := range []*vtCursor{&s.cur, &s.primary.saved, &s.alternate.saved} {
		c.x = min(c.x, cols-1)
		c.y = max(0, min(c.y, rows-1))
		c.wrapNext = false
	}
}

func (s *VTScreen) resizeBuffer(b *vtBuffer, cursor *vtCursor, rows int, keep bool) {
	// Shrinking keeps the cursor line visible by dropping lines from the top.
	if over := cursor.y - (rows - 1); over > 0 {
		if keep {
			for _, line := range b.lines[:over] {
				s.pushScrollback(line)
			}
		}
		b.lines = b.lines[over:]
		cursor.y -= over
	}
	lines := s.blankLines(rows)
	for y := range min(rows, len(b.lines)) {
		n := copy(lines[y], b.lines[y])
		if n > 0 && vtRuneWidth(lines[y][n-1].r) == 2 &&
			(n == len(lines[y]) || lines[y][n].r != 0) {
			lines[y][n-1] = vtCell{r: ' '} // wide rune cut in half
		}
	}
	b.lines = lines
}

// Size reports the screen dimensions.
func (s *VTScreen) Size() (rows, cols int) {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.rows, s.cols
}

// PlainText returns the scrollback and screen lines, right-trimmed, without
// trailing empty lines. While the alternate screen is active only that screen
// is returned, so stale primary-screen prompts cannot appear above it.
func (s *VTScreen) PlainText() string {
	s.mu.Lock()
	defer s.mu.Unlock()
	var lines []string
	if !s.inAlternate {
		lines = append(lines, s.scrollback...)
	}
	for _, line := range s.buffer().lines {
		lines = append(lines, vtText(line))
	}
	for len(lines) > 0 && lines[len(lines)-1] == "" {
		lines = lines[:len(lines)-1]
	}
	return strings.Join(lines, "\n")
}

func vtText(line []vtCell) string {
	var b strings.Builder
	for _, c := range line {
		if c.r != 0 {
			b.WriteRune(c.r)
			b.WriteString(c.comb)
		}
	}
	return strings.TrimRight(b.String(), " ")
}

// vtRuneWidth approximates the East Asian Width and emoji presentation rules
// for the ranges commonly seen in terminal interfaces.
func vtRuneWidth(r rune) int {
	switch {
	case r < 0x300:
		return 1
	case unicode.In(r, unicode.Mn, unicode.Me, unicode.Cf):
		return 0
	case r >= 0x1100 && r <= 0x115f,
		r >= 0x2e80 && r <= 0x303e,
		r >= 0x3041 && r <= 0x33ff,
		r >= 0x3400 && r <= 0x4dbf,
		r >= 0x4e00 && r <= 0x9fff,
		r >= 0xa000 && r <= 0xa4cf,
		r >= 0xac00 && r <= 0xd7a3,
		r >= 0xf900 && r <= 0xfaff,
		r >= 0xfe30 && r <= 0xfe4f,
		r >= 0xff00 && r <= 0xff60,
		r >= 0xffe0 && r <= 0xffe6,
		r >= 0x1f300 && r <= 0x1f64f,
		r >= 0x1f900 && r <= 0x1f9ff,
		r >= 0x20000 && r <= 0x3fffd,
		r == 0x2705, r == 0x274c, r == 0x2b50:
		return 2
	}
	return 1
}
