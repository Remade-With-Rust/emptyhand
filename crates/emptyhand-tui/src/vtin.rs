//! What a terminal sends: keys, mouse reports, pasted text, and its answers to the screen's questions (the background
//! colour, the colour-scheme notifications of mode 2031). The reports share the keyboard's stream; read as keys they
//! would type "11;rgb:…" into the input. A report that arrives split across reads is held until it is whole, and a
//! lone Esc still acts once nothing follows it.

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};

#[derive(Debug, PartialEq, Eq, Clone)]
pub enum Report {
    /// CSI ? 997 ; N n: the terminal's colour scheme changed or was asked for (1 dark, 2 light).
    Scheme(String),
    /// CSI ? 2031 ; N $ y: whether the terminal can tell of scheme changes (0 unknown, 1 set, 2 reset, 3/4 permanent).
    Mode2031(String),
    /// OSC 11 ; rgb:… : the background colour.
    Background(String),
}

#[derive(Debug, PartialEq, Eq, Clone)]
pub enum In {
    Key(KeyEvent),
    Paste(String),
    Mouse(MouseEvent),
    Report(Report),
}

fn key(code: KeyCode, mods: KeyModifiers) -> In {
    In::Key(KeyEvent { code, modifiers: mods, kind: KeyEventKind::Press, state: KeyEventState::NONE })
}

/// Modifiers as xterm numbers them: 1 + (1 shift, 2 alt, 4 ctrl).
fn mods(n: u32) -> KeyModifiers {
    let b = n.saturating_sub(1);
    let mut m = KeyModifiers::NONE;
    if b & 1 != 0 {
        m |= KeyModifiers::SHIFT;
    }
    if b & 2 != 0 {
        m |= KeyModifiers::ALT;
    }
    if b & 4 != 0 {
        m |= KeyModifiers::CONTROL;
    }
    m
}

fn control(b: u8) -> Option<In> {
    Some(match b {
        b'\r' => key(KeyCode::Enter, KeyModifiers::NONE),
        b'\n' => key(KeyCode::Char('j'), KeyModifiers::CONTROL),
        b'\t' => key(KeyCode::Tab, KeyModifiers::NONE),
        0x7f | 0x08 => key(KeyCode::Backspace, KeyModifiers::NONE),
        0x00 => key(KeyCode::Char(' '), KeyModifiers::CONTROL),
        0x01..=0x1a => key(KeyCode::Char((b - 1 + b'a') as char), KeyModifiers::CONTROL),
        0x1c => key(KeyCode::Char('\\'), KeyModifiers::CONTROL),
        0x1d => key(KeyCode::Char(']'), KeyModifiers::CONTROL),
        0x1e => key(KeyCode::Char('^'), KeyModifiers::CONTROL),
        0x1f => key(KeyCode::Char('_'), KeyModifiers::CONTROL),
        _ => return None,
    })
}

#[derive(Default)]
pub struct Parser {
    pending: Vec<u8>,
    paste: Option<Vec<u8>>,
}

const PASTE_END: &[u8] = b"\x1b[201~";

impl Parser {
    /// Whether bytes are held waiting for the rest of a sequence (a lone Esc among them).
    pub fn waiting(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<In> {
        self.pending.extend_from_slice(bytes);
        let mut out = Vec::new();
        loop {
            if let Some(p) = &mut self.paste {
                match find(&self.pending, PASTE_END) {
                    Some(at) => {
                        p.extend_from_slice(&self.pending[..at]);
                        let text = String::from_utf8_lossy(p).into_owned();
                        self.paste = None;
                        self.pending.drain(..at + PASTE_END.len());
                        out.push(In::Paste(text));
                        continue;
                    }
                    None => {
                        // keep what could be the start of the end marker
                        let keep =
                            (1..PASTE_END.len()).rev().find(|k| self.pending.ends_with(&PASTE_END[..*k])).unwrap_or(0);
                        let n = self.pending.len() - keep;
                        p.extend_from_slice(&self.pending[..n]);
                        self.pending.drain(..n);
                        return out;
                    }
                }
            }
            if self.pending.is_empty() {
                return out;
            }
            match self.one() {
                Step::Event(e, n) => {
                    self.pending.drain(..n);
                    if let Some(e) = e {
                        out.push(e);
                    }
                }
                Step::More => return out,
            }
        }
    }

    /// Nothing more came for a while: what is held is what it is (a lone Esc is the Esc key; Esc and a key, Alt
    /// and it). A report cut short is dropped rather than typed.
    pub fn flush(&mut self) -> Vec<In> {
        let held = std::mem::take(&mut self.pending);
        if held.is_empty() {
            return Vec::new();
        }
        if held.starts_with(b"\x1b]") || held.starts_with(b"\x1b[?997") || held.starts_with(b"\x1b[?2031") {
            return Vec::new();
        }
        if held == b"\x1b" {
            return vec![key(KeyCode::Esc, KeyModifiers::NONE)];
        }
        let mut out = Vec::new();
        if held[0] == 0x1b {
            out.push(key(KeyCode::Esc, KeyModifiers::NONE));
            out.extend(self.feed(&held[1..]));
            let rest = std::mem::take(&mut self.pending);
            out.extend(String::from_utf8_lossy(&rest).chars().map(|c| key(KeyCode::Char(c), KeyModifiers::NONE)));
            return out;
        }
        out.extend(String::from_utf8_lossy(&held).chars().map(|c| key(KeyCode::Char(c), KeyModifiers::NONE)));
        out
    }

    fn one(&mut self) -> Step {
        let b = &self.pending;
        let c = b[0];
        if c != 0x1b {
            if let Some(e) = control(c) {
                return Step::Event(Some(e), 1);
            }
            // one UTF-8 character
            let len = match c {
                0x00..=0x7f => 1,
                0xc0..=0xdf => 2,
                0xe0..=0xef => 3,
                0xf0..=0xf7 => 4,
                _ => return Step::Event(None, 1),
            };
            if b.len() < len {
                return Step::More;
            }
            return match std::str::from_utf8(&b[..len]).ok().and_then(|s| s.chars().next()) {
                Some(ch) => Step::Event(Some(key(KeyCode::Char(ch), KeyModifiers::NONE)), len),
                None => Step::Event(None, 1),
            };
        }
        let Some(&n) = b.get(1) else { return Step::More };
        match n {
            b'[' => self.csi(),
            b'O' => {
                let Some(&k) = b.get(2) else { return Step::More };
                let code = match k {
                    b'A' => KeyCode::Up,
                    b'B' => KeyCode::Down,
                    b'C' => KeyCode::Right,
                    b'D' => KeyCode::Left,
                    b'H' => KeyCode::Home,
                    b'F' => KeyCode::End,
                    b'P'..=b'S' => KeyCode::F(k - b'P' + 1),
                    _ => return Step::Event(None, 3),
                };
                Step::Event(Some(key(code, KeyModifiers::NONE)), 3)
            }
            b']' => {
                // OSC: to BEL or ST
                let mut j = 2;
                while j < b.len() {
                    if b[j] == 0x07 {
                        return Step::Event(osc(&b[2..j]), j + 1);
                    }
                    if b[j] == 0x1b {
                        if j + 1 >= b.len() {
                            return Step::More;
                        }
                        if b[j + 1] == b'\\' {
                            return Step::Event(osc(&b[2..j]), j + 2);
                        }
                        return Step::Event(None, j);
                    }
                    j += 1;
                }
                if b.len() > 512 { Step::Event(None, b.len()) } else { Step::More }
            }
            0x1b => Step::Event(Some(key(KeyCode::Esc, KeyModifiers::NONE)), 1),
            _ => {
                // Alt and a key: Esc then the key
                let mut inner = Parser { pending: b[1..].to_vec(), paste: None };
                match inner.one() {
                    Step::More => Step::More,
                    Step::Event(Some(In::Key(mut k)), used) => {
                        k.modifiers |= KeyModifiers::ALT;
                        Step::Event(Some(In::Key(k)), used + 1)
                    }
                    Step::Event(e, used) => Step::Event(e, used + 1),
                }
            }
        }
    }

    fn csi(&mut self) -> Step {
        let b = &self.pending;
        let mut j = 2;
        while j < b.len() && (0x30..=0x3f).contains(&b[j]) {
            j += 1;
        }
        let pend = j;
        while j < b.len() && (0x20..=0x2f).contains(&b[j]) {
            j += 1;
        }
        if j >= b.len() {
            return if b.len() > 64 { Step::Event(None, b.len()) } else { Step::More };
        }
        let fin = b[j];
        let used = j + 1;
        if !(0x40..=0x7e).contains(&fin) {
            return Step::Event(None, used);
        }
        let params = String::from_utf8_lossy(&b[2..pend]).into_owned();
        let inter = String::from_utf8_lossy(&b[pend..j]).into_owned();
        if params == "200" && fin == b'~' {
            self.paste = Some(Vec::new());
            return Step::Event(None, used);
        }
        if let Some(rest) = params.strip_prefix('<') {
            return Step::Event(mouse(rest, fin), used);
        }
        if let Some(rest) = params.strip_prefix('?') {
            let parts: Vec<&str> = rest.split(';').collect();
            return Step::Event(
                match (parts.first().copied(), fin, inter.as_str()) {
                    (Some("997"), b'n', "") => {
                        Some(In::Report(Report::Scheme(parts.get(1).copied().unwrap_or("").to_string())))
                    }
                    (Some("2031"), b'y', "$") => {
                        Some(In::Report(Report::Mode2031(parts.get(1).copied().unwrap_or("").to_string())))
                    }
                    _ => None,
                },
                used,
            );
        }
        let nums: Vec<u32> =
            params.split(';').map(|p| p.split(':').next().unwrap_or("").parse().unwrap_or(0)).collect();
        let m = |k: usize| mods(nums.get(k).copied().unwrap_or(1).max(1));
        let ev = match fin {
            b'A' => key(KeyCode::Up, m(1)),
            b'B' => key(KeyCode::Down, m(1)),
            b'C' => key(KeyCode::Right, m(1)),
            b'D' => key(KeyCode::Left, m(1)),
            b'H' => key(KeyCode::Home, m(1)),
            b'F' => key(KeyCode::End, m(1)),
            b'Z' => key(KeyCode::BackTab, KeyModifiers::SHIFT),
            b'P'..=b'S' if nums.first() == Some(&1) => key(KeyCode::F(fin - b'P' + 1), m(1)),
            b'~' => {
                let code = match nums.first().copied().unwrap_or(0) {
                    1 | 7 => KeyCode::Home,
                    2 => KeyCode::Insert,
                    3 => KeyCode::Delete,
                    4 | 8 => KeyCode::End,
                    5 => KeyCode::PageUp,
                    6 => KeyCode::PageDown,
                    27 => {
                        // xterm's modifyOtherKeys: 27 ; modifiers ; key
                        let k = nums.get(2).copied().unwrap_or(0);
                        return Step::Event(Some(key(code_of(k), m(1))), used);
                    }
                    n @ 11..=24 => KeyCode::F(match n {
                        11..=15 => n - 10,
                        17..=21 => n - 11,
                        _ => n - 12,
                    } as u8),
                    _ => return Step::Event(None, used),
                };
                key(code, m(1))
            }
            b'u' => key(code_of(nums.first().copied().unwrap_or(0)), m(1)),
            _ => return Step::Event(None, used), // a cursor position report, focus, or what is not a key
        };
        Step::Event(Some(ev), used)
    }
}

fn code_of(k: u32) -> KeyCode {
    match k {
        13 => KeyCode::Enter,
        9 => KeyCode::Tab,
        27 => KeyCode::Esc,
        127 | 8 => KeyCode::Backspace,
        k => char::from_u32(k).map_or(KeyCode::Null, KeyCode::Char),
    }
}

fn osc(body: &[u8]) -> Option<In> {
    let s = String::from_utf8_lossy(body);
    s.strip_prefix("11;").map(|bg| In::Report(Report::Background(bg.to_string())))
}

fn mouse(params: &str, fin: u8) -> Option<In> {
    let n: Vec<u32> = params.split(';').map(|p| p.parse().unwrap_or(0)).collect();
    let (b, x, y) =
        (n.first().copied()?, n.get(1).copied()?.saturating_sub(1) as u16, n.get(2).copied()?.saturating_sub(1) as u16);
    let mut modifiers = KeyModifiers::NONE;
    if b & 4 != 0 {
        modifiers |= KeyModifiers::SHIFT;
    }
    if b & 8 != 0 {
        modifiers |= KeyModifiers::ALT;
    }
    if b & 16 != 0 {
        modifiers |= KeyModifiers::CONTROL;
    }
    let button = match b & 3 {
        0 => MouseButton::Left,
        1 => MouseButton::Middle,
        _ => MouseButton::Right,
    };
    let kind = if b & 64 != 0 {
        match b & 3 {
            0 => MouseEventKind::ScrollUp,
            1 => MouseEventKind::ScrollDown,
            2 => MouseEventKind::ScrollLeft,
            _ => MouseEventKind::ScrollRight,
        }
    } else if b & 32 != 0 {
        if b & 3 == 3 { MouseEventKind::Moved } else { MouseEventKind::Drag(button) }
    } else if fin == b'm' {
        MouseEventKind::Up(button)
    } else {
        MouseEventKind::Down(button)
    };
    Some(In::Mouse(MouseEvent { kind, column: x, row: y, modifiers }))
}

enum Step {
    Event(Option<In>, usize),
    More,
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(p: &mut Parser, s: &[u8]) -> Vec<In> {
        p.feed(s)
    }

    #[test]
    fn reports_can_split_at_every_byte_without_becoming_keys() {
        for report in [&b"\x1b]11;rgb:ffff/ffff/ffff\x1b\\"[..], b"\x1b[?997;2n", b"\x1b[?2031;2$y"] {
            let mut p = Parser::default();
            let mut got = Vec::new();
            for b in report {
                got.extend(p.feed(&[*b]));
            }
            assert_eq!(got.len(), 1, "{got:?}");
            assert!(matches!(got[0], In::Report(_)));
        }
    }

    #[test]
    fn keys_and_their_modifiers() {
        let mut p = Parser::default();
        assert_eq!(
            keys(&mut p, b"a\r\x04"),
            vec![
                key(KeyCode::Char('a'), KeyModifiers::NONE),
                key(KeyCode::Enter, KeyModifiers::NONE),
                key(KeyCode::Char('d'), KeyModifiers::CONTROL)
            ]
        );
        assert_eq!(keys(&mut p, b"\x1b[1;5A"), vec![key(KeyCode::Up, KeyModifiers::CONTROL)]);
        assert_eq!(keys(&mut p, b"\x1b[13;2u"), vec![key(KeyCode::Enter, KeyModifiers::SHIFT)]);
        assert_eq!(keys(&mut p, b"\x1b[27;2;13~"), vec![key(KeyCode::Enter, KeyModifiers::SHIFT)]);
        assert_eq!(keys(&mut p, b"\x1bp"), vec![key(KeyCode::Char('p'), KeyModifiers::ALT)]);
        assert_eq!(keys(&mut p, b"\x1b[6~"), vec![key(KeyCode::PageDown, KeyModifiers::NONE)]);
        assert_eq!(keys(&mut p, "é".as_bytes()), vec![key(KeyCode::Char('é'), KeyModifiers::NONE)]);
    }

    #[test]
    fn a_lone_esc_acts_when_nothing_follows() {
        let mut p = Parser::default();
        assert!(keys(&mut p, b"\x1b").is_empty());
        assert!(p.waiting());
        assert_eq!(p.flush(), vec![key(KeyCode::Esc, KeyModifiers::NONE)]);
    }

    #[test]
    fn pasted_reports_remain_literal_text() {
        let mut p = Parser::default();
        let got = keys(&mut p, b"\x1b[200~\x1b]11;rgb:0/0/0\x07 and \x1b[?997;1n\x1b[201~");
        assert_eq!(got, vec![In::Paste("\x1b]11;rgb:0/0/0\x07 and \x1b[?997;1n".into())]);
    }

    #[test]
    fn mouse_reports() {
        let mut p = Parser::default();
        assert_eq!(
            keys(&mut p, b"\x1b[<64;10;5M"),
            vec![In::Mouse(MouseEvent {
                kind: MouseEventKind::ScrollUp,
                column: 9,
                row: 4,
                modifiers: KeyModifiers::NONE
            })]
        );
        assert_eq!(
            keys(&mut p, b"\x1b[<0;3;2m"),
            vec![In::Mouse(MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: 2,
                row: 1,
                modifiers: KeyModifiers::NONE
            })]
        );
    }
}
