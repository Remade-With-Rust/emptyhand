//! Colours: two palettes, dark (the default) and light, chosen by `"theme"` in the settings or `/theme`; without a
//! setting the terminal is asked for its background (OSC 11), and COLORFGBG is the fallback.
//!
//! The roles, sparingly: what a person acts on, the context bar and the working dot are the accent; the shell's `$`
//! and `!` are pink; green, red and amber mean ok, error and warning and nothing else. The rest is greys.

use crate::text::{Color, St};

pub const ROLES: &[&str] = &[
    "accent", "text", "dim", "rule", "ok", "err", "warn", "code", "shell", "str", "num", "add_bg", "del_bg", "add",
    "del", "band",
];

pub struct Palette {
    pub name: &'static str,
    pub roles: &'static [(&'static str, &'static str)],
}

impl Palette {
    pub fn get(&self, role: &str) -> &'static str {
        self.roles.iter().find(|(r, _)| *r == role).map_or("#888888", |(_, c)| c)
    }
}

pub static DARK: Palette = Palette {
    name: "dark",
    roles: &[
        ("accent", "#A48BFF"),
        ("text", "#F5F5F2"),
        ("dim", "#9C9CA1"),
        ("rule", "#55555C"),
        ("ok", "#5CC98B"),
        ("err", "#FF6B6B"),
        ("warn", "#F2B84B"),
        ("code", "#8FB6FF"),
        ("shell", "#FF4D8D"),
        ("str", "#9AD9AE"),
        ("num", "#EDC27A"),
        ("add_bg", "#14361F"),
        ("del_bg", "#451A20"),
        ("add", "#7EE2A8"),
        ("del", "#FFA8B4"),
        ("band", "#26262B"),
    ],
};

pub static LIGHT: Palette = Palette {
    name: "light",
    roles: &[
        ("accent", "#6B3FF2"),
        ("text", "#0B0B0C"),
        ("dim", "#66666B"),
        ("rule", "#B4B4AE"),
        ("ok", "#1A7F37"),
        ("err", "#CF222E"),
        ("warn", "#8F5F00"),
        ("code", "#2A5FD1"),
        ("shell", "#D92A5E"),
        ("str", "#22723F"),
        ("num", "#8A5300"),
        ("add_bg", "#DCF3E0"),
        ("del_bg", "#FBE2E0"),
        ("add", "#1A7F37"),
        ("del", "#CF222E"),
        ("band", "#E9E9E4"),
    ],
};

pub const THEMES: &[&str] = &["auto", "dark", "light"];

static CURRENT: std::sync::RwLock<&'static Palette> = std::sync::RwLock::new(&DARK);

/// The palette the screen draws in now.
pub fn current() -> &'static Palette {
    *CURRENT.read().unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub fn set_current(p: &'static Palette) {
    *CURRENT.write().unwrap_or_else(std::sync::PoisonError::into_inner) = p;
}

pub fn palette(name: &str) -> &'static Palette {
    if name == "light" { &LIGHT } else { &DARK }
}

/// A palette by name, or None for "auto" and anything else.
pub fn named(name: &str) -> Option<&'static Palette> {
    match name {
        "dark" => Some(&DARK),
        "light" => Some(&LIGHT),
        _ => None,
    }
}

/// An OSC 11 reply ("rgb:RRRR/GGGG/BBBB", with or without its ESC ] 11 ; and terminator) as "dark" or "light".
pub fn background_theme(reply: &str) -> Option<&'static str> {
    let s = reply.trim_start_matches("\x1b]11;").trim_end_matches('\x07').trim_end_matches("\x1b\\");
    let rest = s.strip_prefix("rgb:")?;
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.len() != 3
        || parts.iter().any(|p| p.is_empty() || p.len() > 4 || !p.chars().all(|c| c.is_ascii_hexdigit()))
    {
        return None;
    }
    let v: Vec<f64> = parts
        .iter()
        .map(|p| i64::from_str_radix(p, 16).unwrap_or(0) as f64 / (16f64.powi(p.len() as i32) - 1.0))
        .collect();
    Some(if 0.2126 * v[0] + 0.7152 * v[1] + 0.0722 * v[2] > 0.5 { "light" } else { "dark" })
}

/// The palette for a setting: dark or light as named, else by what the terminal said (`asked`), else COLORFGBG.
pub fn detect(setting: Option<&str>, asked: Option<&str>) -> &'static str {
    match setting {
        Some("dark") => return "dark",
        Some("light") => return "light",
        _ => {}
    }
    if let Some(a) = asked {
        return if a == "light" { "light" } else { "dark" };
    }
    let fgbg = std::env::var("COLORFGBG").unwrap_or_default();
    match fgbg.rsplit(';').next().and_then(|b| b.parse::<i32>().ok()) {
        Some(7 | 15) => "light",
        _ => "dark",
    }
}

/// A colour as the terminal is given it.
pub fn resolve(c: Color, p: &Palette) -> Option<ratatui::style::Color> {
    match c {
        Color::None => None,
        Color::Role(r) => {
            let (r, g, b) = rgb(p.get(r));
            Some(ratatui::style::Color::Rgb(r, g, b))
        }
        Color::Rgb(r, g, b) => Some(ratatui::style::Color::Rgb(r, g, b)),
    }
}

pub fn to_ratatui(st: St, p: &Palette) -> ratatui::style::Style {
    use ratatui::style::Modifier;
    let mut s = ratatui::style::Style::default();
    if let Some(c) = resolve(st.fg, p) {
        s = s.fg(c);
    }
    if let Some(c) = resolve(st.bg, p) {
        s = s.bg(c);
    }
    let mut m = Modifier::empty();
    if st.bold {
        m |= Modifier::BOLD;
    }
    if st.italic {
        m |= Modifier::ITALIC;
    }
    if st.underline {
        m |= Modifier::UNDERLINED;
    }
    if st.reverse {
        m |= Modifier::REVERSED;
    }
    if st.strike {
        m |= Modifier::CROSSED_OUT;
    }
    s.add_modifier(m)
}

/// The SGR sequence that starts `st`, for text written outside the full screen (the scrollback left on leaving).
pub fn sgr(st: St, p: &Palette) -> String {
    let mut codes: Vec<String> = Vec::new();
    if st.bold {
        codes.push("1".into());
    }
    if st.italic {
        codes.push("3".into());
    }
    if st.underline {
        codes.push("4".into());
    }
    if st.reverse {
        codes.push("7".into());
    }
    if st.strike {
        codes.push("9".into());
    }
    if let Some(ratatui::style::Color::Rgb(r, g, b)) = resolve(st.fg, p) {
        codes.push(format!("38;2;{r};{g};{b}"));
    }
    if let Some(ratatui::style::Color::Rgb(r, g, b)) = resolve(st.bg, p) {
        codes.push(format!("48;2;{r};{g};{b}"));
    }
    if codes.is_empty() { String::new() } else { format!("\x1b[{}m", codes.join(";")) }
}

// ---- colour maths (the meter's light, the working dot) ------------------------------------------------------- //

pub fn rgb(hex: &str) -> (u8, u8, u8) {
    let h = hex.trim_start_matches('#');
    let p = |i: usize| h.get(i..i + 2).and_then(|s| u8::from_str_radix(s, 16).ok()).unwrap_or(0);
    (p(0), p(2), p(4))
}

pub fn hex((r, g, b): (u8, u8, u8)) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// From `a` toward `b` by `t` (0..1), as Python's round() rounds the channels.
pub fn blend(a: &str, b: &str, t: f64) -> String {
    let t = t.clamp(0.0, 1.0);
    let (x, y) = (rgb(a), rgb(b));
    let ch = |u: u8, v: u8| py_round(f64::from(u) + (f64::from(v) - f64::from(u)) * t) as u8;
    hex((ch(x.0, y.0), ch(x.1, y.1), ch(x.2, y.2)))
}

/// Python's round(): halves to even.
pub fn py_round(x: f64) -> f64 {
    let r = x.round();
    if (x - x.trunc()).abs() == 0.5 { 2.0 * (x / 2.0).round() } else { r }
}

fn oklch(c: &str) -> (f64, f64, f64) {
    let (r8, g8, b8) = rgb(c);
    let lin = |v: u8| {
        let v = f64::from(v) / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    let (r, g, b) = (lin(r8), lin(g8), lin(b8));
    let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
    let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
    let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
    let ll = 0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s;
    let a = 1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s;
    let bb = 0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s;
    (ll, a.hypot(bb), bb.atan2(a))
}

fn oklch_hex(l: f64, c: f64, h: f64) -> Option<String> {
    let (a, b) = (c * h.cos(), c * h.sin());
    let cube = |x: f64| x * x * x;
    let l_ = cube(l + 0.3963377774 * a + 0.2158037573 * b);
    let m_ = cube(l - 0.1055613458 * a - 0.0638541728 * b);
    let s_ = cube(l - 0.0894841775 * a - 1.2914855480 * b);
    let rgb = [
        4.0767416621 * l_ - 3.3077115913 * m_ + 0.2309699292 * s_,
        -1.2684380046 * l_ + 2.6097574011 * m_ - 0.3413193965 * s_,
        -0.0041960863 * l_ - 0.7034186147 * m_ + 1.7076147010 * s_,
    ];
    if rgb.iter().any(|v| *v < -1e-4 || *v > 1.0 + 1e-4) {
        return None;
    }
    let enc = |v: f64| {
        let v = v.clamp(0.0, 1.0);
        py_round(255.0 * if v <= 0.0031308 { 12.92 * v } else { 1.055 * v.max(0.0).powf(1.0 / 2.4) - 0.055 }) as u8
    };
    Some(hex((enc(rgb[0]), enc(rgb[1]), enc(rgb[2]))))
}

/// From `grey` (its lightness only) to `colour` along that colour's own hue: every step in between is the same
/// colour, only greyer.
pub fn tint(grey: &str, colour: &str, t: f64) -> String {
    let t = t.clamp(0.0, 1.0);
    let l0 = oklch(grey).0;
    let (l1, c1, h) = oklch(colour);
    let l = l0 + (l1 - l0) * t;
    let mut c = c1 * t;
    while c > 0.0 && oklch_hex(l, c, h).is_none() {
        c -= 0.005;
    }
    oklch_hex(l, c.max(0.0), h).unwrap_or_else(|| blend(grey, colour, t))
}

pub fn is_dark(p: &Palette) -> bool {
    oklch(p.get("text")).0 > 0.6
}

pub const WHITE: &str = "#ffffff";

/// What a flash of light heads for: white on a dark terminal, the text colour on a light one.
pub fn hot(p: &Palette) -> &'static str {
    if is_dark(p) { WHITE } else { p.get("text") }
}

pub const SWEEP: f64 = 3.0;

/// Colours for n letters with a band of light sweeping slowly along them, grey letters lit toward white (dark) or
/// the text colour (light).
pub fn shimmer(n: usize, secs: f64, p: &Palette) -> Vec<String> {
    let peak = hot(p);
    let period = SWEEP.max((n as f64 + 8.0) / 9.0);
    let centre = ((secs % period) / period) * (n as f64 + 8.0) - 4.0;
    (0..n)
        .map(|i| {
            let lit = (1.0 - (i as f64 - centre).abs() / 5.0).max(0.0).powf(1.2);
            blend(p.get("dim"), peak, 0.9 * lit)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_replies() {
        assert_eq!(background_theme("\x1b]11;rgb:0000/0000/0000\x07"), Some("dark"));
        assert_eq!(background_theme("rgb:ffff/ffff/ffff"), Some("light"));
        assert_eq!(background_theme("\x1b]11;rgb:fd/f6/e3\x1b\\"), Some("light"));
        assert_eq!(background_theme("rgb:12/34"), None);
    }

    #[test]
    fn blends_round_as_python_does() {
        assert_eq!(blend("#000000", "#ffffff", 0.5), "#808080");
        assert_eq!(blend("#9C9CA1", "#ffffff", 0.0), "#9c9ca1");
    }
}
