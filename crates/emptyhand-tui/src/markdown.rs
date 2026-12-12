//! Markdown in the terminal, as a reply is shown: headings bold (the first level also italic and underlined)
//! without their #s; code blocks unindented and unboxed, in the palette's few colours; "-" and "1." for list items;
//! tables in full boxes; a rule is "---"; a link reads as its words and its address (terminal hyperlinks came out of
//! a full screen as escape codes).

use crate::text::{self, Line, Spans, St, width, wrap};
use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

#[derive(Debug)]
enum Block {
    Para(Spans),
    Heading(#[allow(dead_code)] u8, Spans),
    Code(String, String),
    List(Option<u64>, Vec<Vec<Block>>),
    Quote(Vec<Block>),
    Table(Vec<Spans>, Vec<Vec<Spans>>),
    Rule,
}

/// A table being read: its head, its rows, the row being read, and whether the head is.
type Table = (Vec<Spans>, Vec<Vec<Spans>>, Vec<Spans>, bool);

struct Builder {
    stack: Vec<Vec<Block>>,
    inline: Vec<Spans>,
    styles: Vec<St>,
    lists: Vec<(Option<u64>, Vec<Vec<Block>>)>,
    code: Option<(String, String)>,
    table: Option<Table>,
    links: Vec<String>,
    heading: Option<u8>,
}

impl Builder {
    fn style(&self) -> St {
        self.styles.iter().fold(St::PLAIN, |a, b| a.patch(*b))
    }

    fn text(&mut self, t: &str) {
        let st = self.style();
        if let Some(cur) = self.inline.last_mut() {
            push(cur, st, t);
        }
    }

    fn block(&mut self, b: Block) {
        if let Some(top) = self.stack.last_mut() {
            top.push(b);
        }
    }

    fn end_inline(&mut self) -> Spans {
        self.inline.pop().unwrap_or_default()
    }
}

fn push(spans: &mut Spans, st: St, t: &str) {
    if t.is_empty() {
        return;
    }
    if let Some((s, last)) = spans.last_mut()
        && *s == st
    {
        last.push_str(t);
        return;
    }
    spans.push((st, t.to_string()));
}

fn parse(src: &str) -> Vec<Block> {
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    let mut b = Builder {
        stack: vec![Vec::new()],
        inline: Vec::new(),
        styles: Vec::new(),
        lists: Vec::new(),
        code: None,
        table: None,
        links: Vec::new(),
        heading: None,
    };
    for ev in Parser::new_ext(src, opts) {
        match ev {
            Event::Start(tag) => match tag {
                Tag::Paragraph => {
                    if b.table.is_none() {
                        b.inline.push(Vec::new());
                    }
                }
                Tag::Heading { level, .. } => {
                    let n = match level {
                        HeadingLevel::H1 => 1,
                        HeadingLevel::H2 => 2,
                        HeadingLevel::H3 => 3,
                        HeadingLevel::H4 => 4,
                        HeadingLevel::H5 => 5,
                        HeadingLevel::H6 => 6,
                    };
                    b.heading = Some(n);
                    b.inline.push(Vec::new());
                    b.styles.push(if n == 1 { St::PLAIN.bold().italic().underline() } else { St::PLAIN.bold() });
                }
                Tag::BlockQuote(_) => b.stack.push(Vec::new()),
                Tag::CodeBlock(kind) => {
                    let lang = match kind {
                        CodeBlockKind::Fenced(l) => l.split_whitespace().next().unwrap_or("").to_string(),
                        CodeBlockKind::Indented => String::new(),
                    };
                    b.code = Some((lang, String::new()));
                }
                Tag::List(start) => b.lists.push((start, Vec::new())),
                Tag::Item => {
                    b.stack.push(Vec::new());
                    // a tight list item's text comes without a paragraph around it
                    b.inline.push(Vec::new());
                }
                Tag::Table(_) => b.table = Some((Vec::new(), Vec::new(), Vec::new(), false)),
                Tag::TableHead => {
                    if let Some(t) = &mut b.table {
                        t.3 = true;
                        t.2.clear();
                    }
                }
                Tag::TableRow => {
                    if let Some(t) = &mut b.table {
                        t.2.clear();
                    }
                }
                Tag::TableCell => b.inline.push(Vec::new()),
                Tag::Emphasis => b.styles.push(St::PLAIN.italic()),
                Tag::Strong => b.styles.push(St::PLAIN.bold()),
                Tag::Strikethrough => b.styles.push(St { strike: true, ..St::PLAIN }),
                Tag::Link { dest_url, .. } => {
                    b.links.push(dest_url.to_string());
                    b.styles.push(St::fg("accent").underline());
                }
                Tag::Image { dest_url, .. } => {
                    b.links.push(dest_url.to_string());
                    b.styles.push(St::fg("accent"));
                }
                _ => {}
            },
            Event::End(end) => match end {
                TagEnd::Paragraph => {
                    if b.table.is_none() {
                        let spans = b.end_inline();
                        b.block(Block::Para(spans));
                    }
                }
                TagEnd::Heading(_) => {
                    b.styles.pop();
                    let spans = b.end_inline();
                    let level = b.heading.take().unwrap_or(1);
                    b.block(Block::Heading(level, spans));
                }
                TagEnd::BlockQuote(_) => {
                    let inner = b.stack.pop().unwrap_or_default();
                    b.block(Block::Quote(inner));
                }
                TagEnd::CodeBlock => {
                    if let Some((lang, code)) = b.code.take() {
                        b.block(Block::Code(lang, code));
                    }
                }
                TagEnd::List(_) => {
                    if let Some((start, items)) = b.lists.pop() {
                        b.block(Block::List(start, items));
                    }
                }
                TagEnd::Item => {
                    let spans = b.end_inline();
                    let mut blocks = b.stack.pop().unwrap_or_default();
                    if !spans.is_empty() {
                        blocks.insert(0, Block::Para(spans));
                    }
                    if let Some((_, items)) = b.lists.last_mut() {
                        items.push(blocks);
                    }
                }
                TagEnd::TableCell => {
                    let spans = b.end_inline();
                    if let Some(t) = &mut b.table {
                        t.2.push(spans);
                    }
                }
                TagEnd::TableHead => {
                    if let Some(t) = &mut b.table {
                        t.0 = std::mem::take(&mut t.2);
                        t.3 = false;
                    }
                }
                TagEnd::TableRow => {
                    if let Some(t) = &mut b.table {
                        let row = std::mem::take(&mut t.2);
                        t.1.push(row);
                    }
                }
                TagEnd::Table => {
                    if let Some((head, rows, _, _)) = b.table.take() {
                        b.block(Block::Table(head, rows));
                    }
                }
                TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                    b.styles.pop();
                }
                TagEnd::Link | TagEnd::Image => {
                    b.styles.pop();
                    if let Some(url) = b.links.pop() {
                        let st = St::fg("dim");
                        if let Some(cur) = b.inline.last_mut() {
                            push(cur, st, &format!(" ({url})"));
                        }
                    }
                }
                _ => {}
            },
            Event::Text(t) => {
                if let Some((_, code)) = &mut b.code {
                    code.push_str(&t);
                } else if b.inline.is_empty() {
                    b.inline.push(Vec::new());
                    b.text(&t);
                    let spans = b.end_inline();
                    b.block(Block::Para(spans));
                } else {
                    b.text(&t);
                }
            }
            Event::Code(t) => {
                let st = b.style().patch(St::fg("code"));
                if let Some(cur) = b.inline.last_mut() {
                    push(cur, st, &t);
                }
            }
            Event::Html(t) | Event::InlineHtml(t) => {
                if b.inline.is_empty() {
                    b.block(Block::Para(vec![(St::PLAIN, t.trim_end().to_string())]));
                } else {
                    b.text(&t);
                }
            }
            Event::SoftBreak => b.text(" "),
            Event::HardBreak => b.text("\n"),
            Event::Rule => b.block(Block::Rule),
            Event::TaskListMarker(done) => b.text(if done { "☑ " } else { "☐ " }),
            Event::FootnoteReference(t) => b.text(&format!("[{t}]")),
            _ => {}
        }
    }
    b.stack.pop().unwrap_or_default()
}

/// The lines `blocks` take at `cells`, with a blank line between blocks (a tight list's items have none).
fn render_blocks(blocks: &[Block], cells: usize, out: &mut Vec<Line>) {
    for (i, block) in blocks.iter().enumerate() {
        if i > 0 {
            out.push(Line::default());
        }
        render_block(block, cells, out);
    }
}

fn render_block(block: &Block, cells: usize, out: &mut Vec<Line>) {
    match block {
        Block::Para(spans) => out.extend(wrap(&trim_spans(spans), cells)),
        Block::Heading(_, spans) => out.extend(wrap(&trim_spans(spans), cells)),
        Block::Code(lang, code) => {
            let code = code.trim_end();
            for line in code.split('\n') {
                let spans = crate::highlight::line(lang, &text::expand_tabs(line, 4));
                let mut wrapped = wrap(&spans, cells);
                for w in &mut wrapped {
                    w.join = w.join.map(|_| ""); // code goes on where it was cut, as written
                }
                out.extend(wrapped);
            }
        }
        Block::List(start, items) => {
            let last = start.map(|s| s + items.len().saturating_sub(1) as u64);
            let mark_w = last.map_or(2, |n| n.to_string().len() + 2);
            for (k, item) in items.iter().enumerate() {
                let mut inner = Vec::new();
                // a tight list: its paragraphs follow each other without a blank line
                for (j, b) in item.iter().enumerate() {
                    if j > 0 && !matches!(b, Block::List(..)) {
                        inner.push(Line::default());
                    }
                    render_block(b, cells.saturating_sub(mark_w).max(4), &mut inner);
                }
                if inner.is_empty() {
                    inner.push(Line::default());
                }
                for (j, mut line) in inner.into_iter().enumerate() {
                    let mark = if j > 0 {
                        " ".repeat(mark_w)
                    } else {
                        match start {
                            Some(s) => text::pad(&format!("{}.", s + k as u64), mark_w),
                            None => "- ".to_string(),
                        }
                    };
                    let mut l = Line::new(vec![(St::PLAIN, mark)]);
                    l.extend(std::mem::take(&mut line.spans));
                    l.join = line.join;
                    out.push(l);
                }
            }
        }
        Block::Quote(inner) => {
            let mut lines = Vec::new();
            render_blocks(inner, cells.saturating_sub(2).max(4), &mut lines);
            for mut line in lines {
                let mut l = Line::new(vec![(St::fg("dim").italic(), "▌ ".to_string())]);
                line.underlay(St::fg("dim").italic());
                l.extend(std::mem::take(&mut line.spans));
                l.join = line.join;
                out.push(l);
            }
        }
        Block::Table(head, rows) => table(head, rows, cells, out),
        Block::Rule => out.push(Line::styled(St::fg("rule"), "---")),
    }
}

fn trim_spans(spans: &Spans) -> Spans {
    let mut s = spans.clone();
    if let Some((_, t)) = s.first_mut() {
        *t = t.trim_start().to_string();
    }
    if let Some((_, t)) = s.last_mut() {
        *t = t.trim_end().to_string();
    }
    s.retain(|(_, t)| !t.is_empty());
    s
}

/// A table in a full box, a line between rows, the header bold and centred; columns shrink to fit the width.
fn table(head: &[Spans], rows: &[Vec<Spans>], cells: usize, out: &mut Vec<Line>) {
    let ncols = head.len().max(rows.iter().map(Vec::len).max().unwrap_or(0));
    if ncols == 0 {
        return;
    }
    let plain = |s: &Spans| s.iter().map(|(_, t)| t.as_str()).collect::<String>();
    let mut want = vec![1usize; ncols];
    let mut least = vec![1usize; ncols];
    for row in std::iter::once(head).chain(rows.iter().map(Vec::as_slice)) {
        for (c, cell) in row.iter().enumerate() {
            let t = plain(cell);
            want[c] = want[c].max(width(t.trim()));
            least[c] = least[c].max(t.split_whitespace().map(width).max().unwrap_or(1).min(12));
        }
    }
    // borders and padding: "│ " + " │ " between + " │"
    let frame = 3 * ncols + 1;
    let room = cells.saturating_sub(frame).max(ncols);
    let mut w = want.clone();
    while w.iter().sum::<usize>() > room {
        // shrink the widest column that can still give
        let (i, _) = w
            .iter()
            .enumerate()
            .filter(|(i, v)| **v > least[*i].min(**v).max(1) || **v > 1)
            .max_by_key(|(_, v)| **v)
            .unwrap_or((0, &0));
        if w[i] <= 1 {
            break;
        }
        w[i] -= 1;
    }
    let border = St::fg("rule");
    let rule = |l: &str, m: &str, r: &str| {
        let mut line = Line::default();
        line.push(border, l);
        for (c, cw) in w.iter().enumerate() {
            line.push(border, "─".repeat(cw + 2));
            line.push(border, if c + 1 < ncols { m } else { r });
        }
        line
    };
    let row_lines = |row: &[Spans], header: bool| -> Vec<Line> {
        let cols: Vec<Vec<Line>> = (0..ncols)
            .map(|c| {
                let spans = row.get(c).map(trim_spans).unwrap_or_default();
                let spans: Spans = if header { spans.into_iter().map(|(s, t)| (s.bold(), t)).collect() } else { spans };
                wrap(&spans, w[c])
            })
            .collect();
        let height = cols.iter().map(Vec::len).max().unwrap_or(1);
        (0..height)
            .map(|k| {
                let mut line = Line::default();
                line.push(border, "│");
                for (c, col) in cols.iter().enumerate() {
                    let cell = col.get(k).cloned().unwrap_or_default();
                    let cw = cell.width();
                    let (left, right) = if header {
                        ((w[c] - cw.min(w[c])) / 2, w[c] - cw.min(w[c]) - (w[c] - cw.min(w[c])) / 2)
                    } else {
                        (0, w[c] - cw.min(w[c]))
                    };
                    line.push(St::PLAIN, " ".repeat(1 + left));
                    line.extend(cell.spans);
                    line.push(St::PLAIN, " ".repeat(right + 1));
                    line.push(border, "│");
                }
                line
            })
            .collect()
    };
    out.push(rule("┌", "┬", "┐"));
    let mut first = true;
    if !head.is_empty() {
        out.extend(row_lines(head, true));
        first = false;
    }
    for row in rows {
        if !first {
            out.push(rule("├", "┼", "┤"));
        }
        first = false;
        out.extend(row_lines(row, false));
    }
    out.push(rule("└", "┴", "┘"));
}

/// `src` (a reply, cleaned of escapes) as lines at `cells`.
pub fn render(src: &str, cells: usize) -> Vec<Line> {
    let blocks = parse(&text::clean(src));
    let mut out = Vec::new();
    render_blocks(&blocks, cells.max(10), &mut out);
    for line in &mut out {
        if line.join.is_none() {
            line.trim_end();
        }
    }
    while out.first().is_some_and(|l| l.spans.is_empty()) {
        out.remove(0);
    }
    while out.last().is_some_and(|l| l.spans.is_empty()) {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(src: &str, w: usize) -> Vec<String> {
        render(src, w).iter().map(Line::plain).collect()
    }

    #[test]
    fn blocks_have_a_blank_line_between_them_and_lists_have_dashes() {
        assert_eq!(
            plain("# Title\n\nSome *text* here.\n\n- one\n- two\n\n1. a\n2. b", 40),
            ["Title", "", "Some text here.", "", "- one", "- two", "", "1. a", "2. b"]
        );
    }

    #[test]
    fn code_blocks_are_unboxed_and_links_show_their_address() {
        assert_eq!(plain("```python\nx = 1\n```\n\n[docs](https://e.x)", 40), ["x = 1", "", "docs (https://e.x)"]);
        assert_eq!(plain("---", 40), ["---"]);
    }

    #[test]
    fn tables_are_boxed() {
        let lines = plain("| a | b |\n|---|---|\n| 1 | 22 |", 40);
        assert_eq!(lines, ["┌───┬────┐", "│ a │ b  │", "├───┼────┤", "│ 1 │ 22 │", "└───┴────┘"]);
    }
}
