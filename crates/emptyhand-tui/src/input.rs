//! The message being typed: an editor buffer with emacs keys (or vim keys), a history, and pasted text and images
//! standing in it as placeholders ("[Pasted text #1 +60 lines]", "[Image #1]") that are removed, cut and yanked
//! whole, never in part.

use std::path::{Path, PathBuf};

/// What pasted text and images stand for in the input until it is sent.
pub fn placeholders(text: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let b = text.as_bytes();
    let mut i = 0;
    while let Some(at) = text[i..].find('[') {
        let s = i + at;
        let rest = &text[s..];
        let mut end = None;
        if let Some(r) = rest.strip_prefix("[Pasted text #") {
            let d = r.chars().take_while(char::is_ascii_digit).count();
            if d > 0 && r[d..].starts_with(" +") {
                let r2 = &r[d + 2..];
                let d2 = r2.chars().take_while(char::is_ascii_digit).count();
                if d2 > 0 && r2[d2..].starts_with(" lines]") {
                    end = Some(s + "[Pasted text #".len() + d + 2 + d2 + " lines]".len());
                }
            }
        } else if let Some(r) = rest.strip_prefix("[Image #") {
            let d = r.chars().take_while(char::is_ascii_digit).count();
            if d > 0 && r[d..].starts_with(']') {
                end = Some(s + "[Image #".len() + d + 1);
            }
        }
        match end {
            Some(e) => {
                out.push((s, e));
                i = e;
            }
            None => i = s + 1,
        }
        if i >= b.len() {
            break;
        }
    }
    out
}

/// The history of what was sent, from every folder, in one file: each entry is `+`-prefixed lines after a comment
/// line naming when and from which folder (prompt_toolkit's FileHistory format). This folder's come first.
pub struct History {
    path: PathBuf,
    pub cwd: String,
    strings: Vec<String>, // oldest first, as get_strings returns them
}

impl History {
    pub fn open(path: &Path, cwd: &Path) -> History {
        let mut h = History { path: path.to_path_buf(), cwd: emptyhand_core::home::shown(cwd), strings: Vec::new() };
        h.load();
        h
    }

    pub fn in_memory() -> History {
        History { path: PathBuf::new(), cwd: String::new(), strings: Vec::new() }
    }

    fn load(&mut self) {
        let Ok(raw) = std::fs::read(&self.path) else { return };
        let text = String::from_utf8_lossy(&raw);
        let (mut here, mut elsewhere) = (Vec::new(), Vec::new());
        let mut lines: Vec<&str> = Vec::new();
        let mut wher = String::new();
        let mut add = |lines: &mut Vec<&str>, wher: &str| {
            if !lines.is_empty() {
                let s = lines.join("\n");
                if wher == self.cwd { here.push(s) } else { elsewhere.push(s) }
            }
            lines.clear();
        };
        for line in text.split('\n') {
            if let Some(rest) = line.strip_prefix('+') {
                lines.push(rest);
                continue;
            }
            add(&mut lines, &wher);
            if let Some(c) = line.strip_prefix("# ") {
                wher = c.split_once(" · ").map(|(_, w)| w.trim().to_string()).unwrap_or_default();
            }
        }
        add(&mut lines, &wher);
        // newest first is this folder's, then the rest; kept oldest first
        let mut newest_first: Vec<String> = here.into_iter().rev().collect();
        newest_first.extend(elsewhere.into_iter().rev());
        newest_first.reverse();
        self.strings = newest_first;
    }

    pub fn strings(&self) -> &[String] {
        &self.strings
    }

    pub fn append(&mut self, s: &str) {
        self.strings.push(s.to_string());
        if self.path.as_os_str().is_empty() {
            return;
        }
        use std::io::Write;
        let stamp = jiff::ZonedDateTime::now().strftime("%Y-%m-%d %H:%M:%S%.6f").to_string();
        let mut out = format!("\n# {stamp} · {}\n", self.cwd);
        for line in s.split('\n') {
            out.push('+');
            out.push_str(line);
            out.push('\n');
        }
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&self.path) {
            let _ = f.write_all(out.as_bytes());
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Insert,
    Normal,
}

/// The editor: text, a cursor (a byte offset), a kill ring of one, undo, and the history walk.
pub struct Buffer {
    pub text: String,
    pub cursor: usize,
    pub clip: String,
    clip_lines: bool,
    undo: Vec<(String, usize)>,
    redo: Vec<(String, usize)>,
    hist_at: Option<usize>,
    hist_draft: String,
    pub mode: Mode,
    pending: Option<char>,
    count: String,
}

impl Default for Buffer {
    fn default() -> Self {
        Buffer {
            text: String::new(),
            cursor: 0,
            clip: String::new(),
            clip_lines: false,
            undo: Vec::new(),
            redo: Vec::new(),
            hist_at: None,
            hist_draft: String::new(),
            mode: Mode::Insert,
            pending: None,
            count: String::new(),
        }
    }
}

fn prev_char(s: &str, i: usize) -> usize {
    s[..i].char_indices().next_back().map_or(0, |(b, _)| b)
}

fn next_char(s: &str, i: usize) -> usize {
    s[i..].chars().next().map_or(i, |c| i + c.len_utf8())
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl Buffer {
    pub fn reset(&mut self, text: &str) {
        self.text = text.to_string();
        self.cursor = text.len();
        self.undo.clear();
        self.redo.clear();
        self.hist_at = None;
        self.mode = Mode::Insert;
        self.pending = None;
    }

    fn save(&mut self) {
        if self.undo.last().is_none_or(|(t, _)| *t != self.text) {
            self.undo.push((self.text.clone(), self.cursor));
            if self.undo.len() > 200 {
                self.undo.remove(0);
            }
        }
        self.redo.clear();
    }

    /// Known complete text (from history, the editor, a message given back): not a partial edit of a placeholder.
    pub fn restore(&mut self, text: &str, cursor: usize) {
        self.save();
        self.text = text.to_string();
        self.cursor = cursor.min(self.text.len());
    }

    /// The range `start..end` widened to take in every placeholder it touches; a cursor inside one moves past it.
    pub fn span(&self, start: usize, end: usize) -> (usize, usize) {
        let (mut s, mut e) = (start, end);
        for (a, b) in placeholders(&self.text) {
            if start == end && a < start && start < b {
                return (b, b);
            }
            if s < b && e > a {
                s = s.min(a);
                e = e.max(b);
            }
        }
        (s, e)
    }

    pub fn insert(&mut self, data: &str) {
        self.save();
        let (at, _) = self.span(self.cursor, self.cursor);
        self.text.insert_str(at, data);
        self.cursor = at + data.len();
        self.hist_at = None;
    }

    fn delete_range(&mut self, start: usize, end: usize) -> String {
        let (s, e) = self.span(start, end);
        let gone = self.text[s..e].to_string();
        self.save();
        self.text.replace_range(s..e, "");
        self.cursor = s;
        gone
    }

    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let p = prev_char(&self.text, self.cursor);
        self.delete_range(p, self.cursor);
    }

    pub fn delete(&mut self) {
        if self.cursor >= self.text.len() {
            return;
        }
        let n = next_char(&self.text, self.cursor);
        self.delete_range(self.cursor, n);
    }

    fn kill(&mut self, start: usize, end: usize, lines: bool) {
        if start >= end {
            return;
        }
        let gone = self.delete_range(start, end);
        self.clip = gone;
        self.clip_lines = lines;
    }

    pub fn yank(&mut self) {
        let clip = self.clip.clone();
        if !clip.is_empty() {
            self.insert(&clip);
        }
    }

    pub fn undo(&mut self) {
        if let Some((t, c)) = self.undo.pop() {
            self.redo.push((std::mem::replace(&mut self.text, t), self.cursor));
            self.cursor = c.min(self.text.len());
        }
    }

    pub fn redo_(&mut self) {
        if let Some((t, c)) = self.redo.pop() {
            self.undo.push((std::mem::replace(&mut self.text, t), self.cursor));
            self.cursor = c.min(self.text.len());
        }
    }

    fn line_start(&self) -> usize {
        self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1)
    }

    fn line_end(&self) -> usize {
        self.text[self.cursor..].find('\n').map_or(self.text.len(), |i| self.cursor + i)
    }

    pub fn home(&mut self) {
        self.cursor = self.line_start();
    }

    pub fn end(&mut self) {
        self.cursor = self.line_end();
    }

    pub fn left(&mut self) {
        let p = prev_char(&self.text, self.cursor);
        let (s, _) = self.span(p, p);
        self.cursor = if s != p { self.span(p, self.cursor).0 } else { p };
    }

    pub fn right(&mut self) {
        let n = next_char(&self.text, self.cursor);
        self.cursor = self.span(self.cursor, n).1.max(n);
    }

    fn word_back(&self) -> usize {
        let mut i = self.cursor;
        while i > 0 && !is_word(self.text[..i].chars().next_back().unwrap_or(' ')) {
            i = prev_char(&self.text, i);
        }
        while i > 0 && is_word(self.text[..i].chars().next_back().unwrap_or(' ')) {
            i = prev_char(&self.text, i);
        }
        i
    }

    fn word_forward(&self) -> usize {
        let mut i = self.cursor;
        while i < self.text.len() && !is_word(self.text[i..].chars().next().unwrap_or(' ')) {
            i = next_char(&self.text, i);
        }
        while i < self.text.len() && is_word(self.text[i..].chars().next().unwrap_or(' ')) {
            i = next_char(&self.text, i);
        }
        i
    }

    /// vi's `w`: the start of the next word (or run of punctuation).
    fn vi_w(&self) -> usize {
        let t = &self.text;
        let mut i = self.cursor;
        let kind = |c: char| {
            if c.is_whitespace() {
                0
            } else if is_word(c) {
                1
            } else {
                2
            }
        };
        let start = t[i..].chars().next().map_or(0, kind);
        while i < t.len() && t[i..].chars().next().map_or(0, kind) == start && start != 0 {
            i = next_char(t, i);
        }
        while i < t.len() && t[i..].chars().next().is_some_and(char::is_whitespace) {
            i = next_char(t, i);
        }
        i
    }

    fn vi_e(&self) -> usize {
        let t = &self.text;
        let mut i = next_char(t, self.cursor);
        while i < t.len() && t[i..].chars().next().is_some_and(char::is_whitespace) {
            i = next_char(t, i);
        }
        let kind = |c: char| if is_word(c) { 1 } else { 2 };
        let k = t[i..].chars().next().map_or(0, kind);
        while next_char(t, i) < t.len()
            && t[next_char(t, i)..].chars().next().is_some_and(|c| !c.is_whitespace() && kind(c) == k)
        {
            i = next_char(t, i);
        }
        i
    }

    pub fn word_left(&mut self) {
        self.cursor = self.word_back();
    }

    pub fn word_right(&mut self) {
        self.cursor = self.word_forward();
    }

    pub fn kill_line_end(&mut self) {
        let e = self.line_end();
        if e == self.cursor && e < self.text.len() {
            self.kill(self.cursor, e + 1, false);
        } else {
            self.kill(self.cursor, e, false);
        }
    }

    pub fn kill_line_start(&mut self) {
        let s = self.line_start();
        self.kill(s, self.cursor, false);
    }

    pub fn kill_word_back(&mut self) {
        // whitespace-separated, as readline's ctrl+w
        let mut i = self.cursor;
        while i > 0 && self.text[..i].ends_with(char::is_whitespace) {
            i = prev_char(&self.text, i);
        }
        while i > 0 && !self.text[..i].ends_with(char::is_whitespace) {
            i = prev_char(&self.text, i);
        }
        self.kill(i, self.cursor, false);
    }

    pub fn kill_word_forward(&mut self) {
        let e = self.word_forward();
        self.kill(self.cursor, e, false);
    }

    /// The cursor's (row, column in chars) and the rows of the text.
    pub fn row_col(&self) -> (usize, usize) {
        let before = &self.text[..self.cursor];
        let row = before.matches('\n').count();
        let col = before.rsplit('\n').next().map_or(0, |l| l.chars().count());
        (row, col)
    }

    fn goto_row(&mut self, row: usize, col: usize) {
        let mut at = 0;
        for (r, line) in self.text.split('\n').enumerate() {
            if r == row {
                let c: usize = line.char_indices().nth(col).map_or(line.len(), |(b, _)| b);
                self.cursor = at + c;
                return;
            }
            at += line.len() + 1;
        }
    }

    /// ↑: a line up in a message of several lines, else the message sent before.
    pub fn up(&mut self, history: &History) {
        let (row, col) = self.row_col();
        if row > 0 {
            self.goto_row(row - 1, col);
            return;
        }
        let strings = history.strings();
        let at = match self.hist_at {
            None => {
                if strings.is_empty() {
                    return;
                }
                self.hist_draft = self.text.clone();
                strings.len() - 1
            }
            Some(0) => return,
            Some(i) => i - 1,
        };
        self.hist_at = Some(at);
        self.text = strings[at].clone();
        self.cursor = self.text.len();
    }

    /// ↓: a line down, else the next message in the history (back to the draft past the newest).
    pub fn down(&mut self, history: &History) {
        let (row, col) = self.row_col();
        if row < self.text.matches('\n').count() {
            self.goto_row(row + 1, col);
            return;
        }
        let Some(at) = self.hist_at else { return };
        let strings = history.strings();
        if at + 1 >= strings.len() {
            self.hist_at = None;
            self.text = std::mem::take(&mut self.hist_draft);
        } else {
            self.hist_at = Some(at + 1);
            self.text = strings[at + 1].clone();
        }
        self.cursor = self.text.len();
    }

    /// A key in vi's normal mode (Esc there is the caller's). Returns whether it was taken.
    pub fn vi_key(&mut self, ch: char) -> bool {
        if ch.is_ascii_digit() && (ch != '0' || !self.count.is_empty()) && self.pending.is_none() {
            self.count.push(ch);
            return true;
        }
        let n: usize = std::mem::take(&mut self.count).parse().unwrap_or(1).max(1);
        if let Some(op) = self.pending.take() {
            let (start, end, lines) = match ch {
                'w' if op == 'c' => {
                    let mut e = self.cursor;
                    for _ in 0..n {
                        let save = self.cursor;
                        self.cursor = e;
                        e = self.vi_e();
                        e = next_char(&self.text, e);
                        self.cursor = save;
                    }
                    (self.cursor, e, false)
                }
                'w' => {
                    let save = self.cursor;
                    for _ in 0..n {
                        self.cursor = self.vi_w();
                    }
                    let e = self.cursor;
                    self.cursor = save;
                    (save, e, false)
                }
                'e' => {
                    let save = self.cursor;
                    for _ in 0..n {
                        self.cursor = self.vi_e();
                    }
                    let e = next_char(&self.text, self.cursor);
                    self.cursor = save;
                    (save, e, false)
                }
                'b' => {
                    let save = self.cursor;
                    for _ in 0..n {
                        self.cursor = self.word_back();
                    }
                    let s = self.cursor;
                    self.cursor = save;
                    (s, save, false)
                }
                '$' => (self.cursor, self.line_end(), false),
                '0' => (self.line_start(), self.cursor, false),
                c if c == op => {
                    let s = self.line_start();
                    let e = self.line_end();
                    let e = if e < self.text.len() { e + 1 } else { e };
                    let s = if e == self.text.len() && s > 0 && op != 'c' { s - 1 } else { s };
                    (s, e, true)
                }
                _ => return true,
            };
            let (s, e) = self.span(start, end);
            let taken = self.text[s..e].to_string();
            self.clip =
                taken.trim_start_matches(if lines && s > 0 && e == self.text.len() { "\n" } else { "" }).to_string();
            self.clip_lines = lines;
            if op != 'y' {
                self.delete_range(s, e);
                if op == 'c' {
                    self.mode = Mode::Insert;
                }
            }
            return true;
        }
        match ch {
            'h' => (0..n).for_each(|_| self.left()),
            'l' => (0..n).for_each(|_| {
                if next_char(&self.text, self.cursor) < self.line_end().max(1) || self.cursor + 1 < self.line_end() {
                    self.right()
                }
            }),
            'j' => {
                let (row, col) = self.row_col();
                if row < self.text.matches('\n').count() {
                    self.goto_row(row + n.min(self.text.matches('\n').count() - row), col);
                }
            }
            'k' => {
                let (row, col) = self.row_col();
                self.goto_row(row.saturating_sub(n), col);
            }
            'w' => (0..n).for_each(|_| self.cursor = self.vi_w()),
            'b' => (0..n).for_each(|_| self.cursor = self.word_back()),
            'e' => (0..n).for_each(|_| self.cursor = self.vi_e()),
            '0' => self.home(),
            '^' => {
                self.home();
                while self.text[self.cursor..].starts_with([' ', '\t']) {
                    self.cursor += 1;
                }
            }
            '$' => {
                self.end();
                if self.cursor > self.line_start() {
                    self.cursor = prev_char(&self.text, self.cursor);
                }
            }
            'x' => (0..n).for_each(|_| {
                if self.cursor < self.line_end() {
                    let e = next_char(&self.text, self.cursor);
                    self.kill(self.cursor, e, false);
                }
            }),
            'X' => (0..n).for_each(|_| {
                if self.cursor > self.line_start() {
                    let s = prev_char(&self.text, self.cursor);
                    self.kill(s, self.cursor, false);
                }
            }),
            'D' => {
                let e = self.line_end();
                self.kill(self.cursor, e, false);
            }
            'C' => {
                let e = self.line_end();
                self.kill(self.cursor, e, false);
                self.mode = Mode::Insert;
            }
            'd' | 'c' | 'y' => self.pending = Some(ch),
            'p' | 'P' => {
                if self.clip.is_empty() {
                    return true;
                }
                let clip = self.clip.clone();
                if self.clip_lines {
                    let at = if ch == 'p' { self.line_end() } else { self.line_start() };
                    let insert = if ch == 'p' {
                        format!("\n{}", clip.trim_end_matches('\n'))
                    } else {
                        format!("{}\n", clip.trim_end_matches('\n'))
                    };
                    self.save();
                    self.text.insert_str(at, &insert);
                    self.cursor = if ch == 'p' { at + 1 } else { at };
                } else {
                    let at =
                        if ch == 'p' { next_char(&self.text, self.cursor).min(self.text.len()) } else { self.cursor };
                    let (at, _) = self.span(at, at);
                    self.save();
                    let text = clip.repeat(n);
                    self.text.insert_str(at, &text);
                    self.cursor = at + text.len() - text.chars().next_back().map_or(0, char::len_utf8);
                }
            }
            'u' => self.undo(),
            'i' => self.mode = Mode::Insert,
            'a' => {
                if self.cursor < self.line_end() {
                    self.right();
                }
                self.mode = Mode::Insert;
            }
            'I' => {
                self.home();
                self.mode = Mode::Insert;
            }
            'A' => {
                self.end();
                self.mode = Mode::Insert;
            }
            'o' => {
                self.end();
                self.insert("\n");
                self.mode = Mode::Insert;
            }
            'O' => {
                self.home();
                self.insert("\n");
                self.cursor -= 1;
                self.mode = Mode::Insert;
            }
            _ => return false,
        }
        true
    }

    /// Esc in vi's insert mode: normal mode, the cursor a character back as vi puts it.
    pub fn to_normal(&mut self) {
        self.mode = Mode::Normal;
        if self.cursor > self.line_start() {
            self.cursor = prev_char(&self.text, self.cursor);
        }
    }
}

// ---- completion: `/` commands and `@` files ------------------------------------------------------------------- //

const SKIP_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
    ".mypy_cache",
    ".pytest_cache",
    "dist",
    "build",
    ".tox",
    ".next",
    "target",
];
const MAX_FILES: usize = 20000;

fn generated(p: &str) -> bool {
    let parts: Vec<&str> = p.split('/').collect();
    parts[..parts.len().saturating_sub(1)]
        .iter()
        .any(|d| matches!(*d, "__pycache__" | ".pytest_cache" | ".mypy_cache" | ".ruff_cache" | "node_modules"))
        || p.ends_with(".pyc")
        || p.ends_with(".pyo")
        || p.ends_with(".DS_Store")
}

/// The project's files for `@` completion: `git ls-files` in a repository, else a walk that skips hidden and
/// dependency folders; refreshed at most every 15 seconds.
pub struct FileIndex {
    pub root: PathBuf,
    files: Vec<String>,
    dirs: Vec<String>,
    loaded: Option<std::time::Instant>,
}

impl FileIndex {
    pub fn new(root: &Path) -> FileIndex {
        FileIndex { root: root.to_path_buf(), files: Vec::new(), dirs: Vec::new(), loaded: None }
    }

    fn list(&mut self) {
        if self.loaded.is_some_and(|t| t.elapsed().as_secs() < 15) {
            return;
        }
        self.files = self.scan();
        let mut dirs: Vec<String> = self
            .files
            .iter()
            .flat_map(|f| {
                let parts: Vec<&str> = f.split('/').collect();
                (1..parts.len()).map(move |i| parts[..i].join("/") + "/").collect::<Vec<_>>()
            })
            .collect();
        dirs.sort();
        dirs.dedup();
        self.dirs = dirs;
        self.loaded = Some(std::time::Instant::now());
    }

    fn scan(&self) -> Vec<String> {
        let out = emptyhand_session::git_command()
            .args(["ls-files", "-z", "-co", "--exclude-standard"])
            .current_dir(&self.root)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output();
        if let Ok(o) = out
            && o.status.success()
        {
            return String::from_utf8_lossy(&o.stdout)
                .split('\0')
                .filter(|f| !f.is_empty() && !generated(f))
                .take(MAX_FILES)
                .map(str::to_string)
                .collect();
        }
        let mut found = Vec::new();
        let mut stack = vec![self.root.clone()];
        while let Some(dir) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
            let mut entries: Vec<_> = rd.filter_map(Result::ok).collect();
            entries.sort_by_key(std::fs::DirEntry::file_name);
            for e in entries {
                let name = e.file_name().to_string_lossy().into_owned();
                let path = e.path();
                if path.is_dir() {
                    if !SKIP_DIRS.contains(&name.as_str()) && !name.starts_with('.') {
                        stack.push(path);
                    }
                } else if let Ok(rel) = path.strip_prefix(&self.root) {
                    let rel = rel.to_string_lossy().replace('\\', "/");
                    if !generated(&rel) {
                        found.push(rel);
                    }
                }
            }
            if found.len() >= MAX_FILES {
                break;
            }
        }
        found.truncate(MAX_FILES);
        found
    }

    /// The files and folders that match `query`, best first: starts with it, its name starts with it, its name or
    /// path holds it, or its letters in order.
    pub fn matches(&mut self, query: &str, limit: usize) -> Vec<String> {
        self.list();
        let q = query.to_lowercase();
        let rank = |path: &str| -> Option<u8> {
            let p = path.to_lowercase();
            let base = p.rsplit('/').next().unwrap_or("").to_string();
            if p.starts_with(&q) {
                Some(0)
            } else if base.starts_with(&q) {
                Some(1)
            } else if base.contains(&q) {
                Some(2)
            } else if p.contains(&q) {
                Some(3)
            } else {
                let mut it = p.chars();
                q.chars().all(|c| it.any(|x| x == c)).then_some(4)
            }
        };
        let mut scored: Vec<(u8, usize, &String)> = self
            .files
            .iter()
            .chain(self.dirs.iter())
            .filter_map(|p| rank(p.trim_end_matches('/')).map(|r| (r, p.chars().count(), p)))
            .collect();
        scored.sort();
        scored.into_iter().take(limit).map(|(_, _, p)| p.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholders_are_found() {
        let t = "see [Pasted text #1 +60 lines] and [Image #2] not [Image #x]";
        let found: Vec<&str> = placeholders(t).into_iter().map(|(a, b)| &t[a..b]).collect();
        assert_eq!(found, ["[Pasted text #1 +60 lines]", "[Image #2]"]);
    }

    #[test]
    fn backspace_takes_a_placeholder_out_whole_and_typing_inside_one_goes_after_it() {
        let mut b = Buffer::default();
        b.reset("a [Image #1] b");
        b.cursor = "a [Image #1]".len();
        b.backspace();
        assert_eq!(b.text, "a  b");
        b.reset("x[Pasted text #1 +3 lines]y");
        b.cursor = 5;
        b.insert("Z");
        assert_eq!(b.text, "x[Pasted text #1 +3 lines]Zy");
    }

    #[test]
    fn killing_part_of_a_paste_removes_the_whole_token_and_yanks_it_intact() {
        let mut b = Buffer::default();
        b.reset("go [Pasted text #1 +9 lines] now");
        b.cursor = 10;
        b.kill_line_start();
        assert_eq!(b.text, " now");
        b.yank();
        assert_eq!(b.text, "go [Pasted text #1 +9 lines] now");
    }

    #[test]
    fn vim_keys_edit_words_and_lines() {
        let mut b = Buffer::default();
        b.reset("one two three");
        b.to_normal();
        b.vi_key('0');
        b.vi_key('d');
        b.vi_key('w');
        assert_eq!(b.text, "two three");
        b.vi_key('$');
        b.vi_key('p');
        assert_eq!(b.text, "two threeone ");
        b.vi_key('u');
        assert_eq!(b.text, "two three");
        b.vi_key('0');
        b.vi_key('w');
        b.vi_key('c');
        b.vi_key('w');
        assert_eq!(b.mode, Mode::Insert);
        b.insert("2");
        assert_eq!(b.text, "two 2");
        b.reset("a\nb\nc");
        b.to_normal();
        b.vi_key('k');
        b.vi_key('d');
        b.vi_key('d');
        assert_eq!(b.text, "a\nc");
    }

    #[test]
    fn history_walks_back_and_forth_and_keeps_the_draft() {
        let mut h = History::in_memory();
        h.append("first");
        h.append("second");
        let mut b = Buffer::default();
        b.reset("draft");
        b.up(&h);
        assert_eq!(b.text, "second");
        b.up(&h);
        assert_eq!(b.text, "first");
        b.down(&h);
        b.down(&h);
        assert_eq!(b.text, "draft");
    }
}
