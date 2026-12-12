//! The context bar in the footer, and the slam it plays when the model shrinks its own context.
//!
//! At rest the bar sits in the footer in the accent. When the model edits its context the bar moves up to a stage
//! between the activity line and the input, sliding to the left edge (TRAVEL frames). There "The model is editing its
//! own context" shimmers behind a breathing diamond (WAIT), the slam plays, the result line holds (HOLD) and the bar
//! slides back down; the result line then stays in the scrollback as it was on the stage. The slam follows a 30 fps
//! keyframe plan: the edge pulls back a little (frames 16-30), slams to the new level with a light trail (30-44), and
//! on impact (44) the number turns white, sparks fly and the stage shakes by a column before a damped wobble settles.

use crate::style::{Palette, blend, hot, py_round, shimmer};
use crate::text::{Color, Line, St};
use std::time::Instant;

pub const FPS: f64 = 30.0;
const ARM: f64 = 16.0;
const GO: f64 = 30.0;
const HIT: f64 = 44.0;
const END: f64 = 90.0;
const TRAVEL: f64 = 10.0;
const WAIT: f64 = 60.0;
const HOLD: f64 = 45.0;
pub const TOTAL: f64 = 2.0 * TRAVEL + WAIT + END + HOLD;
pub const BREATH: f64 = 2.6;
const PULSE: f64 = 1.2;
pub const STAGE_ROWS: usize = 4;
pub const KINDS: &[&str] = &["line", "wide", "block"];
const PARTS: [char; 9] = [' ', '▏', '▎', '▍', '▌', '▋', '▊', '▉', '█'];
const WHITE: &str = "#ffffff";

#[derive(Clone, Debug)]
pub struct Cell {
    pub ch: char,
    pub fg: Option<String>,
    pub bg: Option<String>,
    pub bold: bool,
}

impl Cell {
    fn blank() -> Cell {
        Cell { ch: ' ', fg: None, bg: None, bold: false }
    }

    fn fg(ch: char, fg: &str) -> Cell {
        Cell { ch, fg: Some(fg.to_string()), bg: None, bold: false }
    }

    pub fn style(&self) -> St {
        St {
            fg: self.fg.as_deref().map_or(Color::None, Color::hex),
            bg: self.bg.as_deref().map_or(Color::None, Color::hex),
            bold: self.bold,
            ..St::PLAIN
        }
    }
}

/// Cells as a line of spans.
pub fn line(cells: &[Cell]) -> Line {
    let mut l = Line::default();
    for c in cells {
        l.push(c.style(), c.ch.to_string());
    }
    l
}

/// How many cells the footer's bar gets in a footer this wide (0: no room for a bar).
pub fn bar_width(columns: usize, kind: &str) -> usize {
    if columns < 72 {
        return 0;
    }
    if kind == "wide" {
        return if columns < 90 {
            16
        } else if columns < 100 {
            24
        } else if columns < 140 {
            40
        } else {
            48
        };
    }
    if columns < 90 {
        12
    } else if columns < 100 {
        16
    } else if columns < 140 {
        24
    } else {
        32
    }
}

fn ease(u: f64) -> f64 {
    let u = u.clamp(0.0, 1.0);
    u * u * (3.0 - 2.0 * u)
}

/// A small fixed random sequence (the sparks' directions; a shake's side), the same every time.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 11) as f64) / ((1u64 << 53) as f64)
    }
}

/// One context edit: the share of the window in use before it and after it (0..1).
pub struct Slam {
    pub a: f64,
    pub b: f64,
    pub note: String,
    pub doing: &'static str,
    pub done_label: &'static str,
    t0: Instant,
    sparks: Vec<(f64, f64, f64, f64)>,
    top_speed: f64,
}

impl Slam {
    pub fn new(before: f64, after: f64, note: &str, by_model: bool) -> Slam {
        let (doing, done_label) = if by_model {
            ("The model is editing its own context", "The model edited its own context")
        } else {
            ("Loading your edited context", "You edited the context")
        };
        let mut rnd = Rng(44);
        let sparks = (0..24)
            .map(|_| {
                let (ang, v) = ((rnd.next() * 360.0).to_radians(), 0.5 + rnd.next() * 1.2);
                (ang.cos() * v * 1.3, ang.sin() * v * 0.22, 14.0 + rnd.next() * 16.0, rnd.next() * 3.0)
            })
            .collect();
        let mut s = Slam {
            a: before.clamp(0.0, 1.0) * 100.0,
            b: after.clamp(0.0, 1.0) * 100.0,
            note: note.to_string(),
            doing,
            done_label,
            t0: Instant::now(),
            sparks,
            top_speed: 1.0,
        };
        let top =
            (GO as i32..=HIT as i32).map(|f| (s.edge(f as f64) - s.edge(f as f64 - 1.0)).abs()).fold(0.0, f64::max);
        s.top_speed = if top > 0.0 { top } else { 1.0 };
        s
    }

    pub fn clock(&self) -> f64 {
        self.t0.elapsed().as_secs_f64() * FPS
    }

    pub fn done(&self) -> bool {
        self.clock() >= TOTAL
    }

    /// The result line, cell for cell as the scrollback prints it once the stage closes.
    pub fn line(&self, p: &Palette) -> Vec<Cell> {
        let mut cells = vec![Cell::blank(), Cell::fg('◆', p.get("text")), Cell::blank()];
        cells.extend(self.done_label.chars().map(|ch| Cell { bold: true, ..Cell::fg(ch, p.get("text")) }));
        if !self.note.is_empty() {
            cells.extend(" · ".chars().map(|ch| Cell::fg(ch, p.get("dim"))));
            cells.extend(self.note.chars().map(|ch| Cell::fg(ch, p.get("text"))));
        }
        cells
    }

    /// Where the bar ends at slam frame f, in percent.
    fn edge(&self, f: f64) -> f64 {
        if f < ARM {
            return self.a;
        }
        let pull = 2.5f64.min((100.0 - self.a) / 2.0);
        if f < GO {
            return self.a + pull * (1.0 - (1.0 - (f - ARM) / (GO - ARM)).powi(3));
        }
        if f < HIT {
            return self.a + pull + (self.b - self.a - pull) * ((f - GO) / (HIT - GO)).powi(4);
        }
        let t = f - HIT;
        (self.b + 2.6 * (-t / 5.0).exp() * (t * 0.8).sin()).max(0.0)
    }
}

fn gradient(p: &Palette) -> String {
    p.get("accent").to_lowercase()
}

#[allow(clippy::too_many_arguments)]
fn bar(
    pct: f64,
    n: usize,
    p: &Palette,
    heat: f64,
    head: f64,
    trail: f64,
    glint: f64,
    afterglow: f64,
    freed: f64,
    kind: &str,
) -> Vec<Cell> {
    if kind == "block" {
        return block(pct, n, p, heat, head, trail, glint, afterglow, freed);
    }
    let nf = n as f64;
    let ke = pct / 100.0 * nf;
    let ek = (n.saturating_sub(1)).min(ke as usize);
    let fr = ke - ke.trunc();
    let last: isize =
        (if fr >= 0.5 || ke >= nf { ek as isize } else { ek as isize - 1 }).max(if pct >= 0.5 { 0 } else { -1 });
    let mut cells: Vec<Cell> = (0..n)
        .map(|k| {
            if (k as isize) <= last {
                let toward = ((k as f64 + 0.5) / ke.max(1.0)).min(1.0);
                let mut c = blend(&gradient(p), WHITE, heat * (0.2 + 0.65 * toward * toward));
                if k as isize == last && head > 0.02 {
                    c = blend(&c, WHITE, head);
                }
                return Cell::fg('━', &c);
            }
            let (mut c, d) = (p.get("rule").to_string(), k as f64 + 0.5 - ke);
            if trail > 0.5 && d < trail {
                c = blend(&c, &blend(&gradient(p), WHITE, 0.55 + heat * 0.4), (1.0 - d / trail).powf(1.1));
            } else if afterglow > 0.0 && (k as f64) < freed {
                c = blend(&c, &gradient(p), 0.4 * afterglow * (1.0 - d / 2.0f64.max((freed - ke) * 0.7)).max(0.0));
            }
            Cell::fg('━', &c)
        })
        .collect();
    if glint > 0.05 {
        for (k, cell) in cells.iter_mut().enumerate() {
            let g = glint * (1.0 - (k as f64 + 0.5 - ke).abs() / 4.0).max(0.0);
            if g > 0.05
                && let Some(fg) = &cell.fg
            {
                cell.fg = Some(blend(fg, WHITE, g));
            }
        }
    }
    cells
}

#[allow(clippy::too_many_arguments)]
fn block(
    pct: f64,
    n: usize,
    p: &Palette,
    heat: f64,
    head: f64,
    trail: f64,
    glint: f64,
    afterglow: f64,
    freed: f64,
) -> Vec<Cell> {
    let nf = n as f64;
    let ke = (pct / 100.0 * nf).max(if pct > 0.25 { 1.0 / 8.0 } else { 0.0 });
    let edge = ((ke.ceil() as isize - 1).max(0) as usize).min(n.saturating_sub(1));
    (0..n)
        .map(|k| {
            let kf = k as f64;
            let toward = ((kf + 0.5) / ke.max(1.0)).min(1.0);
            let mut fill = blend(&gradient(p), WHITE, heat * (0.2 + 0.65 * toward * toward));
            if k == edge && head > 0.02 {
                fill = blend(&fill, WHITE, head);
            }
            let g = glint * (1.0 - (kf + 0.5 - ke).abs() / 4.0).max(0.0);
            if g > 0.05 {
                fill = blend(&fill, WHITE, g);
            }
            let (mut track, d) = (p.get("rule").to_string(), kf + 0.5 - ke);
            if trail > 0.5 && 0.0 < d && d < trail {
                track = blend(&track, &blend(&gradient(p), WHITE, 0.55 + heat * 0.4), (1.0 - d / trail).powf(1.1));
            } else if afterglow > 0.0 && kf < freed && d > 0.0 {
                track =
                    blend(&track, &gradient(p), 0.4 * afterglow * (1.0 - d / 2.0f64.max((freed - ke) * 0.7)).max(0.0));
            }
            let eighths = py_round((ke - kf).clamp(0.0, 1.0) * 8.0) as usize;
            if eighths >= 8 {
                Cell::fg('█', &fill)
            } else if eighths == 0 {
                Cell::fg('█', &track)
            } else {
                Cell { ch: PARTS[eighths], fg: Some(fill), bg: Some(track), bold: false }
            }
        })
        .collect()
}

/// The footer's bar at rest, then a space and the percentage.
pub fn footer(level: f64, n: usize, p: &Palette, kind: &str) -> Vec<Cell> {
    let mut cells = bar(level * 100.0, n, p, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, kind);
    cells.push(Cell::blank());
    cells.extend(format!("{:>3}%", py_round(level * 100.0) as i64).chars().map(|ch| Cell::fg(ch, p.get("dim"))));
    cells
}

/// The rows between the activity line and the input while a slam plays: sparks, the label, the bar, sparks.
/// `origin` is (column, cells) of the bar in the footer, where it travels from and back to.
pub fn stage(slam: &Slam, width: usize, p: &Palette, origin: (usize, usize), kind: &str) -> Vec<Vec<Cell>> {
    let g = slam.clock();
    let f = g - TRAVEL - WAIT;
    let mut rows: Vec<Vec<Cell>> = (0..STAGE_ROWS).map(|_| (0..width).map(|_| Cell::blank()).collect()).collect();
    let (tx, tn) = (10.0, origin.1 as f64);
    let (ox, on) = (origin.0 as f64, origin.1 as f64);
    let (mut pct, mut heat, mut head, mut trail, mut glint, mut afterglow, mut hit) =
        (slam.a, 0.0, 0.0, 0.0, 0.0, 0.0, false);
    let (x, n);
    if g < TRAVEL {
        let u = ease(g / TRAVEL);
        x = py_round(ox + (tx - ox) * u);
        n = py_round(on + (tn - on) * u).max(4.0);
    } else if f < END + HOLD {
        x = tx;
        n = tn;
        hit = f >= HIT;
        let ht = f - HIT;
        pct = slam.edge(f);
        let span = (slam.a / slam.b.max(0.1) - 1.0).max(0.01);
        let fade = if hit { (1.0 - ht / (END - HIT - 6.0)).max(0.0) } else { 1.0 };
        heat = fade
            * if hit {
                (-ht / 14.0).exp()
            } else if f < GO {
                0.12 * ((f - ARM) / (GO - ARM)).clamp(0.0, 1.0)
            } else {
                0.12f64.max((slam.a / pct.max(slam.b).max(0.1) - 1.0) / span)
            };
        let speed = if hit { 0.0 } else { (slam.edge(f) - slam.edge(f - 1.0)).abs() / slam.top_speed };
        head = fade
            * if hit {
                (-ht / 5.0).exp()
            } else {
                0.3 * ((f - ARM) / (GO - ARM)).clamp(0.0, 1.0) + 0.7 * (speed * 1.5).min(1.0)
            };
        trail = (n * 0.5).min(speed * n * 0.6);
        glint = if hit && ht < 9.0 { (-ht / 2.2).exp() } else { 0.0 };
        afterglow = if !hit && f >= GO { 1.0 } else { 0.0 };
    } else {
        let u = ease((g - TRAVEL - WAIT - END - HOLD) / TRAVEL);
        pct = slam.b;
        x = py_round(tx + (ox - tx) * u);
        n = py_round(tn + (on - tn) * u).max(4.0);
    }
    let n = n as usize;
    let x = (x as isize).clamp(0, (width as isize - n as isize - 6).max(0)) as usize;
    let label: Vec<Cell> = if f >= HIT {
        let mut l = slam.line(p);
        l[1] = Cell {
            ch: '◆',
            fg: Some(blend(p.get("text"), hot(p), (-(f - HIT) / 4.0).exp())),
            bg: None,
            bold: f - HIT < 12.0,
        };
        l
    } else {
        let secs = g / FPS;
        let pulse = 0.5 - 0.5 * (2.0 * std::f64::consts::PI * secs / PULSE).cos();
        let mark = Cell {
            ch: ['◇', '◈', '◆'][((pulse * 3.0) as usize).min(2)],
            fg: Some(blend(p.get("dim"), hot(p), 0.2 + 0.8 * pulse)),
            bg: None,
            bold: pulse > 0.66,
        };
        let mut l = vec![Cell::blank(), mark, Cell::blank()];
        let colours = shimmer(slam.doing.chars().count(), secs, p);
        l.extend(slam.doing.chars().zip(colours).map(|(ch, c)| Cell::fg(ch, &c)));
        l
    };
    for (i, cell) in label.iter().take(width).enumerate() {
        rows[1][i] = cell.clone();
    }
    if x >= 8 {
        for (i, ch) in "context".chars().enumerate() {
            rows[2][x - 8 + i] = Cell::fg(ch, p.get("dim"));
        }
    }
    for (i, cell) in
        bar(pct, n, p, heat, head, trail, glint, afterglow, slam.a / 100.0 * n as f64, kind).into_iter().enumerate()
    {
        if x + i < width {
            rows[2][x + i] = cell;
        }
    }
    let number = format!("{:>3}%", py_round(pct) as i64);
    for (i, ch) in number.chars().enumerate() {
        if x + n + 1 + i < width {
            rows[2][x + n + 1 + i] =
                Cell { ch, fg: Some(blend(p.get("dim"), hot(p), heat)), bg: None, bold: heat > 0.3 };
        }
    }
    if hit {
        let ht = f - HIT;
        let tip = x as f64 + slam.b / 100.0 * n as f64;
        let mut lit_at: std::collections::HashMap<(usize, usize), (f64, char)> = std::collections::HashMap::new();
        for &(vx, vy, life, delay) in &slam.sparks {
            let lt = ht - delay;
            if !(0.5..=life).contains(&lt) {
                continue;
            }
            for (back, dim) in [(0.0, 1.0), (1.0, 0.5), (2.0, 0.22)] {
                let u = lt - back;
                if u < 0.0 {
                    continue;
                }
                let k = (1.0 - 0.86f64.powf(u)) / 0.14;
                let (sx, sy) = (tip + vx * k, 2.5 + vy * k + 0.006 * u * u);
                let (cx, cy) = (sx as isize, sy.floor() as isize);
                if !(0..STAGE_ROWS as isize).contains(&cy) || !(0..width as isize).contains(&cx) {
                    continue;
                }
                let lit = (1.0 - lt / life) * dim;
                let frac = sy - cy as f64;
                let glyph = if frac < 0.36 {
                    '˙'
                } else if frac < 0.64 {
                    '·'
                } else {
                    '.'
                };
                let key = (cx as usize, cy as usize);
                if lit > lit_at.get(&key).map_or(0.0, |v| v.0) {
                    lit_at.insert(key, (lit, glyph));
                }
            }
        }
        let text_end = label.len() + 1;
        for ((cx, cy), (lit, glyph)) in lit_at {
            if rows[cy][cx].ch == ' ' && !(cy == 1 && cx < text_end) {
                let c = blend(
                    &blend(p.get("rule"), p.get("accent"), 0.4),
                    &blend(p.get("accent"), hot(p), lit),
                    0.3 + 0.7 * lit,
                );
                rows[cy][cx] = Cell { ch: glyph, fg: Some(c), bg: None, bold: lit > 0.7 };
            }
        }
        if ht < 8.0 {
            let shake = (py_round((Rng(f as u64 + 1).next() - 0.5) * 3.2 * (-ht / 3.5).exp()) as i64).clamp(-1, 1);
            for row in &mut rows {
                if shake > 0 {
                    row.insert(0, Cell::blank());
                    row.pop();
                } else if shake < 0 {
                    row.remove(0);
                    row.push(Cell::blank());
                }
            }
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::DARK;

    #[test]
    fn the_footer_bar_is_one_calm_colour_and_ends_on_a_whole_cell() {
        let cells = footer(0.5, 12, &DARK, "line");
        let filled: Vec<&Cell> = cells.iter().take(12).filter(|c| c.fg.as_deref() == Some("#a48bff")).collect();
        assert_eq!(filled.len(), 6);
        assert_eq!(cells.iter().skip(12).map(|c| c.ch).collect::<String>(), "  50%");
    }

    #[test]
    fn bar_widths_follow_the_terminal() {
        assert_eq!(bar_width(70, "wide"), 0);
        assert_eq!(bar_width(80, "wide"), 16);
        assert_eq!(bar_width(100, "line"), 24);
    }
}
