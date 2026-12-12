//! The full screen the session runs on: the alternate screen, set up once and left once at the end. The log fills
//! what the bottom (the input, or a question in its place) leaves; the wheel scrolls it, a drag copies from it.
//! Leaving gives the terminal back as it was (lines wrap, the cursor shows, no mouse reports, no bracketed paste) and
//! writes the conversation into the terminal's scrollback, as other coding agents leave it.

use crate::log::Log;
use crate::style::{self, Palette};
use crate::text::{Line, width};
use crossterm::event::{self, KeyEvent, MouseButton, MouseEventKind};
#[cfg(not(unix))]
use crossterm::event::{Event, KeyEventKind};
use crossterm::{execute, queue, terminal};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use std::io::{Stdout, Write};
use std::sync::Arc;
use std::time::Duration;

/// What the bottom of the screen shows below the log: its lines, where the cursor goes in them, and whether a blank
/// row sets it apart from the log (a question does; the input has its own first row).
#[derive(Default)]
pub struct Bottom {
    pub lines: Vec<Line>,
    pub cursor: Option<(u16, u16)>,
    pub gap: bool,
}

pub enum Ev {
    Key(KeyEvent),
    Paste(String),
    /// A drag over the log was copied: how many characters.
    Copied(usize),
    Resize,
}

/// The terminal's own input on Unix: read here, as the bytes come, so the terminal's answers to the screen's
/// questions (its background, its colour scheme) are taken out of the keyboard's stream instead of typed.
#[cfg(unix)]
struct UnixInput {
    parser: crate::vtin::Parser,
    queue: std::collections::VecDeque<crate::vtin::In>,
    last_byte: std::time::Instant,
}

#[cfg(unix)]
impl UnixInput {
    /// Read what has come within `timeout`, into the queue.
    fn fill(&mut self, timeout: Duration) {
        use rustix::event::{PollFd, PollFlags, poll};
        let stdin = rustix::stdio::stdin();
        let wait = if self.parser.waiting() { timeout.min(Duration::from_millis(50)) } else { timeout };
        let mut fds = [PollFd::new(&stdin, PollFlags::IN)];
        let ts = rustix::event::Timespec { tv_sec: wait.as_secs() as _, tv_nsec: wait.subsec_nanos() as _ };
        let ready = poll(&mut fds, Some(&ts)).unwrap_or(0) > 0;
        if ready {
            let mut buf = [0u8; 4096];
            if let Ok(n) = rustix::io::read(stdin, &mut buf)
                && n > 0
            {
                self.last_byte = std::time::Instant::now();
                let evs = self.parser.feed(&buf[..n]);
                self.queue.extend(evs);
                return;
            }
        }
        // a lone Esc (or Esc and a key) waits for what may follow it only briefly
        if self.parser.waiting() && self.last_byte.elapsed() >= Duration::from_millis(50) {
            let evs = self.parser.flush();
            self.queue.extend(evs);
        }
    }
}

pub struct Screen {
    term: Option<Terminal<CrosstermBackend<Stdout>>>,
    #[cfg(unix)]
    input: UnixInput,
    /// The theme follows the terminal's background ("auto").
    theme_auto: bool,
    /// Mode 2031 as the terminal first reported it (None: it did not answer), and whether this session set it.
    mode2031: Option<String>,
    owns_2031: bool,
    pub log: Arc<Log>,
    pub palette: &'static Palette,
    pub mouse: bool,
    mouse_on: bool,
    pub cols: u16,
    pub rows: u16,
    log_rows: u16,
}

/// The sequences that give a terminal back as it was, whatever state a crash left it in.
pub const RESTORE: &str =
    "\x1b[?2004l\x1b[?1006l\x1b[?1015l\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[?1049l\x1b[?7h\x1b[?25h";

impl Screen {
    /// Open the full screen. `theme` is the setting: dark, light, or auto (asked of the terminal, on Unix).
    pub fn open(log: Arc<Log>, theme: &str, mouse: bool) -> std::io::Result<Screen> {
        terminal::enable_raw_mode()?;
        let mut out = std::io::stdout();
        execute!(
            out,
            terminal::EnterAlternateScreen,
            event::EnableBracketedPaste,
            terminal::Clear(terminal::ClearType::All)
        )?;
        if mouse {
            execute!(out, event::EnableMouseCapture)?;
        }
        let (cols, rows) = terminal::size().unwrap_or((80, 24));
        let term = Terminal::new(CrosstermBackend::new(out))?;
        // a panic would leave raw mode and the alternate screen behind: put the terminal back first
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = terminal::disable_raw_mode();
            let mut o = std::io::stdout();
            let _ = o.write_all(RESTORE.as_bytes());
            let _ = o.flush();
            hook(info);
        }));
        log.set_size(cols as usize, rows as usize, false);
        let auto = style::named(theme).is_none();
        let palette = style::palette(style::detect(Some(theme), None));
        let mut screen = Screen {
            term: Some(term),
            #[cfg(unix)]
            input: UnixInput {
                parser: Default::default(),
                queue: Default::default(),
                last_byte: std::time::Instant::now(),
            },
            theme_auto: false,
            mode2031: None,
            owns_2031: false,
            log,
            palette,
            mouse,
            mouse_on: mouse,
            cols,
            rows,
            log_rows: rows,
        };
        style::set_current(palette);
        if auto {
            screen.ask_background();
            screen.set_auto(true);
        }
        Ok(screen)
    }

    /// Ask the terminal for its background (OSC 11) and wait a moment for the answer (Unix: on Windows the answer
    /// would arrive as typed keys). What is typed meanwhile is kept.
    fn ask_background(&mut self) {
        #[cfg(unix)]
        {
            self.raw("\x1b]11;?\x1b\\");
            let end = std::time::Instant::now() + Duration::from_millis(200);
            while std::time::Instant::now() < end {
                self.input.fill(Duration::from_millis(20));
                let at = self
                    .input
                    .queue
                    .iter()
                    .position(|e| matches!(e, crate::vtin::In::Report(crate::vtin::Report::Background(_))));
                if let Some(i) = at {
                    if let Some(crate::vtin::In::Report(crate::vtin::Report::Background(bg))) =
                        self.input.queue.remove(i)
                        && let Some(name) = style::background_theme(&bg)
                    {
                        self.set_palette(style::palette(name));
                    }
                    return;
                }
            }
        }
    }

    /// Draw in palette `p` from now on (the whole screen again).
    pub fn set_palette(&mut self, p: &'static Palette) {
        if !std::ptr::eq(self.palette, p) {
            self.palette = p;
            style::set_current(p);
            self.clear();
        }
    }

    /// Follow the terminal's colour scheme (auto) or not: mode 2031 is asked about, and set while following when the
    /// terminal can tell of changes; left as it was found otherwise.
    pub fn set_auto(&mut self, on: bool) {
        if self.theme_auto == on {
            return;
        }
        self.theme_auto = on;
        if !cfg!(unix) {
            return;
        }
        if on {
            if self.mode2031.is_none() {
                self.raw("\x1b[?2031$p");
            } else {
                self.subscribe();
            }
        } else if self.owns_2031 {
            self.raw("\x1b[?2031l");
            self.owns_2031 = false;
        }
    }

    fn subscribe(&mut self) {
        if !self.theme_auto || !matches!(self.mode2031.as_deref(), Some("1" | "2" | "3")) {
            return;
        }
        if self.mode2031.as_deref() == Some("2") && !self.owns_2031 {
            self.raw("\x1b[?2031h");
            self.owns_2031 = true;
        }
        self.raw("\x1b[?996n");
    }

    /// /theme auto: ask the terminal for its background again.
    pub fn refresh_background(&mut self) {
        if cfg!(unix) {
            self.raw("\x1b]11;?\x1b\\");
        }
    }

    pub fn theme_auto(&self) -> bool {
        self.theme_auto
    }

    #[cfg(unix)]
    fn report(&mut self, r: crate::vtin::Report) {
        use crate::vtin::Report;
        match r {
            Report::Mode2031(m) => {
                if self.mode2031.is_none() {
                    self.mode2031 = Some(m); // the original mode, not our own enablement
                    self.subscribe();
                }
            }
            Report::Scheme(n) => {
                let name = match n.as_str() {
                    "1" => Some("dark"),
                    "2" => Some("light"),
                    _ => None,
                };
                if let (Some(name), true) = (name, self.theme_auto) {
                    self.set_palette(style::palette(name));
                }
            }
            Report::Background(bg) => {
                if let (Some(name), true) = (style::background_theme(&bg), self.theme_auto) {
                    self.set_palette(style::palette(name));
                }
            }
        }
    }

    pub fn set_mouse(&mut self, on: bool) {
        self.mouse = on;
        if on != self.mouse_on {
            let mut out = std::io::stdout();
            let _ =
                if on { execute!(out, event::EnableMouseCapture) } else { execute!(out, event::DisableMouseCapture) };
            self.mouse_on = on;
        }
    }

    /// Whatever drew over the screen (another program, a crash): drawn whole again.
    pub fn clear(&mut self) {
        if let Some(t) = &mut self.term {
            let _ = t.clear();
        }
    }

    /// Hand the terminal to another program (an editor): the normal screen, cooked mode; `resume` takes it back.
    pub fn suspend(&mut self) {
        let mut out = std::io::stdout();
        let _ = execute!(
            out,
            event::DisableMouseCapture,
            event::DisableBracketedPaste,
            terminal::LeaveAlternateScreen,
            crossterm::cursor::Show
        );
        let _ = terminal::disable_raw_mode();
    }

    pub fn resume(&mut self) {
        let _ = terminal::enable_raw_mode();
        let mut out = std::io::stdout();
        let _ = execute!(
            out,
            terminal::EnterAlternateScreen,
            event::EnableBracketedPaste,
            terminal::Clear(terminal::ClearType::All)
        );
        if self.mouse {
            let _ = execute!(out, event::EnableMouseCapture);
        }
        self.mouse_on = self.mouse;
        self.clear();
    }

    /// Write raw bytes to the terminal (OSC 52 for the clipboard, a bell).
    pub fn raw(&mut self, s: &str) {
        let mut out = std::io::stdout();
        let _ = out.write_all(s.as_bytes());
        let _ = out.flush();
    }

    /// Draw the log and `bottom` under it.
    pub fn draw(&mut self, bottom: &Bottom) {
        let (cols, rows) = terminal::size().unwrap_or((self.cols, self.rows));
        self.cols = cols.max(1);
        self.rows = rows.max(1);
        let gap = u16::from(bottom.gap);
        let want = bottom.lines.len() as u16 + gap;
        let bottom_rows = want.min(self.rows.saturating_sub(1).max(1));
        let log_rows = self.rows.saturating_sub(bottom_rows);
        self.log_rows = log_rows;
        self.log.set_size(self.cols as usize, log_rows as usize, false);
        let view = if log_rows > 0 { self.log.view(log_rows as usize) } else { Vec::new() };
        let p = self.palette;
        let Some(term) = &mut self.term else { return };
        let _ = term.draw(|f| {
            let area = f.area();
            let buf = f.buffer_mut();
            for (i, line) in view.iter().enumerate() {
                put(buf, area, i as u16, line, p);
            }
            let skip = (bottom.lines.len() as u16 + gap).saturating_sub(bottom_rows) as usize;
            for (i, line) in bottom.lines.iter().skip(skip).enumerate() {
                put(buf, area, log_rows + gap.min(bottom_rows) + i as u16, line, p);
            }
            if let Some((row, col)) = bottom.cursor {
                let y = (log_rows + gap + row).saturating_sub(skip as u16);
                if y < area.height {
                    f.set_cursor_position((col.min(area.width.saturating_sub(1)), y));
                }
            }
        });
    }

    /// The next thing that happens within `timeout`; the mouse over the log is handled here.
    pub fn poll(&mut self, timeout: Duration) -> Option<Ev> {
        #[cfg(unix)]
        {
            if self.input.queue.is_empty() {
                self.input.fill(timeout);
            }
            let (cols, rows) = terminal::size().unwrap_or((self.cols, self.rows));
            if (cols, rows) != (self.cols, self.rows) {
                return Some(Ev::Resize);
            }
            match self.input.queue.pop_front()? {
                crate::vtin::In::Key(k) => Some(Ev::Key(k)),
                crate::vtin::In::Paste(p) => Some(Ev::Paste(p)),
                crate::vtin::In::Mouse(m) => self.mouse_event(m),
                crate::vtin::In::Report(r) => {
                    self.report(r);
                    Some(Ev::Resize)
                }
            }
        }
        #[cfg(not(unix))]
        {
            if !event::poll(timeout).unwrap_or(false) {
                return None;
            }
            match event::read().ok()? {
                Event::Key(k) if k.kind != KeyEventKind::Release => Some(Ev::Key(k)),
                Event::Paste(s) => Some(Ev::Paste(s)),
                Event::Resize(_, _) => Some(Ev::Resize),
                Event::Mouse(m) => self.mouse_event(m),
                _ => None,
            }
        }
    }

    fn mouse_event(&mut self, m: crossterm::event::MouseEvent) -> Option<Ev> {
        {
            let in_log = m.row < self.log_rows;
            match m.kind {
                MouseEventKind::ScrollUp => self.log.scroll(3),
                MouseEventKind::ScrollDown => self.log.scroll(-3),
                MouseEventKind::Down(MouseButton::Left) if in_log => self.log.press(m.row as usize, m.column as usize),
                MouseEventKind::Drag(MouseButton::Left) => self.log.drag(m.row as usize, m.column as usize),
                MouseEventKind::Up(_) => {
                    let text = self.log.release();
                    if !text.is_empty() {
                        copy_to_clipboard(&text, self);
                        return Some(Ev::Copied(text.chars().count()));
                    }
                }
                _ => {}
            }
            Some(Ev::Resize)
        }
    }

    /// Leave the full screen: the terminal as it was, then the conversation into its scrollback and `goodbye`.
    pub fn close(&mut self, scrollback: &[Line], goodbye: &str) {
        if self.owns_2031 {
            self.raw("\x1b[?2031l");
            self.owns_2031 = false;
        }
        let Some(term) = self.term.take() else { return };
        drop(term);
        let mut out = std::io::stdout();
        let _ = queue!(out, event::DisableBracketedPaste, event::DisableMouseCapture, terminal::LeaveAlternateScreen);
        let _ = out.write_all(b"\x1b[?7h\x1b[?25h");
        let _ = terminal::disable_raw_mode();
        let p = self.palette;
        for line in scrollback {
            let mut s = String::new();
            for (st, t) in &line.spans {
                let code = style::sgr(*st, p);
                if code.is_empty() {
                    s.push_str(t);
                } else {
                    s.push_str(&code);
                    s.push_str(t);
                    s.push_str("\x1b[0m");
                }
            }
            let _ = out.write_all(format!("{s}\x1b[0m\r\n").as_bytes());
        }
        if !goodbye.is_empty() {
            let dim = style::sgr(crate::text::St::fg("dim"), p);
            let _ = out.write_all(format!("{dim}{goodbye}\x1b[0m\r\n").as_bytes());
        }
        let _ = out.flush();
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        if self.term.is_some() {
            self.close(&[], "");
        }
    }
}

fn put(buf: &mut ratatui::buffer::Buffer, area: Rect, y: u16, line: &Line, p: &Palette) {
    if y >= area.height {
        return;
    }
    let mut x = 0u16;
    for (st, t) in &line.spans {
        if x >= area.width {
            break;
        }
        let room = (area.width - x) as usize;
        let (nx, _) = buf.set_stringn(x, y, t, room, style::to_ratatui(*st, p));
        x = nx.max(x + width(t).min(room) as u16);
    }
}

/// pbcopy, wl-copy or xclip when there is one (and no ssh); otherwise OSC 52, which asks the terminal itself.
pub fn copy_to_clipboard(text: &str, screen: &mut Screen) {
    let remote = std::env::var_os("SSH_CONNECTION").is_some();
    let tools: &[&[&str]] = if cfg!(windows) {
        &[&["clip.exe"]]
    } else {
        &[&["pbcopy"], &["wl-copy"], &["xclip", "-selection", "clipboard"]]
    };
    if !remote {
        for cmd in tools {
            let Ok(mut child) = std::process::Command::new(cmd[0])
                .args(&cmd[1..])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
            else {
                continue;
            };
            if let Some(mut stdin) = child.stdin.take() {
                let data: Vec<u8> = if cfg!(windows) {
                    // clip.exe reads the console's code page; UTF-16 with a BOM is read as such
                    let mut v = vec![0xff, 0xfe];
                    v.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
                    v
                } else {
                    text.as_bytes().to_vec()
                };
                let _ = stdin.write_all(&data);
            }
            if child.wait().is_ok_and(|s| s.success()) {
                return;
            }
            break;
        }
    }
    use base64::Engine;
    screen.raw(&format!("\x1b]52;c;{}\x07", base64::engine::general_purpose::STANDARD.encode(text.as_bytes())));
}
