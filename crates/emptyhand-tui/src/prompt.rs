//! The live bottom of the screen. While the model works, the thread's live end: an activity line (what it is doing,
//! for how long, what is queued); then the input between two rules; then suggestions for `/` commands and `@` files,
//! the shortcut list (`?`), or a footer with the model, the context bar and cost on the left and hints on the right.
//! When the model shrinks its context the bar moves up to a stage above the input and plays a slam there.

use crate::ask::ctrl;
use crate::input::{Buffer, FileIndex, History, Mode, placeholders};
use crate::meter;
use crate::screen::{Bottom, Ev, Screen};
use crate::text::{Line, St, char_width, fit, pad, width};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

pub const SHORTCUTS: &[(&str, &str)] = &[
    ("/", "commands"),
    ("@", "mention a file"),
    ("!", "shell command"),
    ("enter", "send"),
    ("alt+enter", "new line"),
    ("↑ ↓", "history"),
    ("ctrl+r", "search history"),
    ("ctrl+g", "edit in $EDITOR"),
    ("alt+p", "switch model"),
    ("esc", "stop the model"),
    ("esc esc", "rewind, or clear"),
    ("ctrl+o", "command output"),
    ("ctrl+v", "paste an image"),
    ("pgup pgdn", "scroll"),
    ("ctrl+f", "search"),
    ("alt+↑ ↓", "your messages"),
    ("ctrl+l", "redraw"),
    ("ctrl+d", "quit"),
];
const MENU_ROWS: usize = 8;
const BAR_MIN: usize = 8;
const INPUT_ROWS: usize = 12;

/// What reading the input ended with.
#[derive(Debug, PartialEq, Eq)]
pub enum Read {
    Text(String),
    /// Esc Esc on an empty input.
    Rewind,
    /// Ctrl-R: search what was sent (`left` holds what was in the input).
    History,
    /// Alt-P: the model picker.
    Model,
    /// Ctrl-D (or Ctrl-C twice): quit.
    Eof,
}

/// What the input asks of the session around it.
pub trait Host {
    fn busy(&self) -> bool;
    fn queued(&self) -> usize;
    /// The activity line and what hangs under it (the running command, queued messages).
    fn activity(&self, cols: usize) -> Vec<Line>;
    /// (model and effort, share of the context in use, cost)
    fn footer_parts(&self) -> (String, Option<f64>, String);
    fn interrupt(&self);
    fn on_paste(&mut self, data: &str) -> String;
    fn paste_image(&mut self) -> Result<String, String>;
    fn expand_last(&mut self, screen: &mut Screen) -> Option<String>;
    /// ↑ while the model works: the last queued message back, unless the model has read it.
    fn take_back(&mut self) -> Option<String>;
    fn for_history(&self, text: &str) -> String;
    fn expand_pastes(&self, text: &str) -> String;
    /// Text the working thread gives back (messages a stop left unsent), to go before what is typed.
    fn given_back(&mut self) -> Option<String>;
    /// The context-edit stage, while one plays: its rows.
    fn stage(&self, cols: usize, origin: (usize, usize), kind: &str) -> Option<Vec<Vec<meter::Cell>>>;
    /// Something the session wants said in the footer now.
    fn flash(&mut self) -> Option<(String, f64)>;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Finding {
    Typing,
    Moving,
}

pub struct InputArea {
    pub buffer: Buffer,
    pub history: History,
    pub files: FileIndex,
    pub commands: Vec<(String, String)>,
    pub needs_arg: BTreeSet<String>,
    pub vim: bool,
    pub left: String,
    pub bar_kind: String,
    find: Buffer,
    finding: Option<Finding>,
    found: (usize, usize),
    menu: Vec<(String, String, String)>,
    menu_at: usize,
    menu_closed: bool,
    help: bool,
    help_page: usize,
    flash_text: String,
    flash_until: Option<Instant>,
    last_esc: Option<Instant>,
    last_ctrl_c: Option<Instant>,
    last_ctrl_d: Option<Instant>,
    bar_origin: (usize, usize),
    started: Instant,
}

impl InputArea {
    pub fn new(
        history: History,
        files: FileIndex,
        commands: Vec<(String, String)>,
        needs_arg: BTreeSet<String>,
        vim: bool,
    ) -> InputArea {
        InputArea {
            buffer: Buffer::default(),
            history,
            files,
            commands,
            needs_arg,
            vim,
            left: String::new(),
            bar_kind: "wide".into(),
            find: Buffer::default(),
            finding: None,
            found: (0, 0),
            menu: Vec::new(),
            menu_at: 0,
            menu_closed: false,
            help: false,
            help_page: 0,
            flash_text: String::new(),
            flash_until: None,
            last_esc: None,
            last_ctrl_c: None,
            last_ctrl_d: None,
            bar_origin: (0, 12),
            started: Instant::now(),
        }
    }

    pub fn flash(&mut self, text: &str, seconds: f64) {
        self.flash_text = text.to_string();
        self.flash_until = Some(Instant::now() + Duration::from_secs_f64(seconds));
    }

    fn flashing(&self) -> bool {
        self.flash_until.is_some_and(|t| Instant::now() < t)
    }

    pub fn set_vim(&mut self, on: bool) {
        self.vim = on;
        self.buffer.mode = Mode::Insert;
    }

    fn shell_mode(&self) -> bool {
        self.buffer.text.starts_with('!')
    }

    fn menu_visible(&self) -> bool {
        !self.menu.is_empty() && !self.menu_closed
    }

    fn text_changed(&mut self) {
        self.menu_closed = false;
        self.help = false;
        let before = self.buffer.text[..self.buffer.cursor].to_string();
        self.menu = self.suggest(&before);
        self.menu_at = 0;
    }

    fn suggest(&mut self, before: &str) -> Vec<(String, String, String)> {
        if before.starts_with('/') && !before.contains(' ') && !before.contains('\n') {
            let starts: Vec<&(String, String)> = self.commands.iter().filter(|(c, _)| c.starts_with(before)).collect();
            let inside: Vec<&(String, String)> = self
                .commands
                .iter()
                .filter(|(c, _)| before.len() > 1 && c[1..].contains(&before[1..]) && !c.starts_with(before))
                .collect();
            return starts.into_iter().chain(inside).map(|(c, d)| (c.clone(), c.clone(), d.clone())).collect();
        }
        let word =
            if before.ends_with(char::is_whitespace) { "" } else { before.split_whitespace().last().unwrap_or("") };
        if let Some(q) = word.strip_prefix('@') {
            // a folder goes in without the space after it, and the menu stays open on what is inside it
            return self
                .files
                .matches(q, 30)
                .into_iter()
                .map(|p| {
                    (
                        format!("@{p}{}", if p.ends_with('/') { "" } else { " " }),
                        p.clone(),
                        if p.ends_with('/') { "folder".into() } else { String::new() },
                    )
                })
                .collect();
        }
        Vec::new()
    }

    fn accept_menu(&mut self) -> String {
        let insert = self.menu[self.menu_at].0.clone();
        let before = self.buffer.text[..self.buffer.cursor].to_string();
        let token =
            if insert.starts_with('/') { before.as_str() } else { before.split_whitespace().last().unwrap_or("") };
        let start = self.buffer.cursor - token.len();
        let rest = self.buffer.text[self.buffer.cursor..].to_string();
        let text = format!("{}{}{}", &self.buffer.text[..start], insert, rest);
        self.buffer.restore(&text, start + insert.len());
        self.text_changed();
        self.menu_closed = !insert.ends_with('/');
        insert
    }

    fn submit(&mut self, host: &dyn Host) -> Read {
        let text = self.buffer.text.clone();
        if !text.trim().is_empty() {
            // what a placeholder stands for: recalled later, "[Pasted text #1 +60 lines]" pointed at nothing
            let kept = host.for_history(&text);
            if !kept.trim().is_empty() && self.history.strings().last() != Some(&kept) {
                self.history.append(&kept);
            }
        }
        Read::Text(text)
    }

    fn clear_input(&mut self) {
        let t = self.buffer.text.clone();
        self.history.append(&t);
        let mode = self.buffer.mode;
        self.buffer.reset("");
        self.buffer.mode = mode; // cleared from vi's normal mode, it stays there
        self.text_changed();
        self.flash("Cleared · ↑ brings it back", 2.0);
    }

    fn placeholder_at(&self, before: bool) -> Option<(usize, usize)> {
        let pos = self.buffer.cursor;
        placeholders(&self.buffer.text)
            .into_iter()
            .find(|(a, b)| if before { *a < pos && pos <= *b } else { *a <= pos && pos < *b })
    }

    /// Read a message: returns when Enter sends it, or for a key the session acts on.
    pub fn read(&mut self, screen: &mut Screen, host: &mut dyn Host, prefill: &str) -> Read {
        self.buffer.reset(prefill);
        self.menu_closed = false;
        self.help = false;
        self.text_changed();
        if self.finding.is_some() {
            self.end_find(screen);
        }
        screen.log.bottom();
        let mut last_draw = Instant::now() - Duration::from_secs(1);
        let mut dirty = true;
        loop {
            if let Some(text) = host.given_back() {
                let typed = self.buffer.text.clone();
                let joined = if typed.trim().is_empty() { text.clone() } else { format!("{text}\n\n{typed}") };
                self.buffer.restore(&joined, text.len());
                dirty = true;
            }
            if let Some((text, secs)) = host.flash() {
                self.flash(&text, secs);
                dirty = true;
            }
            let animating = host.busy() || host.stage(1, (0, 1), "line").is_some();
            let frame = if animating { Duration::from_millis(33) } else { Duration::from_millis(250) };
            if dirty || screen.log.take_dirty() || last_draw.elapsed() >= frame {
                crate::trace("layout");
                let bottom = self.layout(screen, host);
                crate::trace("draw");
                screen.draw(&bottom);
                last_draw = Instant::now();
                dirty = false;
            }
            let Some(ev) = screen.poll(if animating { Duration::from_millis(33) } else { Duration::from_millis(120) })
            else {
                continue;
            };
            dirty = true;
            match ev {
                Ev::Resize => {}
                Ev::Copied(n) => self.flash(&format!("Copied {n} characters"), 2.0),
                Ev::Paste(data) => {
                    if self.finding.is_some() {
                        self.find.insert(&data.replace('\n', " "));
                        self.find_changed(screen);
                    } else {
                        let data = data.replace("\r\n", "\n").replace('\r', "\n");
                        let token = host.on_paste(&data);
                        self.buffer.insert(&token);
                        self.text_changed();
                    }
                }
                Ev::Key(k) => {
                    if let Some(r) = self.key(k, screen, host) {
                        return r;
                    }
                }
            }
        }
    }

    // ---- Ctrl-F ---------------------------------------------------------------------------------------------- //
    fn start_find(&mut self) {
        self.finding = Some(Finding::Typing);
        self.find.reset("");
        self.found = (0, 0);
    }

    fn find_changed(&mut self, screen: &Screen) {
        self.finding = Some(Finding::Typing);
        self.found = screen.log.search(&self.find.text, 0);
    }

    fn step_find(&mut self, screen: &Screen, step: i32) {
        self.finding = Some(Finding::Moving);
        if !self.find.text.is_empty() {
            self.found = screen.log.search(&self.find.text, step);
        }
    }

    fn end_find(&mut self, screen: &Screen) {
        self.finding = None;
        screen.log.end_search();
    }

    fn key(&mut self, k: KeyEvent, screen: &mut Screen, host: &mut dyn Host) -> Option<Read> {
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        let control = k.modifiers.contains(KeyModifiers::CONTROL);
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        // keys that work whatever has them
        if ctrl(&k, 'c') {
            if self.finding.is_some() {
                self.end_find(screen);
            } else if host.busy() {
                host.interrupt();
            } else if !self.buffer.text.is_empty() {
                self.clear_input();
            } else if self.last_ctrl_c.is_some_and(|t| t.elapsed().as_secs_f64() < 1.5) {
                return Some(Read::Eof);
            } else {
                self.last_ctrl_c = Some(Instant::now());
                self.flash("Press Ctrl-C again to quit", 1.5);
            }
            return None;
        }
        if ctrl(&k, 'o') {
            if let Some(f) = host.expand_last(screen) {
                self.flash(&f, 4.0);
            }
            return None;
        }
        if ctrl(&k, 'l') {
            screen.clear();
            return None;
        }
        match k.code {
            KeyCode::PageUp => {
                if self.help {
                    self.help_page = self.help_page.saturating_sub(1)
                } else {
                    screen.log.scroll(screen.log.page() as isize)
                }
                return None;
            }
            KeyCode::PageDown => {
                if self.help {
                    self.help_page += 1
                } else {
                    screen.log.scroll(-(screen.log.page() as isize))
                }
                return None;
            }
            KeyCode::End if screen.log.offset() > 0 && (self.buffer.text.is_empty() || control) => {
                screen.log.bottom();
                return None;
            }
            KeyCode::Up if alt || control => {
                if !screen.log.to_mark(-1) {
                    self.flash("No earlier message of yours", 1.5);
                }
                return None;
            }
            KeyCode::Down if alt || control => {
                screen.log.to_mark(1);
                return None;
            }
            _ => {}
        }
        if let Some(f) = self.finding {
            match k.code {
                KeyCode::Esc => self.end_find(screen),
                KeyCode::Enter | KeyCode::Up => self.step_find(screen, -1),
                KeyCode::Down => self.step_find(screen, 1),
                _ if ctrl(&k, 'f') || ctrl(&k, 'p') => self.step_find(screen, -1),
                _ if ctrl(&k, 'n') => self.step_find(screen, 1),
                KeyCode::Char('n') if f == Finding::Moving && !control && !alt => self.step_find(screen, -1),
                KeyCode::Char('N') if f == Finding::Moving && !control && !alt => self.step_find(screen, 1),
                KeyCode::Backspace => {
                    self.find.backspace();
                    self.find_changed(screen);
                }
                KeyCode::Char(c) if !control && !alt => {
                    self.find.insert(&c.to_string());
                    self.find_changed(screen);
                }
                _ => {}
            }
            return None;
        }
        if ctrl(&k, 'f') {
            self.start_find();
            return None;
        }
        let vi_normal = self.vim && self.buffer.mode == Mode::Normal;
        let menu = self.menu_visible();
        let busy = host.busy();
        // vi: Esc in insert mode goes to normal mode; in normal mode it does what Esc does here
        if k.code == KeyCode::Esc && !alt && self.vim && self.buffer.mode == Mode::Insert && !menu && !self.help {
            self.buffer.to_normal();
            return None;
        }
        match k.code {
            KeyCode::Enter if alt || shift || control => {
                self.buffer.insert("\n");
                self.text_changed();
            }
            KeyCode::Enter if menu => {
                let insert = self.menu[self.menu_at].0.clone();
                if insert.starts_with('/') {
                    self.accept_menu();
                    if self.needs_arg.contains(&insert) {
                        self.buffer.insert(" ");
                        self.text_changed();
                        return None;
                    }
                    return Some(self.submit(host));
                }
                self.accept_menu();
            }
            KeyCode::Enter => {
                if self.buffer.text[..self.buffer.cursor].ends_with('\\') {
                    self.buffer.backspace();
                    self.buffer.insert("\n");
                    self.text_changed();
                } else {
                    return Some(self.submit(host));
                }
            }
            KeyCode::Tab if menu => {
                self.accept_menu();
            }
            KeyCode::Up if menu => self.menu_at = (self.menu_at + self.menu.len() - 1) % self.menu.len(),
            KeyCode::Down if menu => self.menu_at = (self.menu_at + 1) % self.menu.len(),
            _ if menu && ctrl(&k, 'p') => self.menu_at = (self.menu_at + self.menu.len() - 1) % self.menu.len(),
            _ if menu && ctrl(&k, 'n') => self.menu_at = (self.menu_at + 1) % self.menu.len(),
            KeyCode::Up if self.help => self.help_page = self.help_page.saturating_sub(1),
            KeyCode::Down if self.help => self.help_page += 1,
            KeyCode::Up if self.buffer.text.is_empty() && busy && host.queued() > 0 => match host.take_back() {
                Some(t) => {
                    let n = t.len();
                    self.buffer.restore(&t, n);
                }
                None => self.flash("The model has read it already", 2.0),
            },
            KeyCode::Up if !vi_normal => self.buffer.up(&self.history),
            KeyCode::Down if !vi_normal => self.buffer.down(&self.history),
            KeyCode::Esc if !alt => {
                if menu {
                    self.menu_closed = true;
                } else if self.help {
                    self.help = false;
                } else if busy {
                    host.interrupt();
                } else if self.last_esc.is_some_and(|t| t.elapsed().as_secs_f64() < 1.0) {
                    self.last_esc = None;
                    if self.buffer.text.is_empty() {
                        return Some(Read::Rewind);
                    }
                    self.clear_input();
                } else {
                    self.last_esc = Some(Instant::now());
                    self.flash(
                        if self.buffer.text.is_empty() {
                            "Esc again to rewind"
                        } else {
                            "Esc again to clear the input"
                        },
                        1.0,
                    );
                }
            }
            _ if ctrl(&k, 'r') && !menu => {
                // also while the model works: looking through what was sent changes nothing it is doing
                self.left = self.buffer.text.clone();
                return Some(Read::History);
            }
            KeyCode::Char('p' | 'P') if alt => {
                if busy {
                    self.flash("Alt-P switches the model once it is done (esc stops it)", 2.0);
                } else {
                    self.left = self.buffer.text.clone();
                    return Some(Read::Model);
                }
            }
            _ if ctrl(&k, 'd') => {
                if !self.buffer.text.is_empty() {
                    self.buffer.delete();
                    self.text_changed();
                } else if busy && self.last_ctrl_d.is_none_or(|t| t.elapsed().as_secs_f64() > 3.0) {
                    // said here, not in the conversation: it is about this key, not about the work
                    self.last_ctrl_d = Some(Instant::now());
                    self.flash("The model is working: Esc stops the turn; Ctrl-D again stops it and quits", 3.0);
                } else {
                    return Some(Read::Eof);
                }
            }
            _ if ctrl(&k, 'g') && !menu => self.edit_in_editor(screen, host),
            _ if ctrl(&k, 'v') => match host.paste_image() {
                Ok(token) => {
                    self.buffer.insert(&token);
                    self.text_changed();
                }
                Err(why) => self.flash(&why, 4.0),
            },
            _ if ctrl(&k, 'j') => {
                self.buffer.insert("\n");
                self.text_changed();
            }
            KeyCode::Char('?') if self.buffer.text.is_empty() && !vi_normal && !control && !alt => {
                self.help = !self.help;
                self.help_page = 0;
            }
            _ if vi_normal => {
                if let KeyCode::Char(c) = k.code
                    && !control
                    && !alt
                {
                    self.buffer.vi_key(c);
                    self.text_changed();
                }
                match k.code {
                    KeyCode::Left => self.buffer.left(),
                    KeyCode::Right => self.buffer.right(),
                    KeyCode::Up => self.buffer.up(&self.history),
                    KeyCode::Down => self.buffer.down(&self.history),
                    _ => {}
                }
            }
            _ => {
                self.edit(k);
                self.text_changed();
            }
        }
        None
    }

    /// The usual (emacs) editing keys.
    fn edit(&mut self, k: KeyEvent) {
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        let control = k.modifiers.contains(KeyModifiers::CONTROL);
        let (ph_before, ph_after) = (self.placeholder_at(true), self.placeholder_at(false));
        let b = &mut self.buffer;
        match k.code {
            KeyCode::Backspace if alt || control => b.kill_word_back(),
            KeyCode::Backspace => match ph_before {
                Some((s, e)) => {
                    let t = format!("{}{}", &b.text[..s], &b.text[e..]);
                    b.restore(&t, s);
                }
                None => b.backspace(),
            },
            KeyCode::Delete => match ph_after {
                Some((s, e)) => {
                    let t = format!("{}{}", &b.text[..s], &b.text[e..]);
                    b.restore(&t, s);
                }
                None => b.delete(),
            },
            KeyCode::Left if alt || control => b.word_left(),
            KeyCode::Right if alt || control => b.word_right(),
            KeyCode::Left => b.left(),
            KeyCode::Right => b.right(),
            KeyCode::Home => b.home(),
            KeyCode::End => b.end(),
            KeyCode::Char(c) if control => match c {
                'a' => b.home(),
                'e' => b.end(),
                'b' => b.left(),
                'h' => b.backspace(),
                'k' => b.kill_line_end(),
                'u' => b.kill_line_start(),
                'w' => b.kill_word_back(),
                'y' => b.yank(),
                '_' | '/' | 'z' => b.undo(),
                _ => {}
            },
            KeyCode::Char(c) if alt => match c {
                'b' => b.word_left(),
                'f' => b.word_right(),
                'd' => b.kill_word_forward(),
                _ => {}
            },
            KeyCode::Char(c) => b.insert(&c.to_string()),
            KeyCode::Tab => b.insert("    "),
            _ => {}
        }
    }

    /// Ctrl-G: the message in $VISUAL or $EDITOR, the cursor at its end where the editor takes a line; what is saved
    /// comes back into the input to read over and send.
    fn edit_in_editor(&mut self, screen: &mut Screen, host: &dyn Host) {
        let text = host.expand_pastes(&self.buffer.text);
        let path = std::env::temp_dir().join(format!("emptyhand-{}.md", std::process::id()));
        if std::fs::write(&path, &text).is_err() {
            return;
        }
        let argv = editor_command(&path.to_string_lossy(), &text);
        screen.suspend();
        let code = std::process::Command::new(&argv[0]).args(&argv[1..]).status();
        screen.resume();
        match code {
            Err(_) => self.flash(&format!("Could not start the editor {}: set $VISUAL or $EDITOR", argv[0]), 4.0),
            Ok(s) if s.success() => {
                if let Ok(new) = std::fs::read_to_string(&path) {
                    let new = new.strip_suffix('\n').unwrap_or(&new).to_string();
                    let n = new.len();
                    self.buffer.restore(&new, n);
                }
            }
            Ok(_) => {}
        }
        let _ = std::fs::remove_file(&path);
    }

    // ---- layout ---------------------------------------------------------------------------------------------- //
    fn layout(&mut self, screen: &Screen, host: &dyn Host) -> Bottom {
        let cols = screen.cols as usize;
        let busy = host.busy();
        let mut lines: Vec<Line> = Vec::new();
        lines.push(if busy { Line::styled(St::fg("rule"), " ┆") } else { Line::default() });
        let stage = host.stage(cols, self.bar_origin, &self.bar_kind);
        if let Some(rows) = &stage {
            lines.extend(rows.iter().map(|r| meter::line(r)));
        } else if busy {
            lines.extend(host.activity(cols));
            lines.push(Line::default());
        }
        let rule = Line::styled(if self.shell_mode() { St::fg("shell") } else { St::fg("rule") }, &"─".repeat(cols));
        lines.push(rule.clone());
        let cursor;
        if self.finding.is_some() {
            let mut l = Line::default();
            l.push(St::fg("accent").bold(), "⌕ ");
            l.push(St::fg("dim"), "search: ");
            l.push(St::PLAIN, self.find.text.clone());
            cursor = Some((lines.len() as u16, (10 + width(&self.find.text[..self.find.cursor])) as u16));
            lines.push(l);
        } else {
            let (rows, at) = self.input_rows(cols, busy);
            let skip = (at.0 + 1).saturating_sub(INPUT_ROWS);
            let base = lines.len();
            lines.extend(rows.into_iter().skip(skip).take(INPUT_ROWS));
            cursor = Some(((base + at.0 - skip) as u16, at.1 as u16));
        }
        lines.push(rule);
        if self.menu_visible() {
            lines.extend(self.menu_lines(cols));
        } else if self.help {
            lines.extend(self.help_lines(cols, screen.rows as usize, busy));
        } else {
            lines.push(self.footer(cols, host, stage.is_some(), screen.palette));
        }
        Bottom { lines, cursor, gap: false }
    }

    /// The input as drawn (wrapped at the width, `› ` before the first row) and where its cursor is.
    fn input_rows(&self, cols: usize, busy: bool) -> (Vec<Line>, (usize, usize)) {
        let text = &self.buffer.text;
        if text.is_empty() {
            let mut l = Line::styled(St::fg("accent").bold(), "› ");
            let ph = if busy {
                "Write to the model; it reads this before its next step"
            } else {
                "Ask anything · / commands · @ files"
            };
            l.push(St::fg("dim"), fit(ph, cols.saturating_sub(3)));
            return (vec![l], (0, 2));
        }
        let room = cols.saturating_sub(2).max(1);
        let bangs = if text.starts_with("!!") {
            2
        } else if text.starts_with('!') {
            1
        } else {
            0
        };
        let mut rows: Vec<Line> = Vec::new();
        let mut at = (0, 2);
        let mut byte = 0;
        for (n, logical) in text.split('\n').enumerate() {
            let (mut line, mut used) = if n == 0 && bangs > 0 {
                (Line::styled(St::fg("shell").bold(), &format!("{} ", "!".repeat(bangs))), bangs + 1)
            } else if n == 0 {
                (Line::styled(St::fg("accent").bold(), "› "), 2)
            } else {
                (Line::raw("  "), 2)
            };
            let body = if n == 0 { &logical[bangs.min(logical.len())..] } else { logical };
            let body_start = byte + (logical.len() - body.len());
            if n == 0 && self.buffer.cursor <= bangs {
                at = (0, self.buffer.cursor);
            }
            let mut b = body_start;
            for ch in body.chars() {
                let w = char_width(ch);
                if used + w > room + 2 {
                    rows.push(std::mem::replace(&mut line, Line::raw("  ")));
                    used = 2;
                }
                if b == self.buffer.cursor {
                    at = (rows.len(), used);
                }
                line.push(St::PLAIN, ch.to_string());
                used += w;
                b += ch.len_utf8();
            }
            if b == self.buffer.cursor && self.buffer.cursor >= body_start {
                at = (rows.len(), used);
            }
            rows.push(line);
            byte += logical.len() + 1;
        }
        (rows, at)
    }

    /// The commands or files that match what is typed: the row Enter takes is marked and in the accent.
    fn menu_lines(&self, cols: usize) -> Vec<Line> {
        let start = self.menu_at.saturating_sub(MENU_ROWS / 2).min(self.menu.len().saturating_sub(MENU_ROWS));
        // as wide as the longest label of the whole list, so descriptions do not shift while it scrolls
        let label_w =
            (self.menu.iter().map(|r| width(&r.1)).max().unwrap_or(0) + 3).min(40).min(cols.saturating_sub(4).max(10));
        let mut out = Vec::new();
        for (i, (_, label, desc)) in self.menu.iter().enumerate().skip(start).take(MENU_ROWS) {
            let sel = i == self.menu_at;
            let mut l = Line::default();
            l.push(if sel { St::fg("accent") } else { St::PLAIN }, if sel { " ❯ " } else { "   " });
            l.push(
                if sel { St::fg("accent").bold() } else { St::PLAIN },
                pad(&fit(label, label_w.saturating_sub(1)), label_w),
            );
            if !desc.is_empty() && cols.saturating_sub(label_w + 4) >= 12 {
                l.push(if sel { St::fg("accent") } else { St::fg("dim") }, fit(desc, cols - label_w - 4));
            }
            l.trim_end();
            out.push(l);
        }
        if self.menu.len() > MENU_ROWS {
            out.push(Line::styled(
                St::fg("dim"),
                &format!("   {} of {} · ↑↓ for more", self.menu_at + 1, self.menu.len()),
            ));
        }
        out
    }

    /// The shortcuts in as many columns as fit, filled down the columns; paged when the screen is short.
    fn help_lines(&mut self, cols: usize, rows: usize, busy: bool) -> Vec<Line> {
        let key_w = SHORTCUTS.iter().map(|(k, _)| width(k)).max().unwrap_or(0) + 1;
        let what_w = SHORTCUTS.iter().map(|(_, w)| width(w)).max().unwrap_or(0) + 1;
        let ncols = ((cols.saturating_sub(1)) / (2 + key_w + what_w)).clamp(1, 3);
        let nrows = SHORTCUTS.len().div_ceil(ncols);
        let mut lines: Vec<Line> = Vec::new();
        for r in 0..nrows {
            let mut l = Line::default();
            for c in 0..ncols {
                if let Some((k, w)) = SHORTCUTS.get(c * nrows + r) {
                    l.push(St::fg("accent"), format!("  {}", pad(k, key_w)));
                    l.push(St::fg("dim"), pad(w, what_w));
                }
            }
            l.trim_end();
            lines.push(l);
        }
        let available = rows.saturating_sub(5 + if busy { 2 } else { 0 }).max(2);
        let paged = lines.len() > available;
        let count = if paged { available - 1 } else { available };
        let pages = lines.len().div_ceil(count).max(1);
        self.help_page = self.help_page.min(pages - 1);
        let mut out: Vec<Line> = lines.into_iter().skip(self.help_page * count).take(count).collect();
        if paged {
            out.push(Line::styled(St::fg("dim"), &format!(" {}/{pages} · ↑↓ more · esc close", self.help_page + 1)));
        }
        out
    }

    fn hints(&self, host: &dyn Host) -> Vec<(St, String)> {
        if self.finding.is_some() {
            let (which, count) = self.found;
            let got = if self.find.text.is_empty() {
                "type to search".to_string()
            } else if count > 0 {
                format!("{which} of {count}")
            } else {
                "no match".into()
            };
            return vec![(St::fg("accent"), got), (St::fg("dim"), " · enter/n older · N newer · esc close".into())];
        }
        if self.vim && self.buffer.mode == Mode::Normal {
            return vec![(St::fg("accent"), "-- NORMAL --".into()), (St::fg("dim"), " · i or a to type".into())];
        }
        if self.shell_mode() {
            return vec![
                (St::fg("shell").bold(), "! shell".into()),
                (St::fg("dim"), " · the model sees the output · !! keeps it private".into()),
            ];
        }
        if host.busy() {
            return vec![(St::fg("dim"), "enter queues a message".into())];
        }
        vec![(St::fg("dim"), "? for shortcuts".into())]
    }

    /// The model and a hint on the left; context and cost on the right. A row too short for it all first shortens
    /// the bar, then gives things up in this order: the bar (a percentage stays), the cost, the hint, the rest of the
    /// right side. Something just said (a flash) takes the hint's place and is never given up.
    fn footer(&mut self, cols: usize, host: &dyn Host, staging: bool, p: &crate::style::Palette) -> Line {
        let (model, level, tail) = host.footer_parts();
        let flash_now = self.flashing() && self.finding.is_none();
        let hint: Vec<(St, String)> =
            if flash_now { vec![(St::fg("warn"), self.flash_text.clone())] } else { self.hints(host) };
        let flash = flash_now || self.finding.is_some();
        let pieces: Vec<&str> = tail.split(" · ").filter(|t| !t.is_empty()).collect();
        let cost: Vec<&str> = pieces.iter().copied().filter(|t| t.contains('$')).collect();
        let boxed: Vec<&str> = pieces.iter().copied().filter(|t| !t.contains('$')).collect();
        let size = |f: &[(St, String)]| f.iter().map(|(_, t)| width(t)).sum::<usize>();
        let nominal = if level.is_some() { meter::bar_width(cols, &self.bar_kind) } else { 0 };
        let build = |n: usize, with_cost: bool, with_hint: bool, with_box: bool, p: &crate::style::Palette| {
            let label = if n > 0 {
                "context ".to_string()
            } else if let Some(l) = level {
                format!("{}% context", crate::style::py_round(l * 100.0) as i64)
            } else {
                String::new()
            };
            let mut right: Vec<(St, String)> = Vec::new();
            if !label.is_empty() {
                right.push((St::fg("dim"), label.clone()));
            }
            if n > 0 {
                let cells = meter::footer(level.unwrap_or(0.0), n, p, &self.bar_kind);
                if staging {
                    right.push((St::PLAIN, " ".repeat(cells.len())));
                } else {
                    right.extend(cells.iter().map(|c| (c.style(), c.ch.to_string())));
                }
            }
            for t in cost.iter().filter(|_| with_cost).chain(boxed.iter().filter(|_| with_box)) {
                let sep = if right.is_empty() { "" } else { "   " };
                right.push((St::fg("dim"), format!("{sep}{t}")));
            }
            right.push((St::PLAIN, "  ".into()));
            let mut left: Vec<(St, String)> = vec![(St::fg("dim"), format!("  {model}"))];
            if with_hint {
                left.push((St::PLAIN, "   ".into()));
                left.extend(hint.iter().cloned());
            }
            (left, right, n, label)
        };
        let mut chosen = None;
        for (bar, with_cost, with_hint, with_box) in [
            (true, true, true, true),
            (false, true, true, true),
            (false, false, true, true),
            (false, false, flash, true),
            (false, false, flash, false),
        ] {
            let (mut left, mut right, mut n, mut label) =
                build(if bar { nominal } else { 0 }, with_cost, with_hint, with_box, p);
            let over = (size(&left) + size(&right) + 2) as isize - cols as isize;
            if over > 0 && n as isize - over >= BAR_MIN as isize {
                (left, right, n, label) = build(n - over as usize, with_cost, with_hint, with_box, p);
            } else if over > 0 {
                continue;
            }
            chosen = Some((left, right, n, label));
            break;
        }
        let (left, right, n, label) = chosen.unwrap_or_else(|| {
            let left = if flash {
                std::iter::once((St::PLAIN, "  ".to_string())).chain(hint.iter().cloned()).collect()
            } else {
                vec![(St::fg("dim"), format!("  {}", fit(&model, cols.saturating_sub(4).max(1))))]
            };
            (left, Vec::new(), 0, String::new())
        });
        self.bar_origin = (cols.saturating_sub(size(&right)) + width(&label), if n > 0 { n } else { 12 });
        let mut line = Line::default();
        line.extend(left.clone());
        line.push(St::PLAIN, " ".repeat(cols.saturating_sub(size(&left) + size(&right))));
        line.extend(right);
        let _ = self.started;
        line
    }
}

/// $VISUAL or $EDITOR (else nano or vi) on `path`, told to put the cursor at the end of `text` where its command line
/// takes a place to start at.
pub fn editor_command(path: &str, text: &str) -> Vec<String> {
    let raw = std::env::var("VISUAL")
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var("EDITOR").ok().filter(|v| !v.is_empty()))
        .unwrap_or_else(|| if which("nano").is_some() { "nano".into() } else { "vi".into() });
    let mut argv: Vec<String> = split_words(&raw);
    if argv.is_empty() {
        argv.push("vi".into());
    }
    let lines: Vec<&str> = text.split('\n').collect();
    let (line, col) = (lines.len(), lines.last().map_or(0, |l| l.chars().count()) + 1);
    let found = which(&argv[0]);
    let real = found.as_ref().and_then(|p| std::fs::canonicalize(p).ok()).or(found);
    let name =
        real.as_ref().and_then(|p| p.file_name()).map_or_else(|| argv[0].clone(), |n| n.to_string_lossy().into_owned());
    let name = name.split('.').next().unwrap_or("").to_string();
    match name.as_str() {
        "vim" | "nvim" | "gvim" | "mvim" => argv.push("+normal! G$".into()),
        "vi" | "nvi" | "pico" => argv.push(format!("+{line}")),
        "nano" | "rnano" => argv.push(format!("+{line},{col}")),
        "emacs" | "emacsclient" | "micro" => argv.push(format!("+{line}:{col}")),
        _ => {}
    }
    argv.push(path.to_string());
    argv
}

fn split_words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut any = false;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('"'), '\\') => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            (Some(_), c) => cur.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                any = true;
            }
            (None, '\\') => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            (None, c) if c.is_whitespace() => {
                if !cur.is_empty() || any {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            (None, c) => cur.push(c),
        }
    }
    if !cur.is_empty() || any {
        out.push(cur);
    }
    out
}

pub fn which(name: &str) -> Option<std::path::PathBuf> {
    let p = std::path::Path::new(name);
    if p.components().count() > 1 {
        return p.is_file().then(|| p.to_path_buf());
    }
    let exts: Vec<String> = if cfg!(windows) {
        vec![String::new(), ".exe".into(), ".cmd".into(), ".bat".into()]
    } else {
        vec![String::new()]
    };
    std::env::split_paths(&std::env::var_os("PATH")?)
        .find_map(|dir| exts.iter().map(|e| dir.join(format!("{name}{e}"))).find(|c| c.is_file()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_commands_split_as_a_shell_would() {
        assert_eq!(split_words("code --wait"), ["code", "--wait"]);
        assert_eq!(split_words("'my editor' -x"), ["my editor", "-x"]);
        assert_eq!(split_words(r"vim\ x"), ["vim x"]);
    }
}
