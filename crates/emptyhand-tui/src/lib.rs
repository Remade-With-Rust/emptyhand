//! Emptyhand's interactive terminal session: the conversation scrolls in a log above, the input stays at the bottom
//! while the model works, and questions (pickers, a key typed unseen, a wait) take the input's place.

pub mod ask;
pub mod commands;
pub mod highlight;
pub mod images;
pub mod input;
pub mod log;
pub mod markdown;
pub mod meter;
pub mod prompt;
pub mod render;
pub mod screen;
pub mod session;
pub mod style;
pub mod text;
pub use emptyhand_control::usercommands;
pub mod vtin;

pub use session::Interactive;

/// A line in the file $EMPTYHAND_TUI_TRACE names, when it is set: what the screen and the working thread did, for
/// finding where one waits on the other.
pub fn trace(what: &str) {
    static PATH: std::sync::OnceLock<Option<std::ffi::OsString>> = std::sync::OnceLock::new();
    if let Some(p) = PATH.get_or_init(|| std::env::var_os("EMPTYHAND_TUI_TRACE")) {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
            let _ = writeln!(
                f,
                "{:.3} {} {what}",
                emptyhand_core::agent::now(),
                std::thread::current().name().unwrap_or("?")
            );
        }
    }
}

use emptyhand_api::py;
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

/// How the session to open is chosen: `-c` (the latest here), `--resume ID` (or a picker with no ID), `--fork`.
pub struct Start {
    pub cont: bool,
    pub resume: Option<String>,
    pub fork: bool,
    pub first: Option<String>,
    pub overrides: Map<String, Value>,
}

/// The first time in a folder: whether the person trusts what is in it. None when they backed out.
fn ask_trust(screen: &mut screen::Screen, cwd: &Path) -> Option<bool> {
    let rows = vec![
        ("Yes, I trust this folder".to_string(), "its AGENTS.md and project skills are loaded".to_string()),
        ("No".to_string(), "its AGENTS.md and project skills are left out".to_string()),
    ];
    let subtitle = format!(
        "{}\nEither way, commands run with your permissions: Emptyhand has no sandbox. Use a container for code you do not trust.",
        emptyhand_session::project_key(cwd)
    );
    let pick = ask::select(
        screen,
        "Do you trust the files in this folder?",
        &rows,
        ask::SelectOpts { subtitle: &subtitle, ..Default::default() },
    )
    .row()?;
    let _ = emptyhand_session::set_trust(cwd, pick == 0);
    Some(pick == 0)
}

/// The session `-c` or `--resume` names; a picker for `--resume` without an ID. None starts a new one.
fn pick_session(
    screen: &mut screen::Screen,
    cwd: &Path,
    wanted: Option<&str>,
    latest: bool,
) -> Result<Option<PathBuf>, String> {
    if let Some(w) = wanted.filter(|w| !w.is_empty()) {
        return emptyhand_session::find(w).map(Some).ok_or_else(|| format!("No single session matches {w:?}."));
    }
    let found = emptyhand_session::for_cwd(cwd);
    if found.is_empty() {
        return Ok(None);
    }
    if latest {
        return Ok(Some(PathBuf::from(py::str_of(found[0].get("path")))));
    }
    let now = emptyhand_core::agent::now();
    let rows: Vec<(String, String)> = found
        .iter()
        .map(|s| {
            let title = py::str_or_empty(s.get("title"));
            let turns = s.get("turns").and_then(py::int_of).unwrap_or(0);
            (
                if title.is_empty() { "(no title)".into() } else { title },
                format!(
                    "{} · {turns} call{}",
                    text::ago(s.get("updated").and_then(py::float_of).unwrap_or(0.0), now),
                    if turns != 1 { "s" } else { "" }
                ),
            )
        })
        .collect();
    Ok(ask::select(
        screen,
        "Resume a session",
        &rows,
        ask::SelectOpts { subtitle: "Esc starts a new session", filterable: true, ..Default::default() },
    )
    .row()
    .map(|i| PathBuf::from(py::str_of(found[i].get("path")))))
}

/// Run the interactive session in `cwd`.
pub fn run(cwd: &Path, start: Start) -> i32 {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        eprintln!("The interactive session needs a terminal; use `emptyhand -p \"<task>\"` for scripts.");
        return 2;
    }
    let mut screen = match Interactive::open_screen() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("emptyhand: {e}");
            return 1;
        }
    };
    let leave = |mut screen: screen::Screen, why: &str| {
        screen.close(&[], why);
    };
    let mut d = None;
    if start.cont || start.resume.is_some() {
        match pick_session(&mut screen, cwd, start.resume.as_deref(), start.cont) {
            Ok(p) => d = p,
            Err(e) => {
                leave(screen, &e);
                return 2;
            }
        }
    }
    let resumed = d.is_some();
    let mut note = String::new();
    if let (Some(src), true) = (d.clone(), start.fork) {
        match emptyhand_session::fork(&src, None, None, None) {
            Ok(f) => {
                note = format!(
                    "Forked {} into {}.",
                    src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
                );
                d = Some(f);
            }
            Err(e) => {
                leave(screen, &format!("Could not fork the session: {e}"));
                return 2;
            }
        }
    }
    let mut overrides = start.overrides.clone();
    let d = match d {
        Some(d) => d,
        None => {
            if emptyhand_session::trust(cwd).is_none() && ask_trust(&mut screen, cwd).is_none() {
                leave(screen, "");
                return 0;
            }
            match emptyhand_session::create_with(cwd, true, &overrides, None, true, &[]) {
                Ok(d) => d,
                Err(e) => {
                    leave(screen, &e);
                    return 2;
                }
            }
        }
    };
    let mut bound = Vec::new();
    if resumed {
        // the transcript is in the session's provider format; model and effort apply to it without becoming defaults
        for k in ["provider", "api_base", "api_key_env"] {
            if overrides.shift_remove(k).is_some() {
                bound.push(format!("--{}", k.replace('_', "-")));
            }
        }
    }
    let mut app = match Interactive::new(screen, &d, cwd, start.first, start.overrides) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("emptyhand: {e}");
            return 1;
        }
    };
    if resumed {
        let mut a = app.host.core.agent();
        for (k, v) in &overrides {
            a.cfg.insert(k.clone(), v.clone());
        }
        drop(a);
        app.host.core.refresh_view();
        if !bound.is_empty() {
            app.notes.push(format!("Ignored for a resumed session: {}.", bound.join(", ")));
        }
    }
    if !note.is_empty() {
        app.notes.push(note);
    }
    app.run()
}
