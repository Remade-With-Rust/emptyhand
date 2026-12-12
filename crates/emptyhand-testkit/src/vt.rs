//! A small terminal for tests that run a program in a pseudo-terminal: it applies what the program writes (text,
//! cursor moves, erases, the alternate screen, scrolling) to a grid of cells, so a test reads the screen as a person
//! sees it. A full-screen program redraws only the cells that changed, so its output stream never holds a sentence
//! whole: "on it" arrives as "on", a cursor move, "it".

use unicode_width::UnicodeWidthChar;

#[derive(Clone)]
struct Grid {
    cells: Vec<Vec<char>>,
}

impl Grid {
    fn new(cols: usize, rows: usize) -> Grid {
        Grid { cells: vec![vec![' '; cols]; rows] }
    }
}

pub struct Vt {
    cols: usize,
    rows: usize,
    main: Grid,
    alt: Grid,
    on_alt: bool,
    x: usize,
    y: usize,
    saved: (usize, usize),
    top: usize,
    bottom: usize,
    /// Lines that scrolled off the top of the main screen.
    pub scrollback: Vec<String>,
    /// What arrived after the last whole character or escape sequence.
    pending: Vec<u8>,
    /// Private modes as last set or reset: (mode, on).
    pub modes: Vec<(u32, bool)>,
}

impl Vt {
    pub fn new(cols: usize, rows: usize) -> Vt {
        Vt {
            cols,
            rows,
            main: Grid::new(cols, rows),
            alt: Grid::new(cols, rows),
            on_alt: false,
            x: 0,
            y: 0,
            saved: (0, 0),
            top: 0,
            bottom: rows - 1,
            scrollback: Vec::new(),
            pending: Vec::new(),
            modes: Vec::new(),
        }
    }

    fn grid(&mut self) -> &mut Grid {
        if self.on_alt { &mut self.alt } else { &mut self.main }
    }

    /// The screen now, a line per row, trailing spaces off.
    pub fn screen(&self) -> String {
        let g = if self.on_alt { &self.alt } else { &self.main };
        g.cells
            .iter()
            .map(|r| r.iter().filter(|c| **c != '\0').collect::<String>().trim_end().to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The main screen's scrollback and its screen: what a terminal keeps after the program leaves.
    pub fn history(&self) -> String {
        let main = self
            .main
            .cells
            .iter()
            .map(|r| r.iter().filter(|c| **c != '\0').collect::<String>().trim_end().to_string())
            .collect::<Vec<_>>();
        self.scrollback.iter().cloned().chain(main).collect::<Vec<_>>().join("\n")
    }

    fn line_feed(&mut self) {
        if self.y == self.bottom {
            self.scroll_up(1);
        } else if self.y + 1 < self.rows {
            self.y += 1;
        }
    }

    fn scroll_up(&mut self, n: usize) {
        let (top, bottom, cols, alt) = (self.top, self.bottom, self.cols, self.on_alt);
        for _ in 0..n {
            let g = self.grid();
            let gone = g.cells.remove(top);
            g.cells.insert(bottom, vec![' '; cols]);
            if !alt && top == 0 {
                self.scrollback.push(gone.iter().filter(|c| **c != '\0').collect::<String>().trim_end().to_string());
            }
        }
    }

    fn put(&mut self, ch: char) {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if w == 0 {
            return;
        }
        if self.x + w > self.cols {
            self.x = 0;
            self.line_feed();
        }
        let (x, y) = (self.x, self.y);
        let g = self.grid();
        g.cells[y][x] = ch;
        if w == 2 && x + 1 < g.cells[y].len() {
            g.cells[y][x + 1] = '\0';
        }
        self.x += w;
    }

    fn erase(&mut self, y: usize, from: usize, to: usize) {
        let g = self.grid();
        if let Some(row) = g.cells.get_mut(y) {
            let end = to.min(row.len());
            for c in row.iter_mut().take(end).skip(from) {
                *c = ' ';
            }
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.pending.extend_from_slice(bytes);
        let data = std::mem::take(&mut self.pending);
        // keep an incomplete UTF-8 tail or escape sequence for the next feed
        let cut = match std::str::from_utf8(&data) {
            Ok(_) => data.len(),
            Err(e) => e.valid_up_to(),
        };
        let text = String::from_utf8_lossy(&data[..cut]).into_owned();
        self.pending = data[cut..].to_vec();
        let chars: Vec<char> = text.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            match c {
                '\x1b' => {
                    let Some(&n) = chars.get(i + 1) else {
                        self.pending.splice(0..0, c.to_string().into_bytes());
                        return;
                    };
                    match n {
                        '[' => {
                            let mut j = i + 2;
                            while j < chars.len() && !('@'..='~').contains(&chars[j]) {
                                j += 1;
                            }
                            if j >= chars.len() {
                                self.pending.splice(0..0, chars[i..].iter().collect::<String>().into_bytes());
                                return;
                            }
                            let params: String = chars[i + 2..j].iter().collect();
                            self.csi(&params, chars[j]);
                            i = j + 1;
                        }
                        ']' => {
                            let mut j = i + 2;
                            while j < chars.len()
                                && chars[j] != '\x07'
                                && !(chars[j] == '\x1b' && chars.get(j + 1) == Some(&'\\'))
                            {
                                j += 1;
                            }
                            if j >= chars.len() {
                                self.pending.splice(0..0, chars[i..].iter().collect::<String>().into_bytes());
                                return;
                            }
                            i = if chars[j] == '\x07' { j + 1 } else { j + 2 };
                        }
                        '7' => {
                            self.saved = (self.x, self.y);
                            i += 2;
                        }
                        '8' => {
                            (self.x, self.y) = self.saved;
                            i += 2;
                        }
                        'M' => {
                            if self.y == self.top {
                                let (top, bottom, cols) = (self.top, self.bottom, self.cols);
                                let g = self.grid();
                                g.cells.remove(bottom);
                                g.cells.insert(top, vec![' '; cols]);
                            } else {
                                self.y = self.y.saturating_sub(1);
                            }
                            i += 2;
                        }
                        '(' | ')' => i += 3,
                        _ => i += 2,
                    }
                }
                '\r' => {
                    self.x = 0;
                    i += 1;
                }
                '\n' => {
                    self.line_feed();
                    i += 1;
                }
                '\x08' => {
                    self.x = self.x.saturating_sub(1);
                    i += 1;
                }
                '\t' => {
                    self.x = ((self.x / 8 + 1) * 8).min(self.cols - 1);
                    i += 1;
                }
                c if (c as u32) < 0x20 || c == '\x7f' => i += 1,
                c => {
                    self.put(c);
                    i += 1;
                }
            }
        }
    }

    fn csi(&mut self, params: &str, f: char) {
        let private = params.starts_with('?');
        let p = params.trim_start_matches(['?', '>', '<', '=']);
        let nums: Vec<usize> = p.split(';').map(|n| n.parse().unwrap_or(0)).collect();
        let n = |k: usize, d: usize| nums.get(k).copied().filter(|v| *v > 0).unwrap_or(d);
        match f {
            'h' | 'l' if private => {
                for m in &nums {
                    self.modes.push((*m as u32, f == 'h'));
                    if *m == 1049 || *m == 47 || *m == 1047 {
                        if f == 'h' && !self.on_alt {
                            self.saved = (self.x, self.y);
                            self.on_alt = true;
                            self.alt = Grid::new(self.cols, self.rows);
                        } else if f == 'l' && self.on_alt {
                            self.on_alt = false;
                            (self.x, self.y) = self.saved;
                        }
                    }
                }
            }
            'H' | 'f' => {
                self.y = (n(0, 1) - 1).min(self.rows - 1);
                self.x = (n(1, 1) - 1).min(self.cols - 1);
            }
            'A' => self.y = self.y.saturating_sub(n(0, 1)),
            'B' => self.y = (self.y + n(0, 1)).min(self.rows - 1),
            'C' => self.x = (self.x + n(0, 1)).min(self.cols - 1),
            'D' => self.x = self.x.saturating_sub(n(0, 1)),
            'E' => {
                self.y = (self.y + n(0, 1)).min(self.rows - 1);
                self.x = 0;
            }
            'F' => {
                self.y = self.y.saturating_sub(n(0, 1));
                self.x = 0;
            }
            'G' | '`' => self.x = (n(0, 1) - 1).min(self.cols - 1),
            'd' => self.y = (n(0, 1) - 1).min(self.rows - 1),
            'K' => {
                let (x, y, cols) = (self.x, self.y, self.cols);
                match nums.first().copied().unwrap_or(0) {
                    0 => self.erase(y, x, cols),
                    1 => self.erase(y, 0, x + 1),
                    _ => self.erase(y, 0, cols),
                }
            }
            'J' => {
                let (x, y, cols, rows) = (self.x, self.y, self.cols, self.rows);
                match nums.first().copied().unwrap_or(0) {
                    0 => {
                        self.erase(y, x, cols);
                        for r in y + 1..rows {
                            self.erase(r, 0, cols);
                        }
                    }
                    1 => {
                        for r in 0..y {
                            self.erase(r, 0, cols);
                        }
                        self.erase(y, 0, x + 1);
                    }
                    _ => {
                        for r in 0..rows {
                            self.erase(r, 0, cols);
                        }
                    }
                }
            }
            'X' => {
                let (x, y) = (self.x, self.y);
                self.erase(y, x, x + n(0, 1));
            }
            'P' => {
                let (x, y, cols, k) = (self.x, self.y, self.cols, n(0, 1));
                let g = self.grid();
                let row = &mut g.cells[y];
                for _ in 0..k.min(cols - x) {
                    row.remove(x);
                    row.push(' ');
                }
            }
            '@' => {
                let (x, y, k) = (self.x, self.y, n(0, 1));
                let g = self.grid();
                let row = &mut g.cells[y];
                for _ in 0..k {
                    row.insert(x, ' ');
                    row.pop();
                }
            }
            'L' => {
                let (y, bottom, cols, k) = (self.y, self.bottom, self.cols, n(0, 1));
                let g = self.grid();
                for _ in 0..k {
                    g.cells.remove(bottom);
                    g.cells.insert(y, vec![' '; cols]);
                }
            }
            'M' => {
                let (y, bottom, cols, k) = (self.y, self.bottom, self.cols, n(0, 1));
                let g = self.grid();
                for _ in 0..k {
                    g.cells.remove(y);
                    g.cells.insert(bottom, vec![' '; cols]);
                }
            }
            'S' => self.scroll_up(n(0, 1)),
            'T' => {
                let (top, bottom, cols, k) = (self.top, self.bottom, self.cols, n(0, 1));
                let g = self.grid();
                for _ in 0..k {
                    g.cells.remove(bottom);
                    g.cells.insert(top, vec![' '; cols]);
                }
            }
            'r' => {
                self.top = n(0, 1) - 1;
                self.bottom = (n(1, self.rows) - 1).min(self.rows - 1);
                self.x = 0;
                self.y = 0;
            }
            's' => self.saved = (self.x, self.y),
            'u' => (self.x, self.y) = self.saved,
            _ => {}
        }
    }

    /// Whether private mode `m` was last set (Some(true)) or reset (Some(false)); None if never.
    pub fn mode(&self, m: u32) -> Option<bool> {
        self.modes.iter().rev().find(|(k, _)| *k == m).map(|(_, on)| *on)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redraws_in_patches_read_as_whole_lines() {
        let mut vt = Vt::new(20, 4);
        vt.feed(b"\x1b[?1049h\x1b[2J\x1b[1;1Hon\x1b[1;4Hit");
        assert_eq!(vt.screen().lines().next(), Some("on it"));
        vt.feed(b"\x1b[?1049lhello\r\nworld");
        assert!(vt.history().contains("hello\nworld"));
        assert_eq!(vt.mode(1049), Some(false));
    }

    #[test]
    fn scrolled_lines_go_to_the_scrollback() {
        let mut vt = Vt::new(10, 2);
        vt.feed(b"a\r\nb\r\nc\r\n");
        assert_eq!(vt.scrollback, ["a", "b"]);
        assert_eq!(vt.screen().trim_end(), "c");
    }
}
