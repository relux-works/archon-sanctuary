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
        if self.row + 1 >= self.rows {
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
        self.grid[self.row][self.col] = ch;
        self.col += 1;
    }

    fn params(&self) -> Vec<usize> {
        let text = String::from_utf8_lossy(&self.params);
        text.trim_start_matches(['?', '>', '='])
            .split(';')
            .map(|p| p.parse::<usize>().unwrap_or(0))
            .collect()
    }

    fn csi(&mut self, final_byte: u8) {
        let params = self.params();
        let p = |i: usize, default: usize| -> usize {
            match params.get(i).copied() {
                Some(0) | None => default,
                Some(v) => v,
            }
        };
        match final_byte {
            b'A' => self.row = self.row.saturating_sub(p(0, 1)),
            b'B' | b'e' => self.row = (self.row + p(0, 1)).min(self.rows - 1),
            b'C' | b'a' => self.col = (self.col + p(0, 1)).min(self.cols - 1),
            b'D' => self.col = self.col.saturating_sub(p(0, 1)),
            b'E' => {
                self.row = (self.row + p(0, 1)).min(self.rows - 1);
                self.col = 0;
            }
            b'F' => {
                self.row = self.row.saturating_sub(p(0, 1));
                self.col = 0;
            }
            b'G' | b'`' => self.col = (p(0, 1) - 1).min(self.cols - 1),
            b'd' => self.row = (p(0, 1) - 1).min(self.rows - 1),
            b'H' | b'f' => {
                self.row = (p(0, 1) - 1).min(self.rows - 1);
                self.col = (p(1, 1) - 1).min(self.cols - 1);
            }
            b'J' => {
                let mode = params.first().copied().unwrap_or(0);
                let (row, col) = (self.row, self.col);
                match mode {
                    0 => {
                        self.grid[row][col..].iter_mut().for_each(|c| *c = ' ');
                        for line in self.grid.iter_mut().skip(row + 1) {
                            line.iter_mut().for_each(|c| *c = ' ');
                        }
                    }
                    1 => {
                        for line in self.grid.iter_mut().take(row) {
                            line.iter_mut().for_each(|c| *c = ' ');
                        }
                        let end = (col + 1).min(self.cols);
                        self.grid[row][..end].iter_mut().for_each(|c| *c = ' ');
                    }
                    _ => {
                        for line in &mut self.grid {
                            line.iter_mut().for_each(|c| *c = ' ');
                        }
                    }
                }
            }
            b'K' => {
                let mode = params.first().copied().unwrap_or(0);
                let (row, col) = (self.row, self.col.min(self.cols));
                let line = &mut self.grid[row];
                match mode {
                    0 => line[col..].iter_mut().for_each(|c| *c = ' '),
                    1 => {
                        let end = (col + 1).min(line.len());
                        line[..end].iter_mut().for_each(|c| *c = ' ')
                    }
                    _ => line.iter_mut().for_each(|c| *c = ' '),
                }
            }
            b'X' => {
                let n = p(0, 1);
                let (row, col) = (self.row, self.col);
                let end = (col + n).min(self.cols);
                self.grid[row][col..end].iter_mut().for_each(|c| *c = ' ');
            }
            b'P' => {
                let n = p(0, 1).min(self.cols - self.col);
                let row = self.row;
                let col = self.col;
                let line = &mut self.grid[row];
                line.drain(col..col + n);
                line.resize(self.cols, ' ');
            }
            b'@' => {
                let n = p(0, 1).min(self.cols - self.col);
                let row = self.row;
                let col = self.col;
                let line = &mut self.grid[row];
                for _ in 0..n {
                    line.insert(col, ' ');
                }
                line.truncate(self.cols);
            }
            b'L' => {
                for _ in 0..p(0, 1).min(self.rows - self.row) {
                    self.grid.pop();
                    self.grid.insert(self.row, vec![' '; self.cols]);
                }
            }
            b'M' => {
                for _ in 0..p(0, 1).min(self.rows - self.row) {
                    self.grid.remove(self.row);
                    self.grid.push(vec![' '; self.cols]);
                }
            }
            b'S' => {
                for _ in 0..p(0, 1).min(self.rows) {
                    self.scroll_up();
                }
            }
            b's' => self.saved = (self.row, self.col),
            b'u' => {
                self.row = self.saved.0.min(self.rows - 1);
                self.col = self.saved.1.min(self.cols - 1);
            }
            _ => {}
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
                        b'7' => self.saved = (self.row, self.col),
                        b'8' => {
                            self.row = self.saved.0.min(self.rows - 1);
                            self.col = self.saved.1.min(self.cols - 1);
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
            0x08 => self.col = self.col.saturating_sub(1),
            b'\t' => self.col = ((self.col / 8) + 1) * 8,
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
