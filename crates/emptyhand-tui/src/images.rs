//! Images in what the person types: a file dragged into the terminal (pasted as its path), image files named in a
//! message, and the clipboard's image (Ctrl-V).

use std::path::{Path, PathBuf};

const EXTS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp"];

fn has_image_ext(s: &str) -> bool {
    let low = s.to_lowercase();
    EXTS.iter().any(|e| low.ends_with(&format!(".{e}")))
}

/// The file `raw` names, relative to `cwd` unless absolute; a screenshot name with a plain space before AM/PM also
/// finds the file macOS wrote with a narrow no-break space there, and the other way round.
fn existing(raw: &str, cwd: &Path) -> Option<PathBuf> {
    let expanded = if let Some(rest) = raw.strip_prefix("~/") {
        std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(|h| PathBuf::from(h).join(rest))?
    } else {
        PathBuf::from(raw)
    };
    let path = if expanded.is_absolute() { expanded } else { cwd.join(expanded) };
    if path.is_file() {
        return Some(path);
    }
    let s = path.to_string_lossy().into_owned();
    for (a, b) in [(" ", "\u{202f}"), ("\u{202f}", " ")] {
        for ampm in ["AM.", "PM."] {
            if let Some(at) = s.rfind(&format!("{a}{ampm}")) {
                let other = format!("{}{b}{}", &s[..at], &s[at + a.len()..]);
                if Path::new(&other).is_file() {
                    return Some(PathBuf::from(other));
                }
            }
        }
    }
    None
}

fn unescape(raw: &str) -> String {
    let mut out = String::new();
    let mut it = raw.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            if let Some(n) = it.next() {
                out.push(n);
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn image_file(raw: &str, cwd: &Path, shell_escaped: bool) -> Option<PathBuf> {
    if let Some(p) = existing(raw, cwd) {
        return Some(p);
    }
    if shell_escaped {
        let u = unescape(raw);
        if u != raw {
            return existing(&u, cwd);
        }
    }
    None
}

/// The image file `text` names, when the whole text is one path (a file dragged into the terminal).
pub fn image_path(text: &str, cwd: &Path) -> Option<PathBuf> {
    let raw = text.trim();
    let quoted =
        raw.len() > 1 && (raw.starts_with('\'') && raw.ends_with('\'') || raw.starts_with('"') && raw.ends_with('"'));
    let raw = if quoted { &raw[1..raw.len() - 1] } else { raw };
    if raw.contains('\n') || !has_image_ext(raw) {
        return None;
    }
    image_file(raw, cwd, !quoted)
}

/// Image files named in a message (dragged in, quoted, or typed): those read, and a note for each that could not be.
pub fn find_images(text: &str, cwd: &Path, max_bytes: usize) -> (Vec<(PathBuf, Vec<u8>)>, Vec<String>) {
    let mut images = Vec::new();
    let mut problems = Vec::new();
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut candidates: Vec<(String, bool)> = Vec::new();
    // quoted names first, then unquoted runs to the first space a shell would split at
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if (c == '\'' || c == '"')
            && let Some(end) = chars[i + 1..].iter().position(|x| *x == c)
        {
            let inner: String = chars[i + 1..i + 1 + end].iter().collect();
            if has_image_ext(&inner) {
                candidates.push((inner, false));
            }
            i += end + 2;
            continue;
        }
        if !c.is_whitespace() {
            let mut j = i;
            let mut word = String::new();
            while j < chars.len()
                && (!chars[j].is_whitespace()
                    || chars[j] == '\u{a0}'
                    || chars[j] == '\u{202f}'
                    || (j > 0 && chars[j - 1] == '\\'))
            {
                word.push(chars[j]);
                j += 1;
            }
            let trimmed = word.trim_end_matches([',', '.', ';', ':', ')', '!', '?']);
            if has_image_ext(trimmed) {
                candidates.push((trimmed.to_string(), true));
            }
            i = j;
            continue;
        }
        i += 1;
    }
    for (raw, escaped) in candidates {
        let Some(path) = image_file(&raw, cwd, escaped) else { continue };
        if seen.contains(&path) {
            continue;
        }
        seen.push(path.clone());
        let Ok(data) = std::fs::read(&path) else { continue };
        if data.len() <= max_bytes && !emptyhand_providers::image_mime(&data).is_empty() {
            images.push((path, data));
        } else {
            problems.push(format!(
                "{} was not attached ({})",
                path.display(),
                if data.len() > max_bytes { "too large" } else { "not a valid image" }
            ));
        }
    }
    (images, problems)
}

/// The clipboard's image as PNG bytes: macOS through osascript, Wayland through wl-paste, X11 through xclip,
/// Windows through PowerShell.
pub fn clipboard_image() -> Option<Vec<u8>> {
    use std::process::{Command, Stdio};
    let run = |cmd: &str, args: &[&str]| -> Option<Vec<u8>> {
        let o = Command::new(cmd).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
        (o.status.success() && !o.stdout.is_empty()).then_some(o.stdout)
    };
    if cfg!(target_os = "macos") {
        let tmp = std::env::temp_dir().join(format!("emptyhand-clip-{}.png", std::process::id()));
        let script = format!(
            "set f to (open for access POSIX file \"{}\" with write permission)\ntry\nwrite (the clipboard as «class PNGf») to f\nend try\nclose access f",
            tmp.display()
        );
        let _ = Command::new("osascript").args(["-e", &script]).output();
        let data = std::fs::read(&tmp).ok().filter(|d| !d.is_empty());
        let _ = std::fs::remove_file(&tmp);
        return data;
    }
    if cfg!(windows) {
        let tmp = std::env::temp_dir().join(format!("emptyhand-clip-{}.png", std::process::id()));
        let ps = format!(
            "Add-Type -AssemblyName System.Windows.Forms; $i=[Windows.Forms.Clipboard]::GetImage(); if ($i) {{ $i.Save('{}') }}",
            tmp.display()
        );
        let _ = Command::new("powershell")
            .args(["-NoProfile", "-STA", "-Command", &ps])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let data = std::fs::read(&tmp).ok().filter(|d| !d.is_empty());
        let _ = std::fs::remove_file(&tmp);
        return data;
    }
    if std::env::var_os("WAYLAND_DISPLAY").is_some()
        && let Some(types) = run("wl-paste", &["--list-types"])
        && String::from_utf8_lossy(&types).split_whitespace().any(|t| t == "image/png")
    {
        return run("wl-paste", &["--type", "image/png"]);
    }
    if let Some(targets) = run("xclip", &["-selection", "clipboard", "-t", "TARGETS", "-o"])
        && String::from_utf8_lossy(&targets).split_whitespace().any(|t| t == "image/png")
    {
        return run("xclip", &["-selection", "clipboard", "-t", "image/png", "-o"]);
    }
    None
}
