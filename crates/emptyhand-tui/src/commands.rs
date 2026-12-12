//! The slash commands, rewind (Esc Esc) and undo: words to Emptyhand, not to the model. Each answers under itself.

use crate::ask::{Pick, SelectOpts};
use crate::render::{Body, plain_body, text_body};
use crate::session::{COMMAND_GROUPS, Interactive, Obj, cost_text, plan_text};
use crate::style;
use crate::text::{self, Line, St, fit, pad, width};
use emptyhand_api::py;
use emptyhand_session::snapshots::SnapshotError;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const DIFF_LINES: usize = 400;
const MCP_TIMEOUT_S: f64 = 30.0;

fn rows(items: &[(&str, &str)]) -> Vec<(String, String)> {
    items.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
}

fn opts(subtitle: &str) -> SelectOpts<'_> {
    SelectOpts { subtitle, ..Default::default() }
}

fn label_text(entry: &Value) -> String {
    let label = py::str_or_empty(entry.get("label"));
    if label.chars().count() >= 80 && !label.ends_with('…') { format!("{label}…") } else { label }
}

/// A grid of two columns: the first in `first`, the second in `second`.
fn grid(rows: Vec<(String, Body)>, first: St, gap: usize) -> Body {
    Arc::new(move |w: usize| {
        let key_w = rows.iter().map(|(k, _)| width(k)).max().unwrap_or(0);
        let mut out = Vec::new();
        for (k, body) in &rows {
            let lines = body(w.saturating_sub(key_w + gap).max(10));
            for (i, l) in lines.into_iter().enumerate() {
                let mut line = Line::styled(first, &pad(if i == 0 { k } else { "" }, key_w + gap));
                line.extend(l.spans);
                out.push(line);
            }
            if body(10).is_empty() {
                out.push(Line::styled(first, k));
            }
        }
        out
    })
}

impl Interactive {
    pub fn command(&mut self, text: &str) -> Option<&'static str> {
        let (cmd, arg) = text.split_once(' ').map_or((text, ""), |(c, a)| (c, a.trim()));
        let arg = arg.to_string();
        match cmd {
            "/quit" => return Some("quit"),
            "/undo" => self.undo(),
            "/help" => self.help(),
            "/model" => self.model(arg),
            "/effort" => self.effort(&arg),
            "/thinking" => {
                let modes = crate::render::THINKING;
                let mut arg = arg;
                let current = self.r().thinking.clone();
                if arg.is_empty() {
                    let about = |m: &str| match m {
                        "titles" => "not in the conversation (the default; -p prints one line per step)",
                        "full" => "each step's whole summary in the conversation",
                        _ => "nothing anywhere",
                    };
                    let rows: Vec<(String, String)> =
                        modes.iter().map(|m| (m.to_string(), about(m).to_string())).collect();
                    let initial = modes.iter().position(|m| *m == current).unwrap_or(0);
                    arg = match self
                        .select("Reasoning summaries", &rows, SelectOpts { initial, ..Default::default() })
                        .row()
                    {
                        Some(i) => modes[i].to_string(),
                        None => current.clone(),
                    };
                }
                if !modes.contains(&arg.as_str()) {
                    self.say(&format!("use one of: {}", modes.join(", ")), "err");
                    arg = current;
                }
                self.r().thinking = arg.clone();
                let _ = emptyhand_session::services::save_setting("show_thinking", json!(arg));
                self.say(&format!("Reasoning summaries: {arg} (the full text is always kept in the transcript)"), "");
            }
            "/theme" => self.theme(&arg),
            "/vim" => {
                let on = if arg == "on" || arg == "off" { arg == "on" } else { !self.prompt.vim };
                self.prompt.set_vim(on);
                let _ =
                    emptyhand_session::services::save_setting("editor_mode", json!(if on { "vim" } else { "emacs" }));
                self.say(if on { "Vim keys in the input: Esc for normal mode (Esc there stops the model), i to type again. /vim turns them off." }
                         else { "The usual keys in the input again." }, "dim");
            }
            "/mouse" => {
                let on = if arg == "on" || arg == "off" { arg == "on" } else { !self.screen.mouse };
                self.screen.set_mouse(on);
                let _ = emptyhand_session::services::save_setting("mouse", json!(on));
                self.say(if on { "Mouse on: the wheel scrolls the conversation and a drag copies (Shift-drag selects as the terminal does). /mouse turns it off." }
                         else { "Mouse off: select and copy as the terminal does; PgUp and PgDn scroll. /mouse turns it on." }, "dim");
            }
            "/fork" => self.fork(),
            "/status" => self.status(),
            "/context" => {
                let editor = std::env::var("VISUAL")
                    .ok()
                    .filter(|v| !v.is_empty())
                    .or_else(|| std::env::var("EDITOR").ok().filter(|v| !v.is_empty()))
                    .unwrap_or_else(|| "vi".into());
                let path = self.host.core.dir.join("transcript.json");
                let before = std::fs::read(&path).unwrap_or_default();
                let mut argv = crate::prompt::editor_command(&path.to_string_lossy(), "");
                argv.truncate(1);
                let _ = editor;
                argv.push(path.to_string_lossy().into_owned());
                self.screen.suspend();
                let ran = std::process::Command::new(&argv[0]).args(&argv[1..]).status();
                self.screen.resume();
                if ran.is_err() {
                    self.say(&format!("/context failed, could not start the editor {}", argv[0]), "err");
                } else if std::fs::read(&path).unwrap_or_default() == before {
                    self.say("The context is unchanged.", "dim");
                } else {
                    self.say(
                        "Your edits are sent with the next message (an invalid edit is reported and ignored).",
                        "dim",
                    );
                }
            }
            "/skills" => {
                let found = emptyhand_session::skills(&self.cwd, self.host.core.trusted());
                if found.is_empty() {
                    self.say("No skills: `emptyhand skills` says where they go.", "dim");
                } else {
                    let rows = found
                        .iter()
                        .map(|s| {
                            (
                                py::str_or_empty(s.get("name")),
                                plain_body(St::fg("dim"), &py::str_or_empty(s.get("description"))),
                            )
                        })
                        .collect();
                    self.r().info(grid(rows, St::fg("accent"), 2), "info");
                }
            }
            "/new" => {
                let mut overrides = self.overrides.clone();
                if let Some(v) = self.host.core.view().0.get("project_instructions") {
                    overrides.insert("project_instructions".into(), v.clone());
                }
                match emptyhand_session::create_with(&self.cwd, true, &overrides, None, true, &[]) {
                    Ok(d) => {
                        if let Err(e) = self.open(&d) {
                            self.say(&e, "err");
                            return None;
                        }
                        self.host.forget();
                        self.start_over();
                        self.say(
                            &format!(
                                "New session {}",
                                d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
                            ),
                            "dim",
                        );
                    }
                    Err(e) => self.say(&e, "err"),
                }
            }
            "/resume" => self.resume(),
            "/rename" => {
                if arg.is_empty() {
                    self.say("Usage: /rename <title>", "dim");
                } else {
                    match emptyhand_session::set_title(&self.host.core.dir, &arg) {
                        Ok(()) => self.say(&format!("Renamed: {arg}"), "dim"),
                        Err(e) => self.say(&e, "err"),
                    }
                }
            }
            "/export" => {
                let name = self.host.core.dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let target =
                    if arg.is_empty() { self.cwd.join(format!("emptyhand-{name}.html")) } else { expand_user(&arg) };
                let md = target
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"));
                let text = if md {
                    emptyhand_session::export::export_markdown(&self.host.core.dir, 40)
                } else {
                    emptyhand_session::export::export_html(&self.host.core.dir)
                };
                match std::fs::write(&target, text) {
                    Ok(()) => self.r().info(
                        text_body(vec![
                            (St::PLAIN, "Saved ".into()),
                            (St::fg("accent"), emptyhand_core::home::shown(&target)),
                        ]),
                        "info",
                    ),
                    Err(e) => self.say(&format!("/export failed, {e}: {}", target.display()), "err"),
                }
            }
            "/usage" => {
                let (_, m) = self.host.core.view();
                let int = |k: &str| m.get(k).and_then(py::int_of).unwrap_or(0);
                let cached = if int("input_tokens") > 0 {
                    format!(" ({:.0}% cached)", 100.0 * int("cached_tokens") as f64 / int("input_tokens") as f64)
                } else {
                    String::new()
                };
                let cost = cost_text(&m);
                let calls = int("model_calls");
                self.say(
                    &format!(
                        "This session: {calls} model call{} · in {}{cached} · out {}{}",
                        if calls != 1 { "s" } else { "" },
                        py::commas(int("input_tokens")),
                        py::commas(int("output_tokens")),
                        if cost.is_empty() { String::new() } else { format!(" · {cost}") }
                    ),
                    "",
                );
            }
            "/login" => {
                self.login();
            }
            "/logout" => self.logout(),
            "/mcp" => self.mcp(&arg),
            "/diff" => self.diff(&arg),
            "/copy" => self.copy(&arg),
            _ => {}
        }
        None
    }

    fn theme(&mut self, arg: &str) {
        let names = style::THEMES;
        let current =
            if names.contains(&self.theme_setting.as_str()) { self.theme_setting.clone() } else { "auto".into() };
        let mut arg = arg.to_string();
        if arg.is_empty() {
            let rows: Vec<(String, String)> = names
                .iter()
                .map(|n| {
                    let about = if *n == "auto" { "follow the terminal's background" } else { "" };
                    let tags: Vec<&str> = [if *n == current { "current" } else { "" }, about]
                        .into_iter()
                        .filter(|t| !t.is_empty())
                        .collect();
                    (n.to_string(), tags.join(" · "))
                })
                .collect();
            let initial = names.iter().position(|n| *n == current).unwrap_or(0);
            arg = self
                .select("Theme", &rows, SelectOpts { initial, ..Default::default() })
                .row()
                .map(|i| names[i].to_string())
                .unwrap_or_default();
        }
        if names.contains(&arg.as_str()) {
            self.theme_setting = arg.clone();
            if let Some(p) = style::named(&arg) {
                self.screen.set_palette(p);
            }
            self.screen.set_auto(arg == "auto");
            if arg == "auto" {
                self.screen.refresh_background();
            }
            let _ = emptyhand_session::services::save_setting("theme", json!(arg));
        } else if !arg.is_empty() {
            self.say(&format!("/theme takes one of: {}", names.join(", ")), "err");
        }
        self.say(
            &format!(
                "Theme: {}",
                if names.contains(&self.theme_setting.as_str()) { self.theme_setting.clone() } else { "auto".into() }
            ),
            "",
        );
    }

    /// The commands by what they are for, then the keys in as many columns as the width takes.
    pub fn help(&mut self) {
        let body: Body = Arc::new(|w: usize| {
            let name_w =
                COMMAND_GROUPS.iter().flat_map(|(_, g)| g.iter().map(|(n, _)| width(n))).max().unwrap_or(0) + 2;
            let mut out = Vec::new();
            for (n, (title, group)) in COMMAND_GROUPS.iter().enumerate() {
                if n > 0 {
                    out.push(Line::default());
                }
                out.push(Line::styled(St::PLAIN.bold(), title));
                for (name, about) in group.iter() {
                    let about_lines =
                        text::wrap(&vec![(St::fg("dim"), about.to_string())], w.saturating_sub(name_w + 2).max(10));
                    for (i, l) in about_lines.into_iter().enumerate() {
                        let mut line = Line::styled(
                            St::fg("accent"),
                            &pad(&if i == 0 { format!("  {name}") } else { String::new() }, name_w + 2),
                        );
                        line.extend(l.spans);
                        out.push(line);
                    }
                }
            }
            let mut keys: Vec<(&str, &str)> = crate::prompt::SHORTCUTS.to_vec();
            keys.push(("\\ enter", "new line"));
            keys.push(("?", "these keys"));
            let key_w = keys.iter().map(|(k, _)| width(k)).max().unwrap_or(0);
            let what_w = keys.iter().map(|(_, k)| width(k)).max().unwrap_or(0);
            let cols = ((w.saturating_sub(4) + 2) / (key_w + what_w + 4)).clamp(1, 3);
            let nrows = keys.len().div_ceil(cols);
            out.push(Line::default());
            out.push(Line::styled(St::PLAIN.bold(), "Keys"));
            for r in 0..nrows {
                let mut l = Line::raw("  ");
                for c in 0..cols {
                    if let Some((k, what)) = keys.get(c * nrows + r) {
                        l.push(St::fg("accent"), format!("{}  ", pad(k, key_w)));
                        l.push(St::fg("dim"), format!("{}  ", pad(what, what_w)));
                    }
                }
                l.trim_end();
                out.push(l);
            }
            out
        });
        self.r().info(body, "info");
    }

    fn credentials(&self) -> Vec<String> {
        let (cfg, _) = self.host.core.view();
        let env = py::str_or_empty(cfg.get("api_key_env"));
        let home = emptyhand_core::home::home();
        let saved = emptyhand_store::keys::names(&home);
        let mut names: Vec<String> = emptyhand_session::services::SERVICES
            .iter()
            .filter_map(|s| s.api_key_env.map(str::to_string))
            .chain(saved.iter().cloned())
            .collect();
        names.sort();
        names.dedup();
        let mut found: Vec<String> = emptyhand_session::auth::registered().iter().filter_map(|s| s.status()).collect();
        for name in names {
            let used = if name == env { " (in use)" } else { "" };
            if std::env::var_os(&name).is_some_and(|v| !v.is_empty()) {
                found.push(format!("{name} in the environment{used}"));
            } else if saved.contains(&name) {
                found.push(format!("{name} saved{used}"));
            }
        }
        found
    }

    fn status(&mut self) {
        let (cfg, m) = self.host.core.view();
        let int = |k: &str| m.get(k).and_then(py::int_of).unwrap_or(0);
        let window = cfg.get("context_window").and_then(py::int_of).filter(|w| *w > 0);
        let used = int("last_context_tokens");
        let cached = if int("input_tokens") > 0 {
            format!(" ({:.0}% cached)", 100.0 * int("cached_tokens") as f64 / int("input_tokens") as f64)
        } else {
            String::new()
        };
        let creds = self.credentials();
        let servers = emptyhand_control::mcp::servers(&emptyhand_session::load_settings()).len();
        let skills = emptyhand_session::skills(&self.cwd, self.host.core.trusted()).len();
        let cost = cost_text(&m);
        let provider = cfg
            .get("provider")
            .filter(|p| py::truthy(Some(p)))
            .map_or_else(|| "openai-responses".into(), |p| py::str_of(Some(p)));
        let rows: Vec<(String, Body)> = vec![
            (
                "Model".into(),
                plain_body(
                    St::PLAIN,
                    &format!(
                        "{} · {} · {provider}",
                        py::str_of(cfg.get("model")),
                        py::str_of(cfg.get("reasoning_effort"))
                    ),
                ),
            ),
            ("Account".into(), plain_body(St::PLAIN, &plan_text(&cfg))),
            (
                "Credentials".into(),
                if creds.is_empty() {
                    plain_body(St::fg("warn"), "none: /login")
                } else {
                    plain_body(St::PLAIN, &creds.join(" · "))
                },
            ),
            (
                "Context".into(),
                plain_body(
                    St::PLAIN,
                    &format!(
                        "{} tokens{}",
                        py::commas(used),
                        window
                            .map(|w| format!(" of {} ({:.0}%)", py::commas(w), 100.0 * used as f64 / w as f64))
                            .unwrap_or_default()
                    ),
                ),
            ),
            (
                "This session".into(),
                plain_body(
                    St::PLAIN,
                    &format!(
                        "model calls {} · tool calls {} · context edits {}",
                        int("model_calls"),
                        int("tool_calls"),
                        int("transcript_edits")
                    ),
                ),
            ),
            (
                "Tokens".into(),
                plain_body(
                    St::PLAIN,
                    &format!(
                        "in {}{cached} · out {}{}",
                        py::commas(int("input_tokens")),
                        py::commas(int("output_tokens")),
                        if cost.is_empty() { String::new() } else { format!(" · {cost}") }
                    ),
                ),
            ),
            (
                "Extras".into(),
                plain_body(
                    St::PLAIN,
                    &format!(
                        "{servers} MCP server{} (/mcp) · {skills} skill{} (/skills)",
                        if servers != 1 { "s" } else { "" },
                        if skills != 1 { "s" } else { "" }
                    ),
                ),
            ),
            ("Session".into(), plain_body(St::PLAIN, &emptyhand_core::home::shown(&self.host.core.dir))),
        ];
        self.r().info(grid(rows, St::fg("dim"), 3), "info");
    }

    /// The models to pick from: what the service lists at its /models (fetched once per API), else none.
    fn models(&mut self) -> Vec<String> {
        let (cfg, _) = self.host.core.view();
        let provider = py::str_or_empty(cfg.get("provider"));
        let base = py::str_or_empty(cfg.get("api_base"));
        let key = (provider.clone(), base.clone());
        if let Some(m) = self.model_cache.get(&key).filter(|m| !m.is_empty()) {
            return m.clone();
        }
        let base = if base.is_empty() {
            emptyhand_providers::get(Some(if provider.is_empty() { "openai-responses" } else { &provider }))
                .map(|p| p.api_base().to_string())
                .unwrap_or_default()
        } else {
            base
        };
        if base.is_empty() || provider == "anthropic" || provider == "mylodon" {
            return Vec::new();
        }
        let api_key = emptyhand_providers::api_key(cfg.get("api_key_env").and_then(Value::as_str));
        let got = crate::ask::wait(
            &mut self.screen,
            "Listing the models",
            move || {
                emptyhand_providers::compat::probe(&base, api_key.as_deref(), std::time::Duration::from_secs(10))
                    .map(|s| s.models.into_iter().map(|m| m.id).collect::<Vec<_>>())
                    .unwrap_or_default()
            },
            None,
        )
        .unwrap_or_default();
        self.model_cache.insert(key, got.clone());
        got
    }

    fn model(&mut self, arg: String) {
        let mut arg = arg;
        let current = py::str_of(self.host.core.view().0.get("model"));
        if arg.is_empty() {
            let models = self.models();
            if models.is_empty() {
                self.say("/model NAME switches to another model.", "dim");
            } else {
                let rows: Vec<(String, String)> = models
                    .iter()
                    .map(|m| (m.clone(), if *m == current { "current".into() } else { String::new() }))
                    .collect();
                let initial = models.iter().position(|m| *m == current).unwrap_or(0);
                let pick = self.select(
                    "Model",
                    &rows,
                    SelectOpts {
                        initial,
                        filterable: true,
                        typed: Some(("Use “{}”", "a name the service did not list")),
                        subtitle: "Used for this session and new ones · type a name the list does not have to use it",
                        ..Default::default()
                    },
                );
                arg = match pick {
                    Pick::Row(i) => models[i].clone(),
                    Pick::Typed(t) => t,
                    _ => String::new(),
                };
            }
        } else if arg != current {
            // a typo was taken as is, saved as the default for new sessions, and the next call failed
            let known = self.models();
            if !known.is_empty() && !known.contains(&arg) {
                let mut close: Vec<String> = Vec::new();
                let mut scored: Vec<(f64, &String)> =
                    known.iter().map(|k| (crate::session::ratio(&arg, k), k)).filter(|(r, _)| *r >= 0.4).collect();
                scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
                close.extend(scored.into_iter().take(3).map(|(_, k)| k.clone()));
                let mut rows: Vec<(String, String)> = close.iter().map(|m| (m.clone(), String::new())).collect();
                rows.push((format!("Use {arg} anyway"), "the service did not list it".into()));
                rows.push((format!("Keep {current}"), String::new()));
                let pick = self.select(
                    &format!("{arg} is not a model this service lists"),
                    &rows,
                    opts(if close.is_empty() { "" } else { "Did you mean one of these?" }),
                );
                arg = match pick.row() {
                    Some(i) if i < close.len() => close[i].clone(),
                    Some(i) if i == close.len() => arg,
                    _ => String::new(),
                };
            }
        }
        let gw = self.host.core.view().0.get("gateway").and_then(Value::as_object).cloned();
        if !arg.is_empty()
            && let Some(gw) = gw
        {
            let route = emptyhand_session::services::gateway_route(&arg, &gw);
            let to = py::str_or_empty(route.get("provider"));
            let now = self.host.core.agent().provider.name().to_string();
            if !to.is_empty() && to != now {
                let had = !self.host.core.agent().items.is_empty();
                let mut settings = route.clone();
                settings.remove("provider");
                let switched = self.host.core.agent().switch_api(&arg, &to, &settings);
                match switched {
                    Err(e) => {
                        self.say(&e, "err");
                        arg.clear();
                    }
                    Ok(()) => {
                        for (k, v) in &route {
                            self.set_session_config(k, v.clone());
                        }
                        if had {
                            self.say(&format!("Switched to the {} API; the transcript was converted and earlier reasoning left out.",
                                                  emptyhand_providers::format_name(&to)), "dim");
                        }
                    }
                }
            }
        }
        if !arg.is_empty() {
            let effort = self.host.core.view().0.get("reasoning_effort").cloned();
            self.set_config("model", json!(arg));
            let changes = emptyhand_session::model_changes(&self.host.core.view().0, &arg);
            for (k, v) in changes {
                self.set_session_config(&k, v);
            }
            let cfg = self.host.core.view().0;
            self.r().server = crate::session::host_of(cfg.get("api_base"));
            let offered = emptyhand_session::models::model_efforts(&cfg, None);
            if cfg.get("reasoning_effort") != effort.as_ref() && !offered.is_empty() {
                self.say(
                    &format!(
                        "Reasoning effort: {} → {} ({arg} takes {})",
                        effort_label(&effort.map(|e| py::str_of(Some(&e))).unwrap_or_default(), &offered),
                        effort_label(&py::str_of(cfg.get("reasoning_effort")), &offered),
                        efforts_text(&offered)
                    ),
                    "dim",
                );
            }
        }
        self.say(&format!("Model: {}", py::str_of(self.host.core.view().0.get("model"))), "");
    }

    fn effort(&mut self, arg: &str) {
        let cfg = self.host.core.view().0;
        let offered = emptyhand_session::models::model_efforts(&cfg, None);
        let model = py::str_of(cfg.get("model"));
        if offered.is_empty() {
            self.say(&format!("The reasoning effort of {model} cannot be set."), "dim");
            return;
        }
        let mut arg = arg.to_string();
        if arg == "off" || (arg == "on" && offered == ["none", "high"]) {
            arg = if arg == "off" { "none".into() } else { "high".into() };
        }
        if arg.is_empty() {
            let current = py::str_of(cfg.get("reasoning_effort"));
            let rows: Vec<(String, String)> = offered
                .iter()
                .map(|e| (effort_label(e, &offered), if *e == current { "current".into() } else { String::new() }))
                .collect();
            let initial = offered.iter().position(|e| *e == current).unwrap_or(0);
            arg = self
                .select("Reasoning effort", &rows, SelectOpts { initial, ..Default::default() })
                .row()
                .map(|i| offered[i].clone())
                .unwrap_or_default();
        }
        if offered.contains(&arg) {
            self.set_config("reasoning_effort", json!(arg));
        } else if !arg.is_empty() {
            self.say(&format!("{model} takes the effort {}", efforts_text(&offered)), "err");
        }
        self.say(
            &format!(
                "Reasoning effort: {}",
                effort_label(&py::str_of(self.host.core.view().0.get("reasoning_effort")), &offered)
            ),
            "",
        );
    }

    // ---- signing in and out ---------------------------------------------------------------------------------- //

    /// The ways to give Emptyhand something to sign its requests with. Returns whether this session has it after.
    pub fn login(&mut self) -> bool {
        let missing = emptyhand_session::credentials_problem(&self.host.core.view().0).is_some();
        let signins = emptyhand_session::auth::registered();
        let mut rows = rows(&[
            ("Paste an OpenAI API key", "kept sealed in the key store, never shown"),
            ("Paste an Anthropic API key", "for Claude models; kept the same way"),
            ("Another service: OpenRouter, DeepSeek, Gemini…", "paste its API key; or a gateway or local server"),
        ]);
        for s in &signins {
            rows.push((format!("Sign in with {}", s.name()), String::new()));
        }
        let subtitle = format!(
            "{}Pick how the model is reached; /login brings this list back.",
            if missing { "Nothing to sign requests with yet. " } else { "" }
        );
        let pick = self.select(
            if missing { "Set up Emptyhand" } else { "Sign in" },
            &rows,
            SelectOpts { subtitle: &subtitle, ..Default::default() },
        );
        match pick.row() {
            None => {}
            Some(0) => self.login_key("openai", false),
            Some(1) => self.login_key("anthropic", false),
            Some(2) => {
                let others: Vec<&emptyhand_session::services::Service> = emptyhand_session::services::SERVICES
                    .iter()
                    .filter(|s| {
                        !["openai", "anthropic"].contains(&s.name)
                            && (s.api_key_env.is_some() || s.name.starts_with("vertex"))
                    })
                    .collect();
                let mut rows: Vec<(String, String)> =
                    others.iter().map(|s| (s.label.to_string(), s.model.unwrap_or("").to_string())).collect();
                rows.push((
                    "A gateway or a local server".into(),
                    "LiteLLM, Ollama, vLLM, llama.cpp: how to set one up".into(),
                ));
                let got = self.select("Which service?", &rows, opts("Its API key (for Vertex AI, the project) is asked for next; a key is kept sealed in the key store."));
                match got.row() {
                    None => return !missing,
                    Some(i) if i < others.len() => {
                        if others[i].api_key_env.is_none() {
                            self.login_google(others[i].name);
                        } else {
                            self.login_key(others[i].name, true);
                        }
                        return self.adopt_credentials();
                    }
                    Some(_) => {
                        self.say(&format!("A gateway (LiteLLM, OpenRouter) or a local server (Ollama, vLLM, llama.cpp) is named in {}: \"api_base\" and \
                                           \"provider\", or \"gateway\" for one that serves several model families. `emptyhand login --key-env NAME` saves its key.",
                                          emptyhand_core::home::shown(&emptyhand_session::settings_path())), "");
                        return !missing;
                    }
                }
            }
            Some(i) => {
                if let Some(s) = signins.get(i - 3) {
                    match s.login() {
                        Ok(line) => self.say(&line, "ok"),
                        Err(e) => self.say(&format!("Sign-in failed: {e}"), "err"),
                    }
                }
            }
        }
        let ready = if pick.row().is_some() { self.adopt_credentials() } else { !missing };
        if missing && !ready {
            self.say("Nothing to sign requests with yet: /login brings the choices back.", "warn");
        }
        ready
    }

    /// What the service's address leaves open (a region, a resource, a project); None when the person stops.
    fn ask_places(&mut self, service: &str, label: &str) -> Option<Obj> {
        let mut places = Obj::new();
        for (place, offered) in emptyhand_session::services::service_places(service) {
            let hint = match place.as_str() {
                "region" => "Where its models are called, like us-east-1 or eu-west-1.",
                "resource" => "Your resource's name, as it appears in its endpoint address.",
                "project" => "Your Google Cloud project's ID, as `gcloud config get project` shows it.",
                _ => "",
            };
            let answer = crate::ask::ask(&mut self.screen, &format!("{label} {place}"), hint, &offered, false)?;
            let value = answer.trim().to_string();
            if let Some(problem) = emptyhand_session::services::place_problem(&place, &value) {
                self.say(&format!("{problem} Nothing was saved."), "dim");
                return None;
            }
            places.insert(place, json!(value));
        }
        Some(places)
    }

    fn login_google(&mut self, service: &str) {
        let Some(svc) = emptyhand_session::services::service(service) else { return };
        let Some(places) = self.ask_places(service, svc.label) else { return };
        let extra = match emptyhand_session::services::service_settings(service, &places, None) {
            Ok(e) => e,
            Err(e) => return self.say(&e, "err"),
        };
        match emptyhand_session::services::set_default_provider(svc.provider, &extra) {
            Ok(dropped) => {
                let gone = if dropped.is_empty() {
                    String::new()
                } else {
                    format!(" (removed the previous provider's {})", dropped.join(", "))
                };
                self.say(
                    &format!(
                        "New sessions use {} in the project {}{gone}.",
                        svc.label,
                        py::str_of(places.get("project"))
                    ),
                    "ok",
                );
            }
            Err(e) => self.say(&e, "err"),
        }
        if std::env::var_os("GOOGLE_OAUTH_ACCESS_TOKEN").is_none() {
            self.say(
                "Requests are signed with GOOGLE_OAUTH_ACCESS_TOKEN: set it from `gcloud auth print-access-token`.",
                "dim",
            );
        }
    }

    /// Ask for an API key without showing it and save it sealed: it goes from the masked field to the store and is
    /// never printed, logged or put in the input's history. `default`: the service was picked by name, so new sessions
    /// use it without a second question.
    fn login_key(&mut self, service: &str, default: bool) {
        let Some(svc) = emptyhand_session::services::service(service) else { return };
        let Some(name) = svc.api_key_env else { return };
        let Some(places) = self.ask_places(service, svc.label) else { return };
        let mut model = None;
        if svc.deployment {
            let m = crate::ask::ask(
                &mut self.screen,
                &format!("{} deployment name", svc.label),
                "The name the model was given when it was deployed.",
                svc.model.unwrap_or(""),
                false,
            )
            .unwrap_or_default();
            if m.trim().is_empty() {
                return;
            }
            model = Some(m.trim().to_string());
        }
        let home = emptyhand_core::home::home();
        let where_ = emptyhand_core::home::shown(&emptyhand_store::keys::path(&home));
        let Some(key) = crate::ask::secret(
            &mut self.screen,
            &format!("{} API key", svc.label),
            &format!(
                "Paste or type it; it is not shown. It is saved sealed in {where_}, which only your account can read."
            ),
        ) else {
            self.say("No key given; nothing was saved.", "dim");
            return;
        };
        let others = emptyhand_session::services::SERVICES
            .iter()
            .filter_map(|s| s.api_key_env)
            .any(|e| emptyhand_providers::api_key(Some(e)).is_some());
        if let Err(e) = emptyhand_store::keys::save(&home, name, &key) {
            self.say(&e.to_string(), "err");
            return;
        }
        drop(key);
        self.say(&format!("{} API key saved in {where_}.", svc.label), "ok");
        if std::env::var_os(name).is_some_and(|v| !v.is_empty()) {
            self.say(
                &format!("{name} is set in the environment and comes first; the saved key is used when it is not."),
                "dim",
            );
        }
        let extra = match emptyhand_session::services::service_settings(service, &places, model.as_deref()) {
            Ok(e) => e,
            Err(e) => return self.say(&e, "err"),
        };
        let settings = emptyhand_session::load_settings();
        let current = settings
            .get("provider")
            .filter(|p| py::truthy(Some(p)))
            .map_or_else(|| emptyhand_api::RESPONSES.to_string(), |p| py::str_of(Some(p)));
        let same = current == svc.provider
            && extra.iter().filter(|(k, _)| *k != "model").all(|(k, v)| settings.get(k) == Some(v));
        let make_default = if default || (!same && !others) {
            true
        } else if !same {
            let rows = vec![
                ("Yes".to_string(), format!("new sessions use {} and its models", svc.label)),
                (
                    "No".to_string(),
                    format!("keep the provider you have; `emptyhand --provider {}` uses this key", svc.provider),
                ),
            ];
            self.select(&format!("Use {} for new sessions?", svc.label), &rows, SelectOpts::default()) == Pick::Row(0)
        } else {
            false
        };
        if make_default {
            match emptyhand_session::services::set_default_provider(svc.provider, &extra) {
                Ok(dropped) => {
                    let gone = if dropped.is_empty() {
                        String::new()
                    } else {
                        format!(
                            " (removed the previous provider's {} from {})",
                            dropped.join(", "),
                            emptyhand_core::home::shown(&emptyhand_session::settings_path())
                        )
                    };
                    self.say(&format!("New sessions use {}{gone}.", svc.label), "dim");
                }
                Err(e) => self.say(&e, "err"),
            }
        }
    }

    /// After a sign-in: can this session use it? One that has said nothing yet and was made for another provider gives
    /// way to a session for the provider new sessions now use, in the same folder.
    fn adopt_credentials(&mut self) -> bool {
        if emptyhand_session::credentials_problem(&self.host.core.view().0).is_none() {
            return true;
        }
        if !self.host.core.agent().items.is_empty() || self.host.core.busy() {
            return false;
        }
        let before = self.host.core.dir.clone();
        let mut overrides = Obj::new();
        if let Some(v) = self.host.core.view().0.get("project_instructions") {
            overrides.insert("project_instructions".into(), v.clone());
        }
        let Ok(d) = emptyhand_session::create_with(&self.cwd, true, &overrides, None, true, &[]) else { return false };
        let cfg: Obj =
            std::fs::read(d.join("config.json")).ok().and_then(|r| serde_json::from_slice(&r).ok()).unwrap_or_default();
        let usable = emptyhand_session::credentials_problem(&cfg).is_none();
        let _ = std::fs::remove_dir_all(if usable { &before } else { &d });
        if usable {
            if self.open(&d).is_err() {
                return false;
            }
            self.say(
                &format!(
                    "This session now uses {} ({}).",
                    py::str_of(cfg.get("model")),
                    py::str_of(cfg.get("provider"))
                ),
                "dim",
            );
        }
        usable
    }

    fn logout(&mut self) {
        let home = emptyhand_core::home::home();
        let names = emptyhand_store::keys::names(&home);
        if names.is_empty() {
            self.say(
                &format!(
                    "Nothing to remove: no saved API key.{}",
                    if self.credentials().is_empty() {
                        ""
                    } else {
                        " A key in the environment is not Emptyhand's to remove."
                    }
                ),
                "dim",
            );
            return;
        }
        let label = |n: &str| {
            emptyhand_session::services::SERVICES
                .iter()
                .find(|s| s.api_key_env == Some(n))
                .map_or_else(|| format!("API key {n}"), |s| format!("{} API key", s.label))
        };
        let mut chosen: Vec<String> = names.clone();
        if names.len() > 1 {
            let mut rows: Vec<(String, String)> = names.iter().map(|n| (label(n), format!("saved as {n}"))).collect();
            rows.push(("All of them".into(), "every saved key".into()));
            match self
                .select(
                    "Remove which credential?",
                    &rows,
                    opts("It is removed from the key store; a key in the environment is not touched."),
                )
                .row()
            {
                None => return,
                Some(i) if i < names.len() => chosen = vec![names[i].clone()],
                Some(_) => {}
            }
        }
        for n in chosen {
            let _ = emptyhand_store::keys::remove(&home, &n);
            let env = std::env::var_os(&n).is_some_and(|v| !v.is_empty());
            self.say(
                &format!(
                    "Removed the saved {}.{}",
                    label(&n),
                    if env { format!(" {n} is still set in the environment and stays in use.") } else { String::new() }
                ),
                "",
            );
        }
        if emptyhand_session::credentials_problem(&self.host.core.view().0).is_some() {
            self.say("This session has nothing to sign requests with now: /login.", "warn");
        }
    }

    // ---- /mcp, /diff, /copy ---------------------------------------------------------------------------------- //

    fn mcp(&mut self, arg: &str) {
        let known = emptyhand_control::mcp::servers(&emptyhand_session::load_settings());
        if known.is_empty() {
            self.say("No MCP servers. Add one from a shell: `emptyhand mcp add NAME -- COMMAND [ARGS...]` or `emptyhand mcp add NAME --url URL`.", "dim");
            return;
        }
        let names: Vec<String> = known.keys().cloned().collect();
        let mut arg = arg.to_string();
        if !arg.is_empty() && !known.contains_key(&arg) {
            self.say(&format!("No MCP server is called '{arg}'; there are: {}.", names.join(", ")), "err");
            return;
        }
        if arg.is_empty() {
            let rows: Vec<(String, String)> =
                names.iter().map(|n| (n.clone(), emptyhand_control::mcp::describe(&known[n]))).collect();
            match self.select("MCP servers", &rows, opts("Enter asks a server for its tools. The model reaches them from bash (emptyhand mcp tools, emptyhand mcp call).")).row() {
                Some(i) => arg = names[i].clone(),
                None => return,
            }
        }
        let spec = known[&arg].clone();
        let (n2, s2) = (arg.clone(), spec.clone());
        let got = crate::ask::wait(
            &mut self.screen,
            &format!("Asking {arg} for its tools"),
            move || {
                emptyhand_control::mcp::open_client(&n2, &s2, MCP_TIMEOUT_S)
                    .and_then(|mut c| c.tools())
                    .map_err(|e| e.0)
            },
            None,
        );
        let Some(result) = got else { return };
        let tools = match result {
            Ok(t) => t,
            Err(e) => return self.say(&format!("{arg}: {e}"), "err"),
        };
        let n = tools.len();
        let desc = emptyhand_control::mcp::describe(&spec);
        let rows: Vec<(String, String)> = tools
            .iter()
            .map(|t| {
                (
                    py::str_or_empty(t.get("name")),
                    py::str_or_empty(t.get("description")).trim().lines().next().unwrap_or("").to_string(),
                )
            })
            .collect();
        self.r().info(
            Arc::new(move |w: usize| {
                let mut out = vec![Line::new(vec![
                    (St::PLAIN.bold(), arg.clone()),
                    (St::fg("dim"), format!(" · {desc} · {n} tool{}", if n != 1 { "s" } else { "" })),
                ])];
                let key_w = rows.iter().map(|(k, _)| width(k)).max().unwrap_or(0);
                for (k, d) in &rows {
                    out.push(Line::new(vec![
                        (St::fg("accent"), pad(k, key_w + 2)),
                        (St::fg("dim"), fit(d, w.saturating_sub(key_w + 2).max(10))),
                    ]));
                }
                out
            }),
            "info",
        );
    }

    fn diff(&mut self, arg: &str) {
        let snaps = Arc::clone(&self.host.core.snaps);
        if let Some(why) = snaps.disabled() {
            self.say(&why.replace("undo is off", "there are no file checkpoints"), "warn");
            return;
        }
        let entries = snaps.entries();
        if entries.is_empty() {
            self.say("Nothing to compare with yet: the files are recorded when you send a message.", "dim");
            return;
        }
        let every = arg == "all" || arg.starts_with("all ");
        let path = if every { arg[3..].trim().to_string() } else { arg.to_string() };
        let base = if every { &entries[0] } else { entries.last().expect("one") };
        let found = match snaps.diff(&py::str_or_empty(base.get("commit")), None, 10_000_000, &path, &[]) {
            Ok(f) => f,
            Err(e) => return self.say(&format!("Could not compare the files: {e}"), "err"),
        };
        let files: Vec<(String, String, String, String)> = found
            .get("files")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|f| {
                let count = |k: &str| if py::truthy(f.get("binary")) { "-".to_string() } else { py::str_of(f.get(k)) };
                (py::str_or_empty(f.get("status")), py::str_or_empty(f.get("path")), count("added"), count("deleted"))
            })
            .collect();
        let patch = py::str_or_empty(found.get("patch"));
        let which = if every && entries.len() > 1 { "your first message" } else { "your last message" };
        let mut since = format!("since {which}, “{}”", fit(&label_text(base), 50));
        if !every && entries.len() > 1 {
            since.push_str(" (/diff all: the whole session)");
        }
        if files.is_empty() {
            self.say(
                &format!(
                    "No file changes {since}{}",
                    if path.is_empty() { ".".to_string() } else { format!(" in {path}.") }
                ),
                "dim",
            );
            return;
        }
        self.r().info(Arc::new(move |w: usize| diff_view(&files, &patch, &since, w)), "info");
    }

    fn replies(&self) -> Vec<String> {
        emptyhand_session::export::timeline(&self.host.core.dir)
            .iter()
            .filter_map(|e| {
                let said = match e.get("kind").and_then(Value::as_str) {
                    Some("assistant") => py::str_or_empty(e.get("text")),
                    Some("finish") => py::str_or_empty(e.get("summary")),
                    _ => String::new(),
                };
                (!said.trim().is_empty()).then_some(said)
            })
            .collect()
    }

    fn copy(&mut self, arg: &str) {
        let replies = self.replies();
        let (what, rest) = arg.split_once(' ').unwrap_or((arg, ""));
        let code = what == "code";
        let nth = if code { rest.trim() } else { what };
        if !nth.is_empty() && !nth.chars().all(|c| c.is_ascii_digit()) {
            self.say("Use /copy, /copy N (the Nth reply from the end) or /copy code.", "err");
            return;
        }
        let n: usize = nth.parse().unwrap_or(1);
        if replies.is_empty() {
            self.say("No reply to copy yet.", "dim");
            return;
        }
        if n < 1 || n > replies.len() {
            let k = replies.len();
            self.say(
                &format!(
                    "There {} {k} repl{} to copy from.",
                    if k == 1 { "is" } else { "are" },
                    if k == 1 { "y" } else { "ies" }
                ),
                "dim",
            );
            return;
        }
        let mut text = replies[replies.len() - n].clone();
        let mut which = if n == 1 { "last reply".to_string() } else { format!("reply {n} from the end") };
        if code {
            let blocks = code_blocks(&text);
            if blocks.is_empty() {
                self.say(&format!("No code block in the model's {which}."), "dim");
                return;
            }
            let mut pick = 0;
            if blocks.len() > 1 {
                let rows: Vec<(String, String)> = blocks
                    .iter()
                    .map(|(lang, b)| {
                        (
                            fit(b.trim().lines().next().unwrap_or(""), 70),
                            format!(
                                "{} · {} lines",
                                if lang.is_empty() { "text" } else { lang },
                                b.matches('\n').count() + 1
                            ),
                        )
                    })
                    .collect();
                match self.select("Copy which code block?", &rows, opts(&format!("From the model's {which}"))).row() {
                    Some(i) => pick = i,
                    None => return,
                }
            }
            text = blocks[pick].1.clone();
            which = format!("code block from the {which}");
        }
        crate::screen::copy_to_clipboard(&text, &mut self.screen);
        self.say(
            &format!("Copied the model's {which} ({} characters).", py::commas(text.chars().count() as i64)),
            "ok",
        );
    }

    // ---- sessions -------------------------------------------------------------------------------------------- //

    fn fork(&mut self) {
        let items = self.host.core.agent().items.clone();
        if items.is_empty() {
            self.say("Nothing to fork yet: send a message first.", "dim");
            return;
        }
        let before = self.host.core.dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let messages = Value::Array(self.host.core.messages());
        match emptyhand_session::fork(&self.host.core.dir, Some(items), Some(messages), None) {
            Ok(d) => {
                if let Err(e) = self.open(&d) {
                    return self.say(&e, "err");
                }
                self.host.forget();
                self.start_over();
                let name = d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                self.say(&format!("Forked into {name}; the conversation goes on here. {before} is kept as it was: /resume or emptyhand --resume {before}."), "dim");
            }
            Err(e) => self.say(&e, "err"),
        }
    }

    fn resume(&mut self) {
        let mut everywhere = false;
        loop {
            let me = emptyhand_core::home::shown(&self.host.core.dir);
            let all = emptyhand_session::all_sessions();
            let found: Vec<Obj> = if everywhere { all.clone() } else { emptyhand_session::for_cwd(&self.cwd) }
                .into_iter()
                .filter(|s| py::str_of(s.get("path")) != me)
                .collect();
            if found.is_empty() && !everywhere && !all.iter().any(|s| py::str_of(s.get("path")) != me) {
                self.say("No earlier sessions.", "dim");
                return;
            }
            let keys = format!(
                "{} · ctrl+r rename · ctrl+d delete",
                if everywhere { "ctrl+a this folder" } else { "ctrl+a every folder" }
            );
            let rows = session_rows(&found, everywhere);
            let title = format!("Resume a session{}", if everywhere { " · every folder" } else { "" });
            let pick = self.select(
                &title,
                &rows,
                SelectOpts {
                    subtitle: if found.is_empty() { "None in this folder: ctrl+a shows every folder's." } else { "" },
                    filterable: true,
                    actions: &[('a', "all"), ('r', "rename"), ('d', "delete")],
                    keys: &keys,
                    ..Default::default()
                },
            );
            match pick {
                Pick::Cancel => return,
                Pick::Action("all", _) => everywhere = !everywhere,
                Pick::Action("rename", Some(at)) => {
                    let current = py::str_or_empty(found[at].get("title"));
                    if let Some(t) = crate::ask::ask(&mut self.screen, "Rename the session", "", &current, false) {
                        let _ = emptyhand_session::set_title(Path::new(&py::str_of(found[at].get("path"))), &t);
                    }
                }
                Pick::Action("delete", Some(at)) => {
                    let p = PathBuf::from(py::str_of(found[at].get("path")));
                    let title = fit(
                        &py::str_or_empty(found[at].get("title")).trim().to_string().chars().collect::<String>(),
                        50,
                    );
                    let title = if title.is_empty() {
                        p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
                    } else {
                        title
                    };
                    let trash = emptyhand_core::home::shown(&emptyhand_core::home::home().join("trash"));
                    let sure = self.select(
                        &format!("Delete “{title}”?"),
                        &[
                            ("No, keep it".into(), String::new()),
                            ("Yes, delete it".into(), format!("moved to {trash}, from where it can come back")),
                        ],
                        SelectOpts::default(),
                    );
                    if sure == Pick::Row(1)
                        && let Err(e) = emptyhand_session::trash(&p)
                    {
                        self.say(&format!("Not deleted: {e}"), "err");
                    }
                }
                Pick::Row(i) => {
                    let chosen = &found[i];
                    let dir = PathBuf::from(py::str_of(chosen.get("path")));
                    let wher = chosen.get("cwd").map(|c| PathBuf::from(py::str_of(Some(c)))).filter(|p| p.is_dir());
                    let moved = wher.as_ref().is_some_and(|w| *w != self.cwd);
                    if let Some(w) = wher.filter(|_| moved) {
                        self.cwd = w.clone();
                        self.prompt.files = crate::input::FileIndex::new(&w);
                        self.prompt.history.cwd = emptyhand_core::home::shown(&w);
                    }
                    if let Err(e) = self.open(&dir) {
                        return self.say(&e, "err");
                    }
                    self.host.forget();
                    self.start_over();
                    if moved {
                        self.say(
                            &format!(
                                "This session works in {}: commands and @ files are from there now.",
                                emptyhand_core::home::shown(&self.cwd)
                            ),
                            "dim",
                        );
                    }
                    return;
                }
                _ => {}
            }
        }
    }

    // ---- rewind (Esc Esc) and undo --------------------------------------------------------------------------- //

    /// Rewind to before one of your messages, with the conversation, the files or both; the message goes back into
    /// the input.
    pub fn rewind(&mut self) {
        let core = self.core();
        let shown: Vec<Obj> = emptyhand_session::export::timeline(&core.dir)
            .into_iter()
            .filter(|e| e.get("kind").and_then(Value::as_str) == Some("user") && !py::truthy(e.get("queued")))
            .collect();
        if shown.is_empty() {
            self.say("Nothing to rewind yet.", "dim");
            return;
        }
        let records = core.messages();
        let offset = shown.len() as isize - records.len() as isize;
        let firsts: Vec<String> = shown
            .iter()
            .map(|e| py::str_or_empty(e.get("text")).trim().lines().next().unwrap_or("").to_string())
            .collect();
        let now = emptyhand_core::agent::now();
        let record_at = |i: usize| -> Option<&Value> {
            let k = i as isize - offset;
            (k >= 0).then(|| records.get(k as usize)).flatten()
        };
        let rows: Vec<(String, String)> = firsts
            .iter()
            .enumerate()
            .map(|(i, f)| {
                (
                    f.clone(),
                    record_at(i)
                        .and_then(|r| r.get("time"))
                        .and_then(py::float_of)
                        .map(|t| text::ago(t, now))
                        .unwrap_or_default(),
                )
            })
            .collect();
        let Some(pick) = self
            .select(
                "Rewind",
                &rows,
                SelectOpts {
                    initial: rows.len() - 1,
                    filterable: true,
                    subtitle: "Go back to before one of your messages: the conversation, the files, or both",
                    ..Default::default()
                },
            )
            .row()
        else {
            return;
        };
        let record = record_at(pick).cloned();
        let text = py::str_or_empty(shown[pick].get("text"));
        let nth = firsts[..pick].iter().filter(|f| **f == firsts[pick]).count();
        let cut = self.cut_point(record.as_ref(), &text, nth);
        let commit = record.as_ref().map(|r| py::str_or_empty(r.get("commit"))).filter(|c| !c.is_empty());
        let changes = match &commit {
            Some(c) if core.snaps.disabled().is_none() => core.snaps.changes_since(c).unwrap_or_default(),
            _ => Vec::new(),
        };
        let files = format!("{} file{}", changes.len(), if changes.len() != 1 { "s" } else { "" });
        let mut options: Vec<(String, String)> = Vec::new();
        if !changes.is_empty() && cut.is_some() {
            options
                .push(("Restore code and conversation".into(), format!("{files} and everything from this message on")));
        }
        if cut.is_some() {
            options.push(("Restore conversation".into(), "keep the files as they are".into()));
        }
        if !changes.is_empty() {
            options.push(("Restore code".into(), format!("{files}; keep the conversation")));
        }
        if options.is_empty() {
            self.say("Nothing to restore: the files have not changed since, and a context edit took this message out of the transcript.", "dim");
            return;
        }
        options.push(("Never mind".into(), String::new()));
        let Some(choice) = self
            .select(&format!("Rewind to before “{}”", fit(&firsts[pick], 50)), &options, SelectOpts::default())
            .row()
        else {
            return;
        };
        let what = options[choice].0.clone();
        if what == "Never mind" {
            return;
        }
        let mut listing = changes.iter().take(20).map(|(_, p)| p.clone()).collect::<Vec<_>>().join(", ");
        if changes.len() > 20 {
            listing.push_str(&format!(" and {} more", changes.len() - 20));
        }
        if what.contains("code")
            && let Some(c) = &commit
        {
            let r = match core.snaps.restore_to(c, false, false) {
                Err(SnapshotError::Conflict(paths)) => {
                    if !self.overwrite_ok(&SnapshotError::Conflict(paths)) {
                        return;
                    }
                    core.snaps.restore_to(c, false, true)
                }
                r => r,
            };
            if let Err(e) = r {
                self.say(&format!("The files could not be restored: {e}"), "err");
                return;
            }
        }
        if what.contains("conversation")
            && let Some(cut) = cut
        {
            {
                let mut a = core.agent();
                a.items.truncate(cut);
                a.save_transcript(true);
                a.journal("rewind", json!({"users": pick}));
                a.save_meta();
                if !what.contains("code") && !changes.is_empty() {
                    a.notes.push(format!("[harness] the user rewound the conversation to before one of their messages; the files kept the changes made after it: {listing}."));
                }
            }
            let keep = (pick as isize - offset).max(0) as usize;
            core.save_messages(&records[..keep.min(records.len())]);
            if cut == 0 {
                core.fresh.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            *core.shared.estimate.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            self.prefill = text.clone();
            self.redraw_conversation(false);
        } else if what.contains("code") {
            core.agent().notes.push(format!(
                "[harness] the user put the files back as they were before their message “{}”: {listing}.",
                firsts[pick].chars().take(80).collect::<String>()
            ));
        }
        let said = match what.as_str() {
            "Restore code and conversation" => format!("the conversation and {files}"),
            "Restore conversation" => "the conversation; the files stay as they are".into(),
            _ => format!("{files}; the conversation stays"),
        };
        self.say(&format!("Rewound to before “{}”: {said}.", fit(&firsts[pick], 60)), "ok");
    }

    /// Where the transcript goes back to: before the message's item (and notes sent with it); None when the message is
    /// no longer in the transcript (a context edit took it out).
    fn cut_point(&self, record: Option<&Value>, text: &str, nth: usize) -> Option<usize> {
        let snippet: String = text.trim().chars().take(200).collect();
        let items = self.host.core.agent().items.clone();
        let found: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(_, it)| !snippet.is_empty() && user_item_text(it).contains(&snippet))
            .map(|(i, _)| i)
            .collect();
        if let Some(r) = record {
            let at = r.get("items").and_then(py::int_of).unwrap_or(0) as usize;
            if found.iter().any(|i| at <= *i && *i <= at + 2) {
                return Some(at);
            }
        }
        if found.is_empty() { None } else { Some(found[nth.min(found.len() - 1)]) }
    }

    fn overwrite_ok(&mut self, e: &SnapshotError) -> bool {
        self.say(&e.to_string(), "warn");
        // No first: Enter by habit must not overwrite the person's own work
        self.select(
            "Overwrite those changes too?",
            &[
                ("No, keep my changes".into(), "nothing is restored".into()),
                ("Yes, overwrite them".into(), "/undo right after puts them back".into()),
            ],
            SelectOpts::default(),
        ) == Pick::Row(1)
    }

    /// After a forced rewind: offer the person's overwritten changes back. True when that was the undo.
    fn put_back(&mut self) -> bool {
        let snaps = Arc::clone(&self.host.core.snaps);
        let (before, paths) =
            snaps.overwritten.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take().unwrap_or_default();
        let mut listing = paths.iter().take(20).cloned().collect::<Vec<_>>().join(", ");
        if paths.len() > 20 {
            listing.push_str(&format!(" and {} more", paths.len() - 20));
        }
        if paths.is_empty()
            || self.select(
                &format!("Put back your changes to {} that the rewind replaced?", fit(&listing, 60)),
                &[
                    ("No, undo the last turn instead".into(), String::new()),
                    ("Yes, put them back".into(), String::new()),
                ],
                SelectOpts::default(),
            ) != Pick::Row(1)
        {
            return false;
        }
        match snaps.restore_paths(&before, &paths) {
            Err(e) => self.say(&format!("The files could not be restored: {e}"), "err"),
            Ok(done) => {
                if !done.is_empty() {
                    let files = done.iter().take(20).map(|(_, p)| p.clone()).collect::<Vec<_>>().join(", ");
                    self.host
                        .core
                        .agent()
                        .notes
                        .push(format!("[harness] the user put back their own changes to these files: {files}."));
                }
                self.say(&format!("Put back {} file{}.", done.len(), if done.len() != 1 { "s" } else { "" }), "dim");
            }
        }
        true
    }

    pub fn undo(&mut self) {
        let snaps = Arc::clone(&self.host.core.snaps);
        if let Some(why) = snaps.disabled() {
            self.say(&why, "warn");
            return;
        }
        if snaps.overwritten.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_some() && self.put_back() {
            return;
        }
        let entries = snaps.entries();
        let Some(last) = entries.last().cloned() else {
            self.say("Nothing to undo in this session.", "dim");
            return;
        };
        let changes = snaps.changes_since(&py::str_or_empty(last.get("commit"))).unwrap_or_default();
        if changes.is_empty() {
            snaps.save(&entries[..entries.len() - 1]);
            self.say(
                &format!("No file changes since before “{}”. /undo again to go further back.", label_text(&last)),
                "dim",
            );
            return;
        }
        let mut lines = vec![Line::raw(&format!("Restore the files to how they were before “{}”:", label_text(&last)))];
        for (status, path) in changes.iter().take(30) {
            let name = match status.as_str() {
                "A" => "remove (added)",
                "M" => "restore",
                "D" => "restore (deleted)",
                s => s,
            };
            lines.push(Line::new(vec![(St::fg("dim"), format!("  {}", pad(name, 18))), (St::PLAIN, path.clone())]));
        }
        if changes.len() > 30 {
            lines.push(Line::styled(St::fg("dim"), &format!("  … {} more", changes.len() - 30)));
        }
        self.r().info(Arc::new(move |_| lines.clone()), "info");
        // No first: Enter by habit must not put files back
        if self.select(
            "Undo these changes?",
            &[("No, keep them".into(), String::new()), ("Yes, restore these files".into(), String::new())],
            SelectOpts::default(),
        ) != Pick::Row(1)
        {
            self.say("Kept.", "dim");
            return;
        }
        let r = match snaps.undo(false, false) {
            Err(SnapshotError::Conflict(p)) => {
                if !self.overwrite_ok(&SnapshotError::Conflict(p)) {
                    return;
                }
                snaps.undo(false, true)
            }
            r => r,
        };
        let done = match r {
            Ok(x) => x.map(|(_, d)| d).unwrap_or_default(),
            Err(e) => return self.say(&format!("The files could not be restored: {e}"), "err"),
        };
        let mut files = done.iter().take(20).map(|(_, p)| p.clone()).collect::<Vec<_>>().join(", ");
        if done.len() > 20 {
            files.push_str(&format!(" and {} more", done.len() - 20));
        }
        self.host.core.agent().notes.push(format!("[harness] the user undid the file changes made since their message “{}”; these files are back to their earlier state: {files}.",
                                                  py::str_or_empty(last.get("label"))));
        self.say(
            &format!(
                "Undone: {} file{} restored. The model will be told with your next message.",
                done.len(),
                if done.len() != 1 { "s" } else { "" }
            ),
            "ok",
        );
    }
}

fn expand_user(p: &str) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/")
        && let Some(h) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
    {
        return PathBuf::from(h).join(rest);
    }
    PathBuf::from(p)
}

fn effort_label(effort: &str, offered: &[String]) -> String {
    if offered == ["none", "high"] {
        return if effort == "none" { "off".into() } else { "on".into() };
    }
    effort.to_string()
}

fn efforts_text(offered: &[String]) -> String {
    let labels: Vec<String> = offered.iter().map(|e| effort_label(e, offered)).collect();
    labels.join(", ")
}

/// The text of a message the person sent (any provider's format); "" for other items.
pub fn user_item_text(item: &Value) -> String {
    if item.get("role").and_then(Value::as_str) != Some("user") {
        return String::new();
    }
    match item.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(blocks)) => {
            blocks.iter().map(|b| py::str_or_empty(b.get("text"))).collect::<Vec<_>>().join(" ")
        }
        _ => String::new(),
    }
}

/// The fenced code blocks of a reply, as (language, code).
pub fn code_blocks(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let t = lines[i];
        let indent = t.len() - t.trim_start_matches(' ').len();
        let s = t.trim_start_matches(' ');
        if indent <= 3 && (s.starts_with("```") || s.starts_with("~~~")) {
            let fence = &s[..3];
            let lang = s[3..].trim().to_string();
            let mut j = i + 1;
            let mut body = Vec::new();
            while j < lines.len() {
                let u = lines[j];
                let ui = u.len() - u.trim_start_matches(' ').len();
                if ui <= 3 && u.trim_start_matches(' ').trim_end() == fence {
                    break;
                }
                body.push(u);
                j += 1;
            }
            if j < lines.len() {
                out.push((lang, body.join("\n")));
            }
            i = j + 1;
            continue;
        }
        i += 1;
    }
    out
}

fn session_rows(found: &[Obj], folders: bool) -> Vec<(String, String)> {
    let now = emptyhand_core::agent::now();
    found
        .iter()
        .map(|s| {
            let m = s.get("meta").and_then(Value::as_object).cloned().unwrap_or_default();
            let cost_v = m.get("cost_usd").and_then(py::float_of).unwrap_or(0.0);
            let cost = if m.get("cost_known") != Some(&json!(false)) && cost_v >= 0.01 {
                format!(" · ${cost_v:.2}")
            } else {
                String::new()
            };
            let turns = s.get("turns").and_then(py::int_of).unwrap_or(0);
            let calls = format!("{turns} call{}", if turns != 1 { "s" } else { "" });
            let title = py::str_or_empty(s.get("title"));
            let title = if title.is_empty() { "(no title)".to_string() } else { title };
            let updated = s.get("updated").and_then(py::float_of).unwrap_or(0.0);
            if folders {
                let wher = emptyhand_core::home::shown(Path::new(&py::str_of(s.get("cwd"))));
                let wher = if wher.chars().count() <= 40 {
                    wher
                } else {
                    format!(
                        "…{}",
                        wher.chars().rev().take(39).collect::<Vec<_>>().into_iter().rev().collect::<String>()
                    )
                };
                (fit(&title, 44), format!("{wher} · {} · {calls}{cost}", text::ago(updated, now)))
            } else {
                (title, format!("{} · {calls}{cost}", text::ago(updated, now)))
            }
        })
        .collect()
}

/// The answer to /diff: a line of totals, a row per file, then the diff with added and removed lines shaded.
fn diff_view(files: &[(String, String, String, String)], patch: &str, since: &str, cols: usize) -> Vec<Line> {
    let count = |xs: Vec<&String>| xs.iter().filter_map(|x| x.parse::<i64>().ok()).sum::<i64>();
    let mut out = vec![Line::new(vec![
        (St::fg("dim"), format!("{} file{} changed {since} · ", files.len(), if files.len() != 1 { "s" } else { "" })),
        (St::fg("ok"), format!("+{}", count(files.iter().map(|f| &f.2).collect()))),
        (St::PLAIN, " ".into()),
        (St::fg("err"), format!("−{}", count(files.iter().map(|f| &f.3).collect()))),
    ])];
    let name_w = files.iter().map(|f| width(&f.1)).max().unwrap_or(0).min(cols.saturating_sub(22).max(20));
    for (status, name, added, removed) in files {
        let colour = match status.as_str() {
            "A" => St::fg("ok"),
            "D" => St::fg("err"),
            _ => St::fg("warn"),
        };
        let binary = !added.chars().all(|c| c.is_ascii_digit());
        out.push(Line::new(vec![
            (colour, format!("{status}  ")),
            (St::PLAIN, pad(&fit(name, name_w), name_w + 2)),
            (
                St::fg("ok"),
                if binary {
                    "binary".into()
                } else if added != "0" {
                    format!("+{added}")
                } else {
                    String::new()
                },
            ),
            (St::fg("err"), if binary || removed == "0" { String::new() } else { format!("  −{removed}") }),
        ]));
    }
    let lines: Vec<&str> = patch.lines().collect();
    let mut shown = 0;
    for line in &lines {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            out.push(Line::default());
            out.push(Line::styled(St::PLAIN.bold(), rest.split(" b/").last().unwrap_or(rest)));
            continue;
        }
        if ["index ", "--- ", "+++ ", "new file mode", "deleted file mode", "old mode", "new mode", "similarity index"]
            .iter()
            .any(|p| line.starts_with(p))
        {
            continue;
        }
        shown += 1;
        if shown > DIFF_LINES {
            let left = lines.iter().filter(|r| r.starts_with(['+', '-', ' ', '@'])).count() as i64 - DIFF_LINES as i64;
            out.push(Line::styled(
                St::fg("dim"),
                &format!("… about {} more lines · /diff PATH shows one file or folder", left.max(1)),
            ));
            break;
        }
        let cut = fit(&text::expand_tabs(line, 4), cols.max(20));
        if line.starts_with("@@") {
            out.push(Line::styled(St::fg("accent"), &cut));
        } else if line.starts_with('+') || line.starts_with('-') {
            let (sign_st, body_st) = if line.starts_with('+') {
                (St::fg("add").on("add_bg"), St::PLAIN.on("add_bg"))
            } else {
                (St::fg("del").on("del_bg"), St::PLAIN.on("del_bg"))
            };
            let mut l = Line::styled(sign_st, &cut[..1]);
            l.push(body_st, cut[1..].to_string());
            l.pad_to(cols, body_st);
            out.push(l);
        } else {
            out.push(Line::styled(
                if line.starts_with('\\') || line.starts_with("Binary") { St::fg("dim") } else { St::PLAIN },
                &cut,
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_blocks_are_found_with_their_language() {
        let t = "text\n```rust\nfn x() {}\n```\nmore\n~~~\nplain\n~~~\n";
        assert_eq!(
            code_blocks(t),
            vec![("rust".to_string(), "fn x() {}".to_string()), (String::new(), "plain".to_string())]
        );
    }
}
