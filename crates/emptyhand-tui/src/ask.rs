//! Questions on the screen in the input's place, under the log: an arrow-key list (`select`), a line to type
//! (`ask`, `secret` unseen), and a line that says what is being waited for while work runs (`wait`).

use crate::screen::{Bottom, Ev, Screen};
use crate::text::{self, Line, St, fit, pad, width, wrap_plain};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::time::{Duration, Instant};

pub const PICKER_ROWS: usize = 10;
const PICKER_SHORT: usize = 6; // rows: a list this short is shown whole, wrapped if need be
const PICKER_LABEL: usize = 36; // cells: beside labels longer than this, details drift too far
pub const SPIN: &[char] = &['◜', '◠', '◝', '◞', '◡', '◟'];
const TAIL_LINES: usize = 5;

pub fn ctrl(k: &KeyEvent, c: char) -> bool {
    k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char(c)
}

/// What a picker draws: the question, what it is about, the rows (the chosen one marked, in the accent, on a band)
/// and the keys. A short list is read whole (labels wrap, details go under them when they do not fit beside); a
/// long one keeps a row each. A page too short for it all keeps the chosen row and the cancel key in sight.
#[allow(clippy::too_many_arguments)]
pub fn picker_body(
    title: &str,
    rows: &[(String, String)],
    shown: &[usize],
    at: usize,
    cols: usize,
    subtitle: &str,
    hint: &str,
    height: Option<usize>,
) -> Vec<Line> {
    let mut out: Vec<Line> =
        vec![Line::styled(St::PLAIN.bold(), &format!(" {}", fit(title, cols.saturating_sub(2).max(8))))];
    for para in subtitle.lines() {
        for line in wrap_plain(para.trim(), cols.saturating_sub(2).max(8)) {
            out.push(Line::styled(St::fg("dim"), &format!(" {line}")));
        }
    }
    out.push(Line::default());
    if shown.is_empty() {
        out.push(Line::styled(St::fg("dim"), "   nothing matches"));
    }
    let pos = shown.iter().position(|i| *i == at).unwrap_or(0);
    let start = pos.saturating_sub(PICKER_ROWS / 2).min(shown.len().saturating_sub(PICKER_ROWS));
    let room = cols.saturating_sub(4).max(12);
    let label_max = shown.iter().map(|i| width(&rows[*i].0)).max().unwrap_or(0);
    let detail_max = shown.iter().map(|i| width(&rows[*i].1)).max().unwrap_or(0);
    let short = rows.len() <= PICKER_SHORT;
    let stacked = detail_max > 0 && short && (label_max + 2 + detail_max > room || label_max > PICKER_LABEL);
    let label_w = label_max.min(if stacked || detail_max == 0 { room } else { room.saturating_sub(14).max(10) });
    let detail_w = if stacked { 0 } else { detail_max.min(room.saturating_sub(label_w + 2)) };
    for &i in shown.iter().skip(start).take(PICKER_ROWS) {
        let sel = i == at;
        let band = if sel { St::PLAIN.on("band") } else { St::PLAIN };
        let (label, detail) = &rows[i];
        let desc = if sel { St::fg("accent") } else { St::fg("dim") }.patch(band);
        let lab = if sel { St::fg("accent").bold() } else { St::PLAIN }.patch(band);
        let parts = if short { wrap_plain(label, label_w.max(1)) } else { vec![fit(label, label_w)] };
        let mut line = Line::default();
        line.push(if sel { St::fg("accent").patch(band) } else { St::PLAIN }, if sel { " ❯ " } else { "   " });
        line.push(lab, pad(&parts[0], label_w));
        if detail_w > 0 {
            line.push(desc, format!("  {}", pad(&fit(detail, detail_w), detail_w)));
        }
        if sel {
            line.pad_to(cols, band);
        } else {
            line.trim_end();
        }
        out.push(line);
        for extra in &parts[1..] {
            let mut l = Line::styled(lab, &format!("   {extra}"));
            if sel {
                l.pad_to(cols, band)
            }
            out.push(l);
        }
        if stacked && !detail.is_empty() {
            for extra in wrap_plain(detail, room.saturating_sub(2)) {
                let mut l = Line::styled(desc, &format!("     {extra}"));
                if sel {
                    l.pad_to(cols, band)
                }
                out.push(l);
            }
        }
    }
    if shown.len() > PICKER_ROWS {
        out.push(Line::styled(St::fg("dim"), &format!("   {} of {}", pos + 1, shown.len())));
    }
    out.push(Line::default());
    out.push(Line::styled(St::fg("dim"), &format!(" {}", fit(hint, cols.saturating_sub(2).max(8)))));
    if let Some(h) = height
        && out.len() > h
    {
        let mut out2 = vec![Line::styled(St::PLAIN.bold(), &format!(" {}", fit(title, cols.saturating_sub(2).max(1))))];
        if !subtitle.is_empty() && h >= 6 {
            out2.push(Line::styled(
                St::fg("dim"),
                &format!(
                    " {}",
                    fit(&subtitle.split_whitespace().collect::<Vec<_>>().join(" "), cols.saturating_sub(2).max(1))
                ),
            ));
        }
        let count = h.saturating_sub(out2.len() + 2).max(1);
        let start = pos.saturating_sub(count / 2).min(shown.len().saturating_sub(count));
        for &i in shown.iter().skip(start).take(count) {
            let sel = i == at;
            let mut l = Line::default();
            l.push(if sel { St::fg("accent") } else { St::PLAIN }, if sel { " ❯ " } else { "   " });
            l.push(
                if sel { St::fg("accent").bold() } else { St::PLAIN },
                fit(&rows[i].0, cols.saturating_sub(4).max(1)),
            );
            out2.push(l);
        }
        if shown.is_empty() {
            out2.push(Line::styled(St::fg("dim"), "   nothing matches"));
        }
        out2.push(Line::styled(
            St::fg("dim"),
            &format!(" {} of {}", if shown.is_empty() { 0 } else { pos + 1 }, shown.len()),
        ));
        out2.push(Line::styled(St::fg("dim"), &format!(" {}", fit(hint, cols.saturating_sub(2).max(1)))));
        return out2;
    }
    out
}

/// What a picker ended with.
#[derive(Debug, PartialEq, Eq, Clone)]
pub enum Pick {
    Cancel,
    Row(usize),
    /// The typed row: what was typed, offered when no label is exactly it.
    Typed(String),
    /// An action key: its name and the row it was on.
    Action(&'static str, Option<usize>),
}

impl Pick {
    pub fn row(&self) -> Option<usize> {
        if let Pick::Row(i) = self { Some(*i) } else { None }
    }
}

#[derive(Default)]
pub struct SelectOpts<'a> {
    pub subtitle: &'a str,
    pub initial: usize,
    pub filterable: bool,
    /// ("Use “{}”", detail): what was typed, offered as a row of its own.
    pub typed: Option<(&'a str, &'a str)>,
    /// (key, name): a key that ends the question with (name, the row it was on).
    pub actions: &'a [(char, &'static str)],
    pub keys: &'a str,
}

/// An arrow-key list: ↑/↓ move, Enter picks, Esc cancels, typing filters.
pub fn select(screen: &mut Screen, title: &str, rows: &[(String, String)], o: SelectOpts) -> Pick {
    let mut at = o.initial.min(rows.len().saturating_sub(1));
    let mut filter = String::new();
    let extra = rows.len();
    let offered = |filter: &str| -> bool {
        let q = filter.trim();
        o.typed.is_some() && !q.is_empty() && !rows.iter().any(|(l, _)| l == q)
    };
    let shown = |filter: &str| -> Vec<usize> {
        let q = filter.to_lowercase();
        let mut found: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, (l, d))| l.to_lowercase().contains(&q) || d.to_lowercase().contains(&q))
            .map(|(i, _)| i)
            .collect();
        if offered(filter) {
            found.push(extra);
        }
        found
    };
    loop {
        let idx = shown(&filter);
        let mut all: Vec<(String, String)> = rows.to_vec();
        if let (Some((label, detail)), true) = (o.typed, offered(&filter)) {
            all.push((label.replace("{}", filter.trim()), detail.to_string()));
        }
        let mut hint = format!(
            "↑↓ move · enter select · esc cancel{}",
            if o.keys.is_empty() { String::new() } else { format!(" · {}", o.keys) }
        );
        if o.filterable {
            hint += &if filter.is_empty() { " · type to filter".to_string() } else { format!(" · filter: {filter}") };
        }
        let lines = picker_body(
            title,
            &all,
            &idx,
            at,
            screen.cols as usize,
            o.subtitle,
            &hint,
            Some((screen.rows as usize).saturating_sub(2).max(4)),
        );
        screen.draw(&Bottom { lines, cursor: None, gap: true });
        let Some(ev) = screen.poll(Duration::from_millis(100)) else { continue };
        let Ev::Key(k) = ev else { continue };
        let mv = |step: isize, at: &mut usize| {
            if !idx.is_empty() {
                let pos = idx.iter().position(|i| i == at).unwrap_or(0) as isize;
                *at = idx[(pos + step).clamp(0, idx.len() as isize - 1) as usize];
            }
        };
        if let Some((_, name)) = o.actions.iter().find(|(c, _)| ctrl(&k, *c)) {
            let row = (idx.contains(&at) && at != extra).then_some(at);
            return Pick::Action(name, row);
        }
        match k.code {
            KeyCode::Up => mv(-1, &mut at),
            KeyCode::Down => mv(1, &mut at),
            KeyCode::PageUp => mv(-(PICKER_ROWS as isize), &mut at),
            KeyCode::PageDown => mv(PICKER_ROWS as isize, &mut at),
            _ if ctrl(&k, 'p') => mv(-1, &mut at),
            _ if ctrl(&k, 'n') => mv(1, &mut at),
            KeyCode::Enter => {
                let pick = if idx.contains(&at) { Some(at) } else { idx.first().copied() };
                return match pick {
                    Some(i) if i == extra && offered(&filter) => Pick::Typed(filter.trim().to_string()),
                    Some(i) => Pick::Row(i),
                    None => Pick::Cancel,
                };
            }
            KeyCode::Esc => return Pick::Cancel,
            _ if ctrl(&k, 'c') || ctrl(&k, 'd') => return Pick::Cancel,
            _ if ctrl(&k, 'l') => screen.clear(),
            KeyCode::Backspace => {
                filter.pop();
            }
            KeyCode::Char(c) if o.filterable && !k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {
                filter.push(c);
                let idx = shown(&filter);
                if !idx.is_empty() && !idx.contains(&at) {
                    at = idx[0];
                }
            }
            _ => {}
        }
    }
}

pub fn confirm(screen: &mut Screen, question: &str, yes: &str, no: &str) -> bool {
    select(screen, question, &[(yes.into(), String::new()), (no.into(), String::new())], SelectOpts::default())
        == Pick::Row(0)
}

/// A line to type: Enter returns it, Esc gives it up (None). `hidden`: shown as dots, its spaces dropped, as a key's
/// are; it is held only here and gone when the question closes.
pub fn ask(screen: &mut Screen, title: &str, subtitle: &str, default: &str, hidden: bool) -> Option<String> {
    let mut buf = crate::input::Buffer::default();
    buf.reset(default);
    loop {
        let cols = screen.cols as usize;
        let mut lines = vec![Line::styled(St::PLAIN.bold(), &format!(" {title}"))];
        for para in subtitle.lines() {
            for l in wrap_plain(para.trim(), cols.saturating_sub(2).max(8)) {
                lines.push(Line::styled(St::fg("dim"), &format!(" {l}")));
            }
        }
        let shown = if hidden { "•".repeat(buf.text.chars().count()) } else { buf.text.clone() };
        let before = if hidden { buf.text[..buf.cursor].chars().count() } else { width(&buf.text[..buf.cursor]) };
        let room = cols.saturating_sub(4).max(1);
        let skip = before.saturating_sub(room.saturating_sub(1));
        let mut field = Line::styled(St::fg("accent").bold(), " › ");
        field.push(St::PLAIN, text::cells(&shown, skip, skip + room));
        let cursor_row = lines.len() as u16;
        lines.push(field);
        let count = if hidden && !buf.text.is_empty() {
            format!("{} characters · ", buf.text.chars().count())
        } else {
            String::new()
        };
        lines.push(Line::default());
        lines.push(Line::styled(
            St::fg("dim"),
            &format!(" {count}enter {} · esc cancel", if hidden { "save" } else { "done" }),
        ));
        screen.draw(&Bottom { lines, cursor: Some((cursor_row, (3 + before - skip) as u16)), gap: true });
        let Some(ev) = screen.poll(Duration::from_millis(100)) else { continue };
        match ev {
            Ev::Paste(p) => {
                let p = if hidden {
                    p.split_whitespace().collect::<String>()
                } else {
                    p.split_whitespace().collect::<Vec<_>>().join(" ")
                };
                buf.insert(&p);
            }
            Ev::Key(k) => match k.code {
                KeyCode::Enter => {
                    let t = if hidden {
                        buf.text.split_whitespace().collect::<String>()
                    } else {
                        buf.text.trim().to_string()
                    };
                    return (!t.is_empty()).then_some(t);
                }
                KeyCode::Esc => return None,
                _ if ctrl(&k, 'c') || ctrl(&k, 'd') => return None,
                KeyCode::Backspace => buf.backspace(),
                KeyCode::Delete => buf.delete(),
                KeyCode::Left => buf.left(),
                KeyCode::Right => buf.right(),
                KeyCode::Home => buf.home(),
                KeyCode::End => buf.end(),
                _ if ctrl(&k, 'a') => buf.home(),
                _ if ctrl(&k, 'e') => buf.end(),
                _ if ctrl(&k, 'u') => buf.kill_line_start(),
                _ if ctrl(&k, 'k') => buf.kill_line_end(),
                _ if ctrl(&k, 'w') => buf.kill_word_back(),
                _ if ctrl(&k, 'l') => screen.clear(),
                KeyCode::Char(c) if !k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {
                    buf.insert(&c.to_string())
                }
                _ => {}
            },
            _ => {}
        }
    }
}

pub fn secret(screen: &mut Screen, title: &str, subtitle: &str) -> Option<String> {
    ask(screen, title, subtitle, "", true)
}

/// Run `work` in a thread while a line says what is being waited for, so the screen stays alive (and what work
/// prints to the log is seen). Esc stops waiting and returns None: the work is left to end by itself, unheard.
/// `tail` gives the output so far (a command's): its last lines show under the line, all of it with ctrl+o.
pub fn wait<T: Send + 'static>(
    screen: &mut Screen,
    label: &str,
    work: impl FnOnce() -> T + Send + 'static,
    tail: Option<&dyn Fn() -> String>,
) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("emptyhand-wait".into())
        .spawn(move || {
            let _ = tx.send(work());
        })
        .ok()?;
    let t0 = Instant::now();
    let mut whole = false;
    loop {
        if let Ok(v) = rx.try_recv() {
            return Some(v);
        }
        let secs = t0.elapsed().as_secs_f64();
        let cols = screen.cols as usize;
        let keys = format!(" · esc to stop waiting{}", if tail.is_some() { " · ctrl+o all of it" } else { "" });
        let mut head = Line::default();
        head.push(St::fg("accent"), format!(" {} ", SPIN[(secs * 8.0) as usize % SPIN.len()]));
        head.push(St::PLAIN, label);
        head.push(St::fg("dim"), format!("  {}{keys}", text::duration(secs)));
        let mut lines = vec![head];
        let out = tail.map(|t| t()).unwrap_or_default();
        let mut body: Vec<String> = out.trim_end_matches('\n').lines().map(str::to_string).collect();
        let keep = if whole { (screen.rows as usize).saturating_sub(6).max(3) } else { TAIL_LINES };
        if body.len() > keep {
            let n = body.len() - keep + 1;
            body = std::iter::once(format!("… +{n} lines"))
                .chain(body[body.len() - (keep - 1)..].iter().cloned())
                .collect();
        }
        for l in body {
            let mut line = Line::styled(St::fg("rule"), "   │ ");
            line.push(St::fg("dim"), fit(&text::plain_line(&l), cols.saturating_sub(6).max(10)));
            lines.push(line);
        }
        screen.draw(&Bottom { lines, cursor: None, gap: true });
        match screen.poll(Duration::from_millis(80)) {
            Some(Ev::Key(k)) if k.code == KeyCode::Esc || ctrl(&k, 'c') || ctrl(&k, 'd') => return None,
            Some(Ev::Key(k)) if ctrl(&k, 'o') => whole = !whole,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_picker_keeps_the_selected_choice_and_cancel_hint_visible() {
        let rows: Vec<(String, String)> = (0..20).map(|i| (format!("row {i}"), String::new())).collect();
        let shown: Vec<usize> = (0..20).collect();
        let lines = picker_body("Pick", &rows, &shown, 15, 40, "about it", "esc cancel", Some(8));
        let texts: Vec<String> = lines.iter().map(Line::plain).collect();
        assert!(lines.len() <= 8, "{texts:?}");
        assert!(texts.iter().any(|t| t.contains("❯ row 15")));
        assert!(texts.last().is_some_and(|t| t.contains("esc cancel")));
    }

    #[test]
    fn rows_with_wide_characters_line_up() {
        let rows = vec![("日本語".to_string(), "detail".to_string()), ("abc".to_string(), "detail".to_string())];
        let lines = picker_body("Pick", &rows, &[0, 1], 1, 40, "", "", None);
        let a = lines.iter().map(Line::plain).find(|t| t.contains("日本語")).expect("row");
        let b = lines.iter().map(Line::plain).find(|t| t.contains("abc")).expect("row");
        assert_eq!(width(&a[..a.find("detail").expect("d")]), width(&b[..b.find("detail").expect("d")]));
    }
}
