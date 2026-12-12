//! Everything the session prints, for the full screen. Each print is a block built at the pane's width, kept with
//! the log line it starts on, so the log can be built again from any block on: all of it at a new width, or from a
//! block that changed (a run of commands growing, then folding into its summary line). The pane above the input
//! shows the newest lines, or earlier ones while scrolled back (wheel, PgUp/PgDn); dragging over it selects text,
//! copied when the button is released; Ctrl-F marks and moves between matches.

use crate::text::{Line, St, cell_of, cells, char_width, width};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

/// What a block is built with: the width it is drawn at.
#[derive(Clone, Copy, Debug)]
pub struct Ctx {
    pub width: usize,
    pub height: usize,
}

pub type Build = Arc<dyn Fn(&Ctx) -> Vec<Line> + Send + Sync>;

struct Block {
    build: Build,
    tag: &'static str,
    start: usize,
}

/// (line in the log, cell in the line)
pub type Pos = (usize, usize);

#[derive(Default)]
struct State {
    lines: Vec<Line>,
    blocks: Vec<Block>,
    width: usize,
    height: usize,
    offset: usize,
    page: usize,
    top: usize,
    sel: Option<(Pos, Pos)>,
    word: bool,
    pressed: Option<(Instant, Pos)>,
    query: String,
    found: Option<Pos>,
}

pub struct Log {
    st: Mutex<State>,
    dirty: AtomicBool,
}

impl Default for Log {
    fn default() -> Self {
        Log {
            st: Mutex::new(State { width: 80, height: 20, page: 10, ..Default::default() }),
            dirty: AtomicBool::new(true),
        }
    }
}

/// The thread's marks at the start of a line printed without saying where its text starts.
fn gutter_end(plain: &str) -> usize {
    for mark in [" ├─ ", " ╰─ ", " │  ", " │ ", " │", " › "] {
        if plain.starts_with(mark) {
            return width(mark);
        }
    }
    0
}

const WORD_CHARS: &str = "./~:@%+=-_";

impl Log {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.st.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn touch(&self) {
        self.dirty.store(true, Ordering::SeqCst);
    }

    /// Whether anything changed since the last call (the screen draws again).
    pub fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::SeqCst)
    }

    pub fn ctx(&self) -> Ctx {
        let st = self.lock();
        Ctx { width: st.width, height: st.height }
    }

    pub fn width(&self) -> usize {
        self.lock().width
    }

    /// Print a block: built now at the pane's width, and again whenever the log is drawn anew. Returns its index.
    pub fn print(&self, tag: &'static str, build: Build) -> usize {
        let mut st = self.lock();
        let ctx = Ctx { width: st.width, height: st.height };
        let lines = build(&ctx);
        let n = st.blocks.len();
        let start = st.lines.len();
        st.blocks.push(Block { build, tag, start });
        if st.offset > 0 {
            st.offset += lines.len(); // reading earlier output: keep it where it is
        }
        st.lines.extend(lines);
        drop(st);
        self.touch();
        n
    }

    /// The block the next print will be, for `drop_from`.
    pub fn mark(&self) -> usize {
        self.lock().blocks.len()
    }

    pub fn len(&self) -> usize {
        self.lock().lines.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lock().lines.is_empty()
    }

    /// Every block from `n` on taken off: what a cut connection left of a reply, before the retry writes it again.
    pub fn drop_from(&self, n: usize) {
        let mut st = self.lock();
        if n >= st.blocks.len() {
            return;
        }
        let line = st.blocks[n].start;
        st.blocks.truncate(n);
        let before = st.lines.len();
        st.lines.truncate(line);
        if st.offset > 0 {
            let gone = before - st.lines.len();
            st.offset = st.offset.saturating_sub(gone);
        }
        drop(st);
        self.touch();
    }

    pub fn clear(&self) {
        let mut st = self.lock();
        st.blocks.clear();
        st.lines.clear();
        st.offset = 0;
        st.sel = None;
        drop(st);
        self.touch();
    }

    /// Block `n` built again where it was printed (and every block after it, which moves with it).
    pub fn changed(&self, n: usize) {
        self.redraw_from(n, true);
    }

    fn redraw_locked(st: &mut State, n: usize, preserve: bool) {
        if n >= st.blocks.len() {
            return;
        }
        let ctx = Ctx { width: st.width, height: st.height };
        let before = st.lines.len();
        let mut line = st.blocks[n].start;
        st.lines.truncate(line);
        let builds: Vec<Build> = st.blocks[n..].iter().map(|b| Arc::clone(&b.build)).collect();
        for (i, build) in builds.into_iter().enumerate() {
            let lines = build(&ctx);
            st.blocks[n + i].start = line;
            line += lines.len();
            st.lines.extend(lines);
        }
        if n == 0 && !preserve {
            st.offset = 0;
            st.sel = None;
        } else if st.offset > 0 {
            st.offset = (st.offset as isize + st.lines.len() as isize - before as isize).max(0) as usize;
        }
    }

    pub fn redraw_from(&self, n: usize, preserve: bool) {
        let mut st = self.lock();
        Self::redraw_locked(&mut st, n, preserve);
        drop(st);
        self.touch();
    }

    /// The pane is `cells` wide now: draw it all again. While scrolled back the block at the top of the pane stays
    /// there; `force` (ctrl+o) shows the newest.
    pub fn set_size(&self, cells_: usize, rows: usize, force: bool) {
        let mut st = self.lock();
        st.height = rows;
        if cells_ == st.width && !force {
            return;
        }
        st.width = cells_;
        let mut anchor = None;
        if st.offset > 0 && !force && !st.blocks.is_empty() {
            let top = st.top;
            let n = st.blocks.iter().rposition(|b| b.start <= top).unwrap_or(0);
            anchor = Some((n, top - st.blocks[n].start));
        }
        Self::redraw_locked(&mut st, 0, false);
        if let Some((n, within)) = anchor {
            let end = st.blocks.get(n + 1).map_or(st.lines.len(), |b| b.start);
            let start = st.blocks[n].start;
            let line = (start + within).min(end.saturating_sub(1).max(start));
            let height = st.height.max(1);
            st.offset = st.lines.len().saturating_sub(line + height);
        }
        drop(st);
        self.touch();
    }

    /// The lines your messages start on.
    pub fn marks(&self) -> Vec<usize> {
        self.lock().blocks.iter().filter(|b| b.tag == "user").map(|b| b.start).collect()
    }

    pub fn offset(&self) -> usize {
        self.lock().offset
    }

    pub fn page(&self) -> usize {
        self.lock().page
    }

    pub fn scroll(&self, lines: isize) {
        let mut st = self.lock();
        st.offset = (st.offset as isize + lines).max(0) as usize;
        drop(st);
        self.touch();
    }

    pub fn bottom(&self) {
        self.lock().offset = 0;
        self.touch();
    }

    /// Scroll so that log line `line` is on the pane's row `row` (as far as the log goes).
    pub fn show_line(&self, line: usize, row: usize) {
        let mut st = self.lock();
        let height = if st.height == 0 { 20 } else { st.height };
        st.offset = st.lines.len().saturating_sub(line.saturating_sub(row) + height);
        drop(st);
        self.touch();
    }

    /// The `height` rows the pane shows, with matches and the selection marked; while scrolled back the last row
    /// says how to come back.
    pub fn view(&self, height: usize) -> Vec<Line> {
        let mut st = self.lock();
        st.page = height.saturating_sub(2).max(1);
        st.height = height;
        let total = st.lines.len();
        st.offset = st.offset.min(total.saturating_sub(height));
        let end = total - st.offset;
        st.top = end.saturating_sub(height);
        let sel = ordered(&st);
        let query = st.query.to_lowercase();
        let found = st.found;
        let mut out = Vec::new();
        for (n, source) in st.lines.iter().enumerate().take(end).skip(st.top) {
            let mut line = source.clone();
            if !query.is_empty() {
                let text = line.plain().to_lowercase();
                let mut from = 0;
                while let Some(at) = text[from..].find(&query) {
                    let at = from + at;
                    let start = cell_of(&text, at);
                    let current = found == Some((n, start));
                    restyle(
                        &mut line,
                        start,
                        start + width(&query),
                        if current { St::named("search.current") } else { St::named("search") },
                    );
                    from = at + query.len();
                }
            }
            if let Some((a, b)) = sel
                && a.0 <= n
                && n <= b.0
            {
                let (lo, hi) = bounds(source);
                let s = if n == a.0 { a.1.max(lo) } else { lo };
                let e = if n == b.0 { b.1.min(hi) } else { hi };
                restyle(&mut line, s, e, St { reverse: true, ..St::PLAIN });
            }
            out.push(line);
        }
        if st.offset > 0 && !out.is_empty() {
            let note = format!("  ↓ {} newer lines · scroll down, PgDn or End", st.offset);
            *out.last_mut().expect("a line") = Line::styled(St::fg("dim"), &note);
        }
        out
    }

    pub fn plain(&self, n: usize) -> String {
        self.lock().lines.get(n).map(Line::plain).unwrap_or_default()
    }

    /// Every line as text, for the scrollback the terminal keeps on leaving.
    pub fn lines(&self) -> Vec<Line> {
        self.lock().lines.clone()
    }

    // ---- Ctrl-F, and moving between your messages ------------------------------------------------------------ //

    /// Mark `query` everywhere and scroll to a match: the one moved to last while it still matches, else the
    /// nearest above it (`step` -1, as `less` searches up a log read from its end) or below it (+1); from the newest
    /// output at first, going round at either end. Returns (which match, how many).
    pub fn search(&self, query: &str, step: i32) -> (usize, usize) {
        let mut st = self.lock();
        st.query = query.to_string();
        let q = query.to_lowercase();
        let mut hits: Vec<Pos> = Vec::new();
        if !q.is_empty() {
            for (n, line) in st.lines.iter().enumerate() {
                let text = line.plain().to_lowercase();
                let mut from = 0;
                while let Some(at) = text[from..].find(&q) {
                    hits.push((n, cell_of(&text, from + at)));
                    from += at + q.len();
                }
            }
        }
        if hits.is_empty() {
            st.found = None;
            drop(st);
            self.touch();
            return (0, 0);
        }
        let here = st.found.unwrap_or((st.lines.len(), 0));
        let pick = if step == 0 && hits.contains(&here) {
            hits.iter().position(|h| *h == here).unwrap_or(0)
        } else if step <= 0 {
            hits.iter().rposition(|h| *h < here).unwrap_or(hits.len() - 1)
        } else {
            hits.iter().position(|h| *h > here).unwrap_or(0)
        };
        st.found = Some(hits[pick]);
        let line = hits[pick].0;
        let row = ((if st.height == 0 { 20 } else { st.height }) / 2).saturating_sub(1);
        drop(st);
        self.show_line(line, row);
        (pick + 1, hits.len())
    }

    pub fn end_search(&self) {
        let mut st = self.lock();
        st.query.clear();
        st.found = None;
        drop(st);
        self.touch();
    }

    /// Scroll to the start of your message before (-1) or after (+1) the one at the top of the pane; past the last
    /// one, to the newest output. False when there is none that way.
    pub fn to_mark(&self, step: i32) -> bool {
        let marks = self.marks();
        let (top, offset) = {
            let st = self.lock();
            (st.top, st.offset)
        };
        let ahead: Vec<usize> = if step < 0 {
            marks.iter().copied().filter(|m| *m < top).collect()
        } else {
            marks.iter().copied().filter(|m| *m > top).collect()
        };
        if ahead.is_empty() {
            if step > 0 && offset > 0 {
                self.bottom();
                return true;
            }
            return false;
        }
        self.show_line(if step < 0 { *ahead.last().expect("one") } else { ahead[0] }, 0);
        true
    }

    // ---- selection ------------------------------------------------------------------------------------------- //

    pub fn press(&self, row: usize, col: usize) {
        let mut st = self.lock();
        let at = (st.top + row, col);
        let last = st.pressed.replace((Instant::now(), at));
        st.sel = Some((at, at));
        st.word = false;
        if let Some((t, p)) = last
            && t.elapsed().as_secs_f64() < 0.4
            && p == at
            && at.0 < st.lines.len()
        {
            // a double click: the word under it
            let text = st.lines[at.0].plain();
            let mut start = None;
            let mut c = 0;
            let mut words: Vec<(usize, usize)> = Vec::new();
            for ch in text.chars() {
                let is_word = ch.is_alphanumeric() || WORD_CHARS.contains(ch);
                match (is_word, start) {
                    (true, None) => start = Some(c),
                    (false, Some(s)) => {
                        words.push((s, c));
                        start = None;
                    }
                    _ => {}
                }
                c += char_width(ch);
            }
            if let Some(s) = start {
                words.push((s, c));
            }
            if let Some((s, e)) = words.into_iter().find(|(s, e)| *s <= col && col < *e) {
                st.sel = Some(((at.0, s), (at.0, e - 1)));
                st.word = true;
            }
        }
        drop(st);
        self.touch();
    }

    pub fn drag(&self, row: usize, col: usize) {
        let mut st = self.lock();
        let Some((a, _)) = st.sel else { return };
        if row == 0 && st.top > 0 {
            st.offset += 1; // at an edge the log scrolls under the drag
        } else if row + 1 >= st.height && st.offset > 0 {
            st.offset -= 1;
        }
        let r = row.min(st.height.saturating_sub(1));
        st.sel = Some((a, (st.top + r, col)));
        drop(st);
        self.touch();
    }

    /// The button is up: what is selected (empty for a click, which selects nothing).
    pub fn release(&self) -> String {
        let text = self.selected();
        if text.is_empty() {
            self.lock().sel = None;
        }
        self.touch();
        text
    }

    pub fn clear_selection(&self) {
        self.lock().sel = None;
        self.touch();
    }

    /// The text selected, as it was written: what is drawn beside it (the thread, the `›`) left out, and lines
    /// wrapped to the width joined again.
    pub fn selected(&self) -> String {
        let st = self.lock();
        let Some((a, b)) = ordered(&st) else { return String::new() };
        let mut out: Vec<String> = Vec::new();
        let mut join: Option<&str> = None;
        let mut lead = String::new();
        let last = b.0.min(st.lines.len().saturating_sub(1));
        for (n, line) in st.lines.iter().enumerate().take(last + 1).skip(a.0) {
            let (start, _) = bounds(line);
            let s = if n == a.0 { a.1.max(start) } else { start };
            let e = if n == b.0 { b.1 } else { usize::MAX };
            let mut text = cells(&line.plain(), s, e).trim_end().to_string();
            if let (Some(j), Some(last)) = (join, out.last_mut()) {
                if !lead.trim().is_empty() && text.starts_with(&lead) {
                    text = text[lead.len()..].to_string();
                }
                let more = text.trim_start();
                if last.is_empty() {
                    last.push_str(more)
                } else {
                    last.push_str(j);
                    last.push_str(more);
                }
            } else {
                lead = lead_of(&text);
                out.push(text);
            }
            join = line.join;
        }
        if out.len() > 1 { dedent(&out.join("\n")) } else { out.join("\n") }
    }
}

/// What a wrapped line is drawn again before each part: spaces, marks that are not words (a quote's `▌`), spaces.
fn lead_of(text: &str) -> String {
    let mut out = String::new();
    let mut it = text.chars().peekable();
    while let Some(c) = it.peek().copied().filter(|c| c.is_whitespace()) {
        out.push(c);
        it.next();
    }
    while let Some(c) = it.peek().copied().filter(|c| !c.is_whitespace() && !(c.is_alphanumeric() || *c == '_')) {
        out.push(c);
        it.next();
    }
    while let Some(c) = it.peek().copied().filter(|c| c.is_whitespace()) {
        out.push(c);
        it.next();
    }
    out
}

/// The selection from its first cell to the cell after its last (a click selects nothing).
fn ordered(st: &State) -> Option<(Pos, Pos)> {
    let (a, b) = st.sel?;
    if a == b && !st.word {
        return None;
    }
    let (first, last) = if a <= b { (a, b) } else { (b, a) };
    Some((first, (last.0, last.1 + 1)))
}

/// The cells of a line a selection takes: its text, not what is drawn beside it or after it.
fn bounds(line: &Line) -> (usize, usize) {
    let plain = line.plain();
    let start = line.text_start.unwrap_or_else(|| gutter_end(&plain));
    (start, width(plain.trim_end()))
}

/// `line` with cells `start..end` drawn in `st` laid over their own style.
pub fn restyle(line: &mut Line, start: usize, end: usize, st: St) {
    if start >= end {
        return;
    }
    let mut out = Line { spans: Vec::new(), text_start: line.text_start, join: line.join };
    let mut col = 0;
    for (s, t) in &line.spans {
        for ch in t.chars() {
            let inside = start <= col && col < end;
            out.push(if inside { s.patch(st) } else { *s }, ch.to_string());
            col += char_width(ch);
        }
    }
    *line = out;
}

/// Python's textwrap.dedent: the whitespace every non-blank line starts with, taken off them all.
pub fn dedent(text: &str) -> String {
    let margin =
        text.lines().filter(|l| !l.trim().is_empty()).map(|l| l.len() - l.trim_start().len()).min().unwrap_or(0);
    text.split('\n')
        .map(|l| if l.trim().is_empty() { "" } else { &l[margin.min(l.len())..] })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(texts: &[&str]) -> Build {
        let owned: Vec<String> = texts.iter().map(|s| s.to_string()).collect();
        Arc::new(move |_: &Ctx| owned.iter().map(|t| Line::raw(t)).collect())
    }

    #[test]
    fn a_drag_copies_the_text_not_the_thread_and_a_double_click_takes_a_word() {
        let log = Log::default();
        log.set_size(60, 10, false);
        log.print("", lines(&[" ├─ first line here", " │  second line"]));
        log.view(10);
        log.press(0, 0);
        log.drag(1, 40);
        assert_eq!(log.release(), "first line here\nsecond line");
        log.press(0, 10);
        log.release();
        log.press(0, 10);
        assert_eq!(log.release(), "line");
    }

    #[test]
    fn a_copy_joins_what_was_wrapped_to_the_width() {
        let log = Log::default();
        log.set_size(40, 10, false);
        log.print(
            "",
            Arc::new(|_: &Ctx| {
                let mut a = Line::raw(" │  the quick brown");
                a.join = Some(" ");
                a.text_start = Some(4);
                let mut b = Line::raw(" │  fox jumps");
                b.text_start = Some(4);
                vec![a, b]
            }),
        );
        log.view(10);
        log.press(0, 0);
        log.drag(1, 30);
        assert_eq!(log.release(), "the quick brown fox jumps");
    }

    #[test]
    fn a_click_takes_nothing_and_a_drag_takes_the_cell_it_ends_on() {
        let log = Log::default();
        log.print("", lines(&["abcdef"]));
        log.view(5);
        log.press(0, 4);
        assert_eq!(log.release(), "");
        log.press(0, 1);
        log.drag(0, 3);
        assert_eq!(log.release(), "bcd");
    }

    #[test]
    fn search_marks_the_matches_and_moves_between_them() {
        let log = Log::default();
        let many: Vec<String> =
            (0..50).map(|i| if i % 10 == 0 { format!("needle {i}") } else { format!("hay {i}") }).collect();
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        log.print("", lines(&refs));
        log.view(10);
        assert_eq!(log.search("needle", 0), (5, 5));
        assert_eq!(log.search("needle", -1), (4, 5));
        assert_eq!(log.search("needle", 1), (5, 5));
        assert_eq!(log.search("needle", 1), (1, 5));
        assert_eq!(log.search("nothing", 0), (0, 0));
    }

    #[test]
    fn resizing_while_scrolled_back_keeps_the_place() {
        let log = Log::default();
        log.set_size(40, 5, false);
        for i in 0..30 {
            log.print("", lines(&[&format!("block {i}")]));
        }
        log.view(5);
        log.scroll(10);
        let top = log.view(5)[0].plain();
        log.set_size(50, 5, false);
        assert_eq!(log.view(5)[0].plain(), top);
    }
}
