//! Minimal ANSI/VT screen model producing a plain-text `CaptureScreen` for the
//! `IsInputReady` classifier. Handles printable UTF-8, CR/LF/BS/TAB, CSI cursor
//! motion and erase sequences; SGR, modes and OSC are consumed and ignored.

#[derive(Clone, Copy, PartialEq, Eq)]
enum Parse {
    Ground,
    Escape,
    Csi,
    Osc,
    OscEscape,
    Charset,
}

pub(crate) struct Screen {
    rows: usize,
    cols: usize,
    grid: Vec<Vec<char>>,
    row: usize,
    col: usize,
    state: Parse,
    params: Vec<u8>,
    utf8: Vec<u8>,
    saved: (usize, usize),
}

impl Screen {
    pub(crate) fn new(rows: u16, cols: u16) -> Self {
        let rows = usize::from(rows.max(2));
        let cols = usize::from(cols.max(10));
        Self {
            rows,
            cols,
            grid: vec![vec![' '; cols]; rows],
            row: 0,
            col: 0,
            state: Parse::Ground,
            params: Vec::new(),
            utf8: Vec::new(),
            saved: (0, 0),
        }
    }

    pub(crate) fn resize(&mut self, rows: u16, cols: u16) {
        let rows = usize::from(rows.max(2));
        let cols = usize::from(cols.max(10));
        for line in &mut self.grid {
            line.resize(cols, ' ');
        }
        while self.grid.len() > rows {
            self.grid.remove(0);
        }
        while self.grid.len() < rows {
            self.grid.push(vec![' '; cols]);
        }
        self.rows = rows;
        self.cols = cols;
        self.row = self.row.min(rows - 1);
        self.col = self.col.min(cols - 1);
    }

    pub(crate) fn text(&self) -> String {
        let mut lines: Vec<String> = self
            .grid
            .iter()
            .map(|l| l.iter().collect::<String>().trim_end().to_owned())
            .collect();
        while lines.last().is_some_and(|l| l.is_empty()) {
            lines.pop();
        }
        lines.join("\n")
    }

    fn scroll_up(&mut self) {
        self.grid.remove(0);
        self.grid.push(vec![' '; self.cols]);
    }

    fn line_feed(&mut self) {
        if self.row.saturating_add(1) >= self.rows {
            self.scroll_up();
        } else {
            self.row += 1;
        }
    }

    fn put(&mut self, ch: char) {
        if self.col >= self.cols {
            self.col = 0;
            self.line_feed();
        }
        self.row = self.row.min(self.rows.saturating_sub(1));
        if let Some(cell) = self.grid.get_mut(self.row).and_then(|l| l.get_mut(self.col)) {
            *cell = ch;
        }
        // `col == cols` is the pending-wrap position; never beyond it.
        self.col = self.col.saturating_add(1).min(self.cols);
    }

    /// Clamps the cursor into the grid after any cursor motion (`col` and
    /// `row` always address a real cell afterwards).
    fn clamp_cursor(&mut self) {
        self.row = self.row.min(self.rows.saturating_sub(1));
        self.col = self.col.min(self.cols.saturating_sub(1));
    }

    /// CSI parameters; an all-digit value that overflows `usize` saturates to
    /// `usize::MAX` (all cursor arithmetic below is saturating).
    fn params(&self) -> Vec<usize> {
        let text = String::from_utf8_lossy(&self.params);
        text.trim_start_matches(['?', '>', '='])
            .split(';')
            .map(|p| {
                let digits: &str = p.split(':').next().unwrap_or("");
                if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                    digits.parse::<usize>().unwrap_or(usize::MAX)
                } else {
                    0
                }
            })
            .collect()
    }

    fn clear(line: &mut [char], from: usize, to: usize) {
        let to = to.min(line.len());
        let from = from.min(to);
        line[from..to].iter_mut().for_each(|c| *c = ' ');
    }

    fn csi(&mut self, final_byte: u8) {
        let params = self.params();
        let p = |i: usize, default: usize| -> usize {
            match params.get(i).copied() {
                Some(0) | None => default,
                Some(v) => v,
            }
        };
        let last_row = self.rows.saturating_sub(1);
        let last_col = self.cols.saturating_sub(1);
        // Erase/insert operations act on the cursor cell; a pending wrap
        // (`col == cols`) addresses the last column.
        let row = self.row.min(last_row);
        let col = self.col.min(self.cols);
        match final_byte {
            b'A' => self.row = self.row.saturating_sub(p(0, 1)),
            b'B' | b'e' => self.row = self.row.saturating_add(p(0, 1)),
            b'C' | b'a' => self.col = self.col.saturating_add(p(0, 1)),
            b'D' => self.col = self.col.saturating_sub(p(0, 1)),
            b'E' => {
                self.row = self.row.saturating_add(p(0, 1));
                self.col = 0;
            }
            b'F' => {
                self.row = self.row.saturating_sub(p(0, 1));
                self.col = 0;
            }
            b'G' | b'`' => self.col = p(0, 1).saturating_sub(1),
            b'd' => self.row = p(0, 1).saturating_sub(1),
            b'H' | b'f' => {
                self.row = p(0, 1).saturating_sub(1);
                self.col = p(1, 1).saturating_sub(1);
            }
            b'J' => {
                let mode = params.first().copied().unwrap_or(0);
                match mode {
                    0 => {
                        for (i, line) in self.grid.iter_mut().enumerate() {
                            match i.cmp(&row) {
                                std::cmp::Ordering::Less => {}
                                std::cmp::Ordering::Equal => Self::clear(line, col, usize::MAX),
                                std::cmp::Ordering::Greater => Self::clear(line, 0, usize::MAX),
                            }
                        }
                    }
                    1 => {
                        for (i, line) in self.grid.iter_mut().enumerate() {
                            match i.cmp(&row) {
                                std::cmp::Ordering::Less => Self::clear(line, 0, usize::MAX),
                                std::cmp::Ordering::Equal => {
                                    Self::clear(line, 0, col.saturating_add(1));
                                }
                                std::cmp::Ordering::Greater => {}
                            }
                        }
                    }
                    _ => {
                        for line in &mut self.grid {
                            Self::clear(line, 0, usize::MAX);
                        }
                    }
                }
            }
            b'K' => {
                let mode = params.first().copied().unwrap_or(0);
                if let Some(line) = self.grid.get_mut(row) {
                    match mode {
                        0 => Self::clear(line, col, usize::MAX),
                        1 => Self::clear(line, 0, col.saturating_add(1)),
                        _ => Self::clear(line, 0, usize::MAX),
                    }
                }
            }
            b'X' => {
                let n = p(0, 1);
                if let Some(line) = self.grid.get_mut(row) {
                    Self::clear(line, col, col.saturating_add(n));
                }
            }
            b'P' => {
                let cols = self.cols;
                if let Some(line) = self.grid.get_mut(row) {
                    let col = col.min(line.len());
                    let n = p(0, 1).min(line.len().saturating_sub(col));
                    line.drain(col..col.saturating_add(n));
                    line.resize(cols, ' ');
                }
            }
            b'@' => {
                let cols = self.cols;
                if let Some(line) = self.grid.get_mut(row) {
                    let col = col.min(line.len());
                    let n = p(0, 1).min(cols.saturating_sub(col));
                    for _ in 0..n {
                        line.insert(col, ' ');
                    }
                    line.truncate(cols);
                }
            }
            b'L' => {
                for _ in 0..p(0, 1).min(self.rows.saturating_sub(row)) {
                    self.grid.pop();
                    self.grid.insert(row, vec![' '; self.cols]);
                }
            }
            b'M' => {
                for _ in 0..p(0, 1).min(self.rows.saturating_sub(row)) {
                    if row < self.grid.len() {
                        self.grid.remove(row);
                    }
                    self.grid.push(vec![' '; self.cols]);
                }
            }
            b'S' => {
                for _ in 0..p(0, 1).min(self.rows) {
                    self.scroll_up();
                }
            }
            b's' => self.saved = (row, self.col.min(last_col)),
            b'u' => {
                self.row = self.saved.0;
                self.col = self.saved.1;
            }
            _ => return,
        }
        if !matches!(final_byte, b'J' | b'K' | b'X' | b'P' | b'@' | b'L' | b'M' | b'S' | b's') {
            self.clamp_cursor();
        }
    }

    pub(crate) fn feed(&mut self, data: &[u8]) {
        for &byte in data {
            match self.state {
                Parse::Ground => self.ground(byte),
                Parse::Escape => {
                    self.state = Parse::Ground;
                    match byte {
                        b'[' => {
                            self.params.clear();
                            self.state = Parse::Csi;
                        }
                        b']' | b'P' | b'_' | b'^' => self.state = Parse::Osc,
                        b'(' | b')' | b'*' | b'+' => self.state = Parse::Charset,
                        b'7' => {
                            self.saved = (
                                self.row.min(self.rows.saturating_sub(1)),
                                self.col.min(self.cols.saturating_sub(1)),
                            );
                        }
                        b'8' => {
                            self.row = self.saved.0;
                            self.col = self.saved.1;
                            self.clamp_cursor();
                        }
                        b'D' => self.line_feed(),
                        b'E' => {
                            self.col = 0;
                            self.line_feed();
                        }
                        b'M' => self.row = self.row.saturating_sub(1),
                        b'c' => *self = Self::new(self.rows as u16, self.cols as u16),
                        _ => {}
                    }
                }
                Parse::Charset => self.state = Parse::Ground,
                Parse::Csi => {
                    if (0x40..=0x7e).contains(&byte) {
                        self.csi(byte);
                        self.state = Parse::Ground;
                    } else if self.params.len() < 64 {
                        self.params.push(byte);
                    }
                }
                Parse::Osc => match byte {
                    0x07 => self.state = Parse::Ground,
                    0x1b => self.state = Parse::OscEscape,
                    _ => {}
                },
                Parse::OscEscape => {
                    self.state = if byte == b'\\' {
                        Parse::Ground
                    } else {
                        Parse::Osc
                    }
                }
            }
        }
    }

    fn ground(&mut self, byte: u8) {
        match byte {
            0x1b => {
                self.utf8.clear();
                self.state = Parse::Escape;
            }
            b'\r' => self.col = 0,
            b'\n' | 0x0b | 0x0c => self.line_feed(),
            0x08 => {
                self.col = self.col.saturating_sub(1);
                self.clamp_cursor();
            }
            b'\t' => {
                self.col = (self.col / 8).saturating_add(1).saturating_mul(8);
                self.clamp_cursor();
            }
            0x00..=0x1f | 0x7f => {}
            0x20..=0x7e => {
                self.utf8.clear();
                self.put(char::from(byte));
            }
            _ => {
                self.utf8.push(byte);
                match std::str::from_utf8(&self.utf8) {
                    Ok(s) => {
                        let chars: Vec<char> = s.chars().collect();
                        self.utf8.clear();
                        for ch in chars {
                            self.put(ch);
                        }
                    }
                    Err(e) if e.error_len().is_some() || self.utf8.len() >= 4 => {
                        self.utf8.clear();
                        self.put('\u{fffd}');
                    }
                    Err(_) => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Screen;

    const CSI_FINALS: &[u8] = b"ABCDEFGHJKLMPSX@`adefsu";

    // Claim: a TAB that moves the cursor past the last column (and a run of
    // TABs) followed by every erase/insert/delete CSI never panics; the
    // cursor is clamped to the last column, so text written afterwards lands
    // on the last cell of the same row (regression for the `\t` + `CSI K`
    // out-of-bounds slice).
    #[test]
    fn tab_then_erase_does_not_panic() {
        for erase in [&b"\x1b[K"[..], b"\x1b[1K", b"\x1b[2K", b"\x1b[J", b"\x1b[1J", b"\x1b[X", b"\x1b[5P", b"\x1b[5@"] {
            let mut screen = Screen::new(4, 10);
            screen.feed(b"abcdefghi\t\t\t");
            screen.feed(erase);
            screen.feed(b"Z");
            assert!(screen.col <= screen.cols);
            assert!(screen.row < screen.rows);
        }
        let mut screen = Screen::new(4, 10);
        screen.feed(b"abcdefghi\tZ");
        assert_eq!(screen.text(), "abcdefghiZ");
    }

    // Claim: CSI parameters far beyond `usize` (20+ digits) and exactly
    // `usize::MAX` saturate instead of overflowing, for every cursor/erase
    // final byte; the cursor stays inside the grid. Positive control: an
    // ordinary `CSI 2;3 H` still positions the cursor exactly.
    #[test]
    fn huge_csi_parameters_saturate() {
        let max = usize::MAX.to_string();
        for param in ["99999999999999999999", "99999999999999999999;99999999999999999999", max.as_str()] {
            for &fin in CSI_FINALS {
                let mut screen = Screen::new(5, 12);
                screen.feed(b"hello\r\nworld");
                let mut seq = b"\x1b[".to_vec();
                seq.extend_from_slice(param.as_bytes());
                seq.push(fin);
                screen.feed(&seq);
                screen.feed(b"\x1b[99999999999999999999C\x1b[99999999999999999999B");
                screen.feed(b"x");
                assert!(screen.row < screen.rows, "row out of grid after CSI {param}{}", fin as char);
                assert!(screen.col <= screen.cols, "col out of grid after CSI {param}{}", fin as char);
            }
        }
        let mut screen = Screen::new(5, 12);
        screen.feed(b"\x1b[2;3HQ");
        assert_eq!(screen.text(), "\n  Q");
    }

    // Claim: saved-cursor restore and resize keep the cursor inside a grid
    // that shrank in between (no out-of-bounds write on the next glyph).
    #[test]
    fn restore_after_shrink_is_clamped() {
        let mut screen = Screen::new(30, 120);
        screen.feed(b"\x1b[30;120H\x1b7");
        screen.resize(5, 20);
        screen.feed(b"\x1b8\x1b[KX\x1b[uY");
        assert!(screen.row < screen.rows);
        assert!(screen.col <= screen.cols);
    }
}
