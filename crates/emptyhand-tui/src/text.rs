//! Styled text for the full screen: a span is text in a style, a line is spans, and widths are terminal cells.
//!
//! A style names palette roles ("accent", "dim", "rule"...) rather than colours, so a theme change redraws the same
//! lines in the other palette without building them again.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// A colour: a palette role, or one given outright (the meter's light, the logo's spectrum).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Color {
    #[default]
    None,
    Role(&'static str),
    Rgb(u8, u8, u8),
}

impl Color {
    /// `#rrggbb` as a colour (None for anything else).
    pub fn hex(s: &str) -> Color {
        let s = s.trim_start_matches('#');
        if s.len() != 6 {
            return Color::None;
        }
        let p = |i: usize| u8::from_str_radix(&s[i..i + 2], 16).unwrap_or(0);
        Color::Rgb(p(0), p(2), p(4))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct St {
    pub fg: Color,
    pub bg: Color,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub reverse: bool,
    pub strike: bool,
}

impl St {
    pub const PLAIN: St = St {
        fg: Color::None,
        bg: Color::None,
        bold: false,
        italic: false,
        underline: false,
        reverse: false,
        strike: false,
    };

    pub const fn fg(role: &'static str) -> St {
        St { fg: Color::Role(role), ..St::PLAIN }
    }

    pub fn bold(mut self) -> St {
        self.bold = true;
        self
    }

    pub fn italic(mut self) -> St {
        self.italic = true;
        self
    }

    pub fn underline(mut self) -> St {
        self.underline = true;
        self
    }

    pub fn on(mut self, role: &'static str) -> St {
        self.bg = Color::Role(role);
        self
    }

    /// The style a theme name stands for: "accent", "accent.bold", "dim italic", "band", "err"...
    pub fn named(name: &str) -> St {
        let mut st = St::PLAIN;
        for word in name.split_whitespace() {
            match word {
                "bold" => st.bold = true,
                "italic" => st.italic = true,
                "underline" => st.underline = true,
                "reverse" => st.reverse = true,
                "title" => st.bold = true,
                "band" => st.bg = Color::Role("band"),
                "accent.bold" => st = St { fg: Color::Role("accent"), bold: true, ..st },
                "shell.bold" => st = St { fg: Color::Role("shell"), bold: true, ..st },
                "prompt.shell" => st = St { fg: Color::Role("shell"), bold: true, ..st },
                "key" => st.fg = Color::Role("accent"),
                "flash" => st.fg = Color::Role("warn"),
                "placeholder" | "prompt" => st.fg = Color::Role("dim"),
                "suggest.selected" => st = St { fg: Color::Role("accent"), bold: true, ..st },
                "suggest.desc" => st.fg = Color::Role("dim"),
                "suggest.desc.selected" | "suggest.mark" => st.fg = Color::Role("accent"),
                "rule.shell" => st.fg = Color::Role("shell"),
                "search" => st = St { fg: Color::Role("warn"), bg: Color::Role("band"), underline: true, ..st },
                "search.current" => st = St { fg: Color::Role("band"), bg: Color::Role("accent"), bold: true, ..st },
                "markdown.code" => st.fg = Color::Role("code"),
                "" | "none" | "suggest" => {}
                role => {
                    if let Some(r) = crate::style::ROLES.iter().find(|r| **r == role) {
                        st.fg = Color::Role(r);
                    }
                }
            }
        }
        st
    }

    /// This style with `other`'s colours and marks laid over it.
    pub fn patch(self, other: St) -> St {
        St {
            fg: if other.fg == Color::None { self.fg } else { other.fg },
            bg: if other.bg == Color::None { self.bg } else { other.bg },
            bold: self.bold || other.bold,
            italic: self.italic || other.italic,
            underline: self.underline || other.underline,
            reverse: self.reverse || other.reverse,
            strike: self.strike || other.strike,
        }
    }
}

/// Spans: (style, text), in order.
pub type Spans = Vec<(St, String)>;

/// A line of the log: what is drawn, the cell its text starts on (what is drawn before it, the thread or the `›`, is
/// left out of a copy), and what joins it to the next line when it was wrapped there: a space, or nothing inside a
/// word (None at the end of a line of the text).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Line {
    pub spans: Spans,
    pub text_start: Option<usize>,
    pub join: Option<&'static str>,
}

impl Line {
    pub fn new(spans: Spans) -> Line {
        Line { spans, text_start: None, join: None }
    }

    pub fn raw(text: &str) -> Line {
        Line::new(vec![(St::PLAIN, text.to_string())])
    }

    pub fn styled(st: St, text: &str) -> Line {
        Line::new(vec![(st, text.to_string())])
    }

    pub fn plain(&self) -> String {
        self.spans.iter().map(|(_, t)| t.as_str()).collect()
    }

    pub fn width(&self) -> usize {
        self.spans.iter().map(|(_, t)| width(t)).sum()
    }

    pub fn push(&mut self, st: St, text: impl Into<String>) {
        let text = text.into();
        if text.is_empty() {
            return;
        }
        if let Some((last, t)) = self.spans.last_mut()
            && *last == st
        {
            t.push_str(&text);
            return;
        }
        self.spans.push((st, text));
    }

    pub fn extend(&mut self, spans: Spans) {
        for (st, t) in spans {
            self.push(st, t);
        }
    }

    /// Trailing spaces off the end (none are kept, so a copy has none and a band can still be padded).
    pub fn trim_end(&mut self) {
        while let Some((st, t)) = self.spans.last_mut() {
            if st.bg != Color::None {
                return;
            }
            let kept = t.trim_end().len();
            t.truncate(kept);
            if t.is_empty() {
                self.spans.pop();
            } else {
                return;
            }
        }
    }

    /// This line padded with spaces in `st` to `cells`.
    pub fn pad_to(&mut self, cells: usize, st: St) {
        let w = self.width();
        if w < cells {
            self.push(st, " ".repeat(cells - w));
        }
    }

    /// Every span with `st` laid under its own style (a band's background under what is on it).
    pub fn underlay(&mut self, st: St) {
        for (s, _) in &mut self.spans {
            *s = st.patch(*s);
        }
    }
}

/// Terminal cells `text` takes.
pub fn width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

pub fn char_width(ch: char) -> usize {
    unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0)
}

/// `text` cut to `cells` terminal cells, ending with … when cut.
pub fn fit(text: &str, cells: usize) -> String {
    if width(text) <= cells {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for g in text.graphemes(true) {
        let w = width(g);
        if used + w + 1 > cells {
            break;
        }
        out.push_str(g);
        used += w;
    }
    out + "…"
}

/// `text` padded with spaces to `cells` (counting cells, so CJK and emoji line up).
pub fn pad(text: &str, cells: usize) -> String {
    let w = width(text);
    if w >= cells { text.to_string() } else { format!("{text}{}", " ".repeat(cells - w)) }
}

/// The characters of `text` in cells `start..end`.
pub fn cells(text: &str, start: usize, end: usize) -> String {
    let mut out = String::new();
    let mut col = 0;
    for ch in text.chars() {
        if start <= col && col < end {
            out.push(ch);
        }
        col += char_width(ch);
    }
    out
}

/// The cell `text[..byte]` ends on.
pub fn cell_of(text: &str, byte: usize) -> usize {
    width(&text[..byte.min(text.len())])
}

/// `text` with every terminal control sequence taken out (newlines and tabs stay): written raw, they act on the
/// terminal instead of being read.
pub fn clean(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut k = 0;
    while k < chars.len() {
        let (at, ch) = chars[k];
        if ch == '\x1b' {
            let next = b.get(at + 1).copied();
            match next {
                Some(b'[') => {
                    // CSI: parameters, intermediates, a final byte @..~
                    let mut j = at + 2;
                    while j < b.len() && (0x30..=0x3f).contains(&b[j]) {
                        j += 1;
                    }
                    while j < b.len() && (0x20..=0x2f).contains(&b[j]) {
                        j += 1;
                    }
                    if j < b.len() && (0x40..=0x7e).contains(&b[j]) {
                        j += 1;
                    }
                    i = j;
                }
                Some(b']') => {
                    // OSC: to BEL or ST
                    let mut j = at + 2;
                    let mut end = None;
                    while j < b.len() {
                        if b[j] == 0x07 {
                            end = Some(j + 1);
                            break;
                        }
                        if b[j] == 0x1b {
                            if b.get(j + 1) == Some(&b'\\') {
                                end = Some(j + 2);
                            }
                            break;
                        }
                        j += 1;
                    }
                    match end {
                        Some(e) => i = e,
                        None => i = at + 1, // not a whole sequence: the ESC alone goes
                    }
                }
                Some(b'(' | b')') if b.get(at + 2).is_some_and(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) => {
                    i = at + 3
                }
                _ => i = at + 1,
            }
            while k < chars.len() && chars[k].0 < i {
                k += 1;
            }
            continue;
        }
        if (ch < ' ' && ch != '\n' && ch != '\t') || ch == '\x7f' {
            k += 1;
            continue;
        }
        out.push(ch);
        k += 1;
    }
    let _ = i;
    out
}

/// A line of a command's output for a cell grid: tabs as four spaces, escapes out.
pub fn plain_line(line: &str) -> String {
    clean(&expand_tabs(line, 4))
}

pub fn expand_tabs(line: &str, size: usize) -> String {
    if !line.contains('\t') {
        return line.to_string();
    }
    let mut out = String::new();
    let mut col = 0;
    for ch in line.chars() {
        if ch == '\t' {
            let n = size - col % size;
            out.push_str(&" ".repeat(n));
            col += n;
        } else {
            out.push(ch);
            col += 1;
        }
    }
    out
}

/// `text` in lines of at most `cells` cells, broken at spaces where there are some (a word longer than the line is
/// cut where the line ends): what a picker asks about has to be readable to its end however narrow the window.
pub fn wrap_plain(text: &str, cells_: usize) -> Vec<String> {
    let cells_ = cells_.max(1);
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in text.split(' ') {
        let mut word = word.to_string();
        while width(&word) > cells_ {
            let room = cells_.saturating_sub(width(&line) + usize::from(!line.is_empty()));
            let head = if room > 0 { cells(&word, 0, room) } else { String::new() };
            lines.push(if !line.is_empty() && !head.is_empty() {
                format!("{line} {head}")
            } else {
                format!("{line}{head}")
            });
            line.clear();
            word = word[head.len()..].to_string();
        }
        if !line.is_empty() && width(&line) + 1 + width(&word) > cells_ {
            lines.push(std::mem::take(&mut line));
            line = word;
        } else if line.is_empty() {
            line = word;
        } else {
            line = format!("{line} {word}");
        }
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push(line);
    }
    lines
}

fn is_cjk(ch: char) -> bool {
    matches!(ch as u32, 0x2e80..=0x2fff | 0x3040..=0x30ff | 0x3100..=0x31ff | 0x3400..=0x4dbf | 0x4e00..=0x9fff
                        | 0xac00..=0xd7af | 0xf900..=0xfaff)
}

const OPEN: &str = "（「『【《〈〔［｛“‘";
const CLOSE: &str = "，。、；：！？）」』】》〉〕］｝”’…—·％";

/// Words of `spans` as wrapping sees them: runs without spaces (each with the spaces after it), every CJK character
/// a word of its own with closing punctuation kept on its character and opening punctuation on the next one.
fn words(text: &str) -> Vec<(usize, usize)> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut out = Vec::new();
    let mut k = 0;
    while k < chars.len() {
        let start = chars[k].0;
        // leading spaces belong to the word before; at the start they make a word of their own
        while k < chars.len() && chars[k].1 == ' ' {
            k += 1;
        }
        if k < chars.len() {
            let c = chars[k].1;
            if OPEN.contains(c) || is_cjk(c) {
                while k < chars.len() && OPEN.contains(chars[k].1) {
                    k += 1;
                }
                if k < chars.len() && is_cjk(chars[k].1) {
                    k += 1;
                }
                while k < chars.len() && CLOSE.contains(chars[k].1) {
                    k += 1;
                }
            } else if CLOSE.contains(c) {
                while k < chars.len() && (CLOSE.contains(chars[k].1) || OPEN.contains(chars[k].1)) {
                    k += 1;
                }
            } else {
                while k < chars.len()
                    && chars[k].1 != ' '
                    && !is_cjk(chars[k].1)
                    && !OPEN.contains(chars[k].1)
                    && !CLOSE.contains(chars[k].1)
                {
                    k += 1;
                }
                while k < chars.len() && CLOSE.contains(chars[k].1) {
                    k += 1;
                }
            }
        }
        while k < chars.len() && chars[k].1 == ' ' {
            k += 1;
        }
        let end = chars.get(k).map_or(text.len(), |c| c.0);
        if end > start {
            out.push((start, end));
        } else {
            k += 1;
        }
    }
    out
}

/// Styled text cut into lines of at most `cells` cells, at word boundaries (a word longer than a line is cut); each
/// line that was wrapped says what joins it to the next one, for a copy. Newlines in the text end lines.
pub fn wrap(spans: &Spans, cells_: usize) -> Vec<Line> {
    let cells_ = cells_.max(1);
    // flatten to characters with their styles, line by line of the text
    let mut out: Vec<Line> = Vec::new();
    let mut para: Vec<(St, char)> = Vec::new();
    let flush = |para: &mut Vec<(St, char)>, out: &mut Vec<Line>| {
        let text: String = para.iter().map(|(_, c)| *c).collect();
        let styles: Vec<St> = para.iter().map(|(s, _)| *s).collect();
        let byte_to_idx: Vec<usize> = {
            let mut v = vec![0; text.len() + 1];
            for (i, (b, _)) in text.char_indices().enumerate() {
                v[b] = i;
            }
            v[text.len()] = styles.len();
            v
        };
        let mut lines: Vec<(usize, usize)> = Vec::new(); // byte ranges
        let mut line_start = 0usize;
        let mut line_w = 0usize;
        let mut line_end = 0usize;
        for (ws, we) in words(&text) {
            let word = &text[ws..we];
            let w_core = width(word.trim_end_matches(' '));
            let w_all = width(word);
            if line_w + w_core <= cells_ {
                line_w += w_all;
                line_end = we;
                continue;
            }
            if line_w > 0 {
                lines.push((line_start, line_end));
            }
            // the word alone: cut where the line ends while it does not fit
            let mut s = ws;
            while width(text[s..we].trim_end_matches(' ')) > cells_ {
                let mut used = 0;
                let mut cut = s;
                for (b, ch) in text[s..we].char_indices() {
                    let cw = char_width(ch);
                    if used + cw > cells_ {
                        break;
                    }
                    used += cw;
                    cut = s + b + ch.len_utf8();
                }
                if cut == s {
                    cut = s + text[s..].chars().next().map_or(1, char::len_utf8);
                }
                lines.push((s, cut));
                s = cut;
            }
            line_start = s;
            line_w = width(&text[s..we]);
            line_end = we;
        }
        lines.push((line_start, line_end.max(line_start)));
        let n = lines.len();
        for (k, (a, b)) in lines.into_iter().enumerate() {
            let mut line = Line::default();
            for &(st, ch) in &para[byte_to_idx[a]..byte_to_idx[b]] {
                line.push(st, ch.to_string());
            }
            if k + 1 < n {
                let shown = text[a..b].trim_end_matches(' ');
                line.join = Some(if shown.len() < b - a { " " } else { "" });
            }
            // trailing spaces of a wrapped line are not drawn
            let keep_bg = line.spans.last().is_some_and(|(s, _)| s.bg != Color::None);
            if !keep_bg && k + 1 < n {
                line.trim_end();
            }
            out.push(line);
        }
        para.clear();
    };
    for (st, t) in spans {
        for ch in t.chars() {
            if ch == '\n' {
                flush(&mut para, &mut out);
            } else {
                para.push((*st, ch));
            }
        }
    }
    flush(&mut para, &mut out);
    out
}

/// Seconds as a person reads a duration: "12s", "3m 04s", "1h 02m".
pub fn duration(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m {:02}s", s / 60, s % 60)
    } else {
        format!("{}h {:02}m", s / 3600, s % 3600 / 60)
    }
}

/// How long ago `ts` was: "just now", "5m ago", "yesterday", a date past a month.
pub fn ago(ts: f64, now: f64) -> String {
    let s = (now - ts).max(0.0) as u64;
    if s < 60 {
        "just now".into()
    } else if s < 3600 {
        format!("{}m ago", s / 60)
    } else if s < 86400 {
        format!("{}h ago", s / 3600)
    } else if s < 2 * 86400 {
        "yesterday".into()
    } else if s < 30 * 86400 {
        format!("{}d ago", s / 86400)
    } else {
        jiff::Timestamp::from_second(ts as i64)
            .map(|t| t.to_zoned_datetime(jiff::tz::TimeZone::system()).strftime("%Y-%m-%d").to_string())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_keeps_text_newlines_and_tabs_but_no_terminal_sequences() {
        assert_eq!(clean("a\x1b[31mred\x1b[0m\tb\nc\x1b]0;title\x07d\x07e\x1b(Bf"), "ared\tb\ncdef");
        assert_eq!(clean("x\x1b]52;c;aGk=\x1b\\y"), "xy");
    }

    #[test]
    fn fit_and_pad_count_cells() {
        assert_eq!(fit("hello world", 8), "hello w…");
        assert_eq!(fit("日本語テキスト", 7), "日本語…");
        assert_eq!(pad("日本", 6), "日本  ");
        assert_eq!(cells("ab日本cd", 2, 6), "日本");
    }

    #[test]
    fn wrap_marks_where_it_wrapped() {
        let lines = wrap(&vec![(St::PLAIN, "the quick brown fox jumps".to_string())], 10);
        let texts: Vec<String> = lines.iter().map(Line::plain).collect();
        assert_eq!(texts, ["the quick", "brown fox", "jumps"]);
        assert_eq!(lines[0].join, Some(" "));
        assert_eq!(lines[2].join, None);
        let long = wrap(&vec![(St::PLAIN, "abcdefghijkl".to_string())], 5);
        assert_eq!(long.iter().map(Line::plain).collect::<Vec<_>>(), ["abcde", "fghij", "kl"]);
        assert_eq!(long[0].join, Some(""));
        let cjk = wrap(&vec![(St::PLAIN, "我们，你好世界".to_string())], 6);
        assert_eq!(cjk.iter().map(Line::plain).collect::<Vec<_>>(), ["我们，", "你好世", "界"]);
    }

    #[test]
    fn wrap_plain_breaks_words_too_long_for_a_line() {
        assert_eq!(
            wrap_plain("run rm -rf /very/long/path/name now", 10),
            ["run rm -rf", "/very/long", "/path/name", "now"]
        );
    }

    #[test]
    fn durations_read_as_people_say_them() {
        assert_eq!(duration(5.9), "5s");
        assert_eq!(duration(184.0), "3m 04s");
        assert_eq!(duration(3720.0), "1h 02m");
    }
}
