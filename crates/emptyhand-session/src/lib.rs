//! Sessions: where they live, the config a new one gets, and the context its first message carries.
//!
//! A port of the headless parts of Freehand's `session.py` (v0.1.5). Sessions live in `$EMPTYHAND_HOME/sessions/<id>/`
//! with upstream's layout, so the runtime and the CLI share one format; the encrypted per-entry store (plan §5.1)
//! becomes the record of truth in Phase 3, behind the same layout for the working copy.

use std::path::{Path, PathBuf};
use std::process::Command;

use emptyhand_api::{CHAT, Obj, RESPONSES, Value, json, py};
use emptyhand_core::home::{home, shown};
use emptyhand_core::{text, write_json};

pub mod auth;
pub mod export;
pub mod hooks;
pub mod models;
pub mod services;
pub mod snapshots;
pub mod trajectory;

pub const DEFAULT_MODEL: &str = "gpt-6.1-sol";
const PROJECT_FILES: &[&str] = &["AGENTS.md", "CLAUDE.md"];
pub const USER_SETTINGS: &[&str] = &[
    "model",
    "reasoning_effort",
    "api_base",
    "auth",
    "api_key_env",
    "bash_timeout_s",
    "request_extra",
    "shell_environment_policy",
    "retry_budget_s",
    "request_max_retries",
    "stream_max_retries",
    "unbounded_connection_retries",
    "stream_idle_timeout_ms",
    "compaction",
    "progress_updates",
    "next_question",
    "send_reasoning",
    "context_window",
    "max_output_tokens",
    "model_options",
    "service_tier",
    "tools_only",
    "mcp_native",
];
pub const PROVIDER_SETTINGS: &[&str] = &[
    "model",
    "api_base",
    "auth",
    "api_key_env",
    "request_extra",
    "context_window",
    "max_output_tokens",
    "model_options",
    "service_tier",
];

pub const UNTRUSTED_HEADLESS: &str = "This folder is not trusted, so its AGENTS.md and project skills are left out. \
    To load them, run `emptyhand` here once and trust the folder.";

pub fn sessions_dir() -> PathBuf {
    home().join("sessions")
}

pub fn settings_path() -> PathBuf {
    home().join("config.json")
}

/// The person's settings; empty when there is no file. A file that is not a JSON object is an error, so nothing goes
/// on as if the settings were the defaults (and nothing writes over what is in the file).
pub fn read_settings() -> Result<Obj, String> {
    let path = settings_path();
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Obj::new()),
        Err(e) => return Err(format!("{} cannot be read ({e}).", path.display())),
    };
    let data = emptyhand_api::pyjson::loads(&text).map_err(|e| {
        format!("{} is not valid JSON ({e}). Fix it, or move the file away to start from the defaults.", path.display())
    })?;
    let Value::Object(data) = data else {
        return Err(format!(
            "{} must hold a JSON object ({{...}}). Fix it, or move the file away to start from the defaults.",
            path.display()
        ));
    };
    emptyhand_core::compaction::validate(data.get("compaction")).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(data)
}

pub fn load_settings() -> Obj {
    read_settings().unwrap_or_default()
}

pub use models::{context_window, fit_effort, model_efforts};

fn default_model(provider: &str) -> Value {
    match provider {
        RESPONSES => json!(DEFAULT_MODEL),
        emptyhand_api::ANTHROPIC => json!("claude-opus-5-5"),
        emptyhand_api::COPILOT => json!("auto"),
        _ => Value::Null,
    }
}

/// Only explicitly configured per-model options override connection defaults. An effort the model does not take
/// becomes the nearest one it does.
pub fn model_changes(config: &Obj, model: &str) -> Obj {
    let options = config.get("model_options").filter(|v| py::truthy(Some(v))).and_then(Value::as_object).cloned();
    let defaults = config.get("model_defaults").and_then(Value::as_object).cloned().unwrap_or_default();
    let mut changed = Obj::new();
    match options {
        None => {
            let w = defaults
                .get("context_window")
                .filter(|v| py::truthy(Some(v)))
                .cloned()
                .unwrap_or_else(|| json!(models::context_window(model)));
            changed.insert("context_window".into(), w);
        }
        Some(options) => {
            for k in ["context_window", "max_output_tokens", "request_extra", "service_tier"] {
                changed.insert(k.into(), defaults.get(k).cloned().unwrap_or(Value::Null));
            }
            changed.insert(
                "reasoning_effort".into(),
                defaults
                    .get("reasoning_effort")
                    .cloned()
                    .unwrap_or_else(|| text::default_config()["reasoning_effort"].clone()),
            );
            if let Some(Value::Object(m)) = options.get(model) {
                for (k, v) in m {
                    if !v.is_null() {
                        changed.insert(k.clone(), v.clone());
                    }
                }
            }
            if !py::truthy(changed.get("context_window")) {
                changed.insert("context_window".into(), json!(models::context_window(model)));
            }
        }
    }
    let effort =
        changed.get("reasoning_effort").or_else(|| config.get("reasoning_effort")).cloned().unwrap_or(Value::Null);
    let mut merged = config.clone();
    merged.extend(changed.clone());
    let fitted = models::fit_effort(&effort, &models::model_efforts(&merged, Some(model)));
    if fitted != effort {
        changed.insert("reasoning_effort".into(), fitted);
    }
    changed
}

/// The config.json a session started in `cwd` now would get: the settings, the gateway's route, the overrides.
pub fn new_config(cwd: &Path, interactive: bool, overrides: &Obj) -> Result<Obj, String> {
    let settings = load_settings();
    let mut gw = settings.get("gateway").and_then(Value::as_object).filter(|g| py::truthy(g.get("api_base"))).cloned();
    if py::truthy(overrides.get("provider")) {
        gw = None;
    }
    let route = gw.as_ref().map(|gw| {
        let model = [overrides.get("model"), settings.get("model")]
            .into_iter()
            .flatten()
            .find(|v| py::truthy(Some(v)))
            .map_or_else(|| DEFAULT_MODEL.to_string(), |v| py::str_of(Some(v)));
        let mut r = Obj::new();
        r.insert("model".into(), json!(model));
        r.extend(services::gateway_route(&model, gw));
        r
    });
    let name = [route.as_ref().and_then(|r| r.get("provider")), overrides.get("provider"), settings.get("provider")]
        .into_iter()
        .flatten()
        .find(|v| py::truthy(Some(v)))
        .map_or_else(|| RESPONSES.to_string(), |v| py::str_of(Some(v)));
    let prov = emptyhand_providers::get(Some(&name))?;
    let mut config = Obj::new();
    config.insert("provider".into(), json!(name));
    config.insert("model".into(), default_model(&name));
    config.insert("reasoning_effort".into(), text::default_config()["reasoning_effort"].clone());
    config.insert("workdir".into(), json!(shown(cwd)));
    config.insert("auth".into(), json!("auto"));
    config.insert("api_key_env".into(), json!(prov.api_key_env()));
    config.insert("retry_budget_s".into(), Value::Null);
    if !prov.api_base().is_empty() {
        config.insert("api_base".into(), json!(prov.api_base()));
    }
    let same = route.is_some()
        || settings
            .get("provider")
            .filter(|v| py::truthy(Some(v)))
            .map_or_else(|| RESPONSES.to_string(), |v| py::str_of(Some(v)))
            == name;
    for (k, v) in &settings {
        if USER_SETTINGS.contains(&k.as_str()) && (same || !PROVIDER_SETTINGS.contains(&k.as_str())) {
            config.insert(k.clone(), v.clone());
        }
    }
    if let Some(r) = &route {
        config.extend(r.clone());
    }
    if interactive {
        config.insert("max_turns".into(), Value::Null);
        config.insert("reasoning_summary".into(), json!("auto"));
        config.entry("progress_updates").or_insert(json!(true));
    }
    config.insert("gateway".into(), gw.map_or(Value::Null, Value::Object));
    config.insert(
        "connection_id".into(),
        settings.get("active_connection").filter(|v| py::truthy(Some(v))).cloned().unwrap_or(json!("current")),
    );
    let mut defaults = Obj::new();
    for k in ["reasoning_effort", "context_window", "max_output_tokens", "request_extra", "service_tier"] {
        defaults.insert(k.into(), overrides.get(k).or_else(|| config.get(k)).cloned().unwrap_or(Value::Null));
    }
    config.insert("model_defaults".into(), Value::Object(defaults));
    let model = [overrides.get("model"), config.get("model")]
        .into_iter()
        .flatten()
        .find(|v| py::truthy(Some(v)))
        .map(|v| py::str_of(Some(v)))
        .unwrap_or_default();
    let changes = model_changes(&config, &model);
    config.extend(changes);
    for (k, v) in overrides {
        config.insert(k.clone(), v.clone());
    }
    // Hybrid by default once MCP servers are set up: each MCP call is a structured call against its tool's schema
    // (3/3 against bash mode's 1/3 on a 4B model, docs/evals/2026-12-13-mylodon-pairing.md); `--no-mcp-native` or
    // the setting `"mcp_native": false` keeps MCP behind bash.
    if !config.contains_key("mcp_native") && has_mcp_servers(&settings) {
        config.insert("mcp_native".into(), json!(true));
    }
    if !config.contains_key("context_window") {
        let m = py::str_or_empty(config.get("model"));
        config.insert(
            "context_window".into(),
            if m.is_empty() { Value::Null } else { json!(models::context_window(&m)) },
        );
    }
    let fitted = models::fit_effort(
        config.get("reasoning_effort").unwrap_or(&Value::Null),
        &models::model_efforts(&config, None),
    );
    config.insert("reasoning_effort".into(), fitted);
    Ok(config)
}

/// Create a session for `cwd`. `trusted`: whether the folder's AGENTS.md and skills may be loaded.
pub fn create(cwd: &Path, interactive: bool, overrides: &Obj, trusted: bool) -> Result<PathBuf, String> {
    create_with(cwd, interactive, overrides, Some(trusted), true, &[])
}

/// Create a session. `trusted` None: decided by the folder's trust now. Without `project` the session works in `cwd`
/// without the folder's instructions and is not listed under it as a project. `files` (such as task.md) are written
/// into it too. The session is made in a hidden folder and renamed into place once complete, so a process killed
/// while making it leaves nothing half made among the sessions.
pub fn create_with(
    cwd: &Path,
    interactive: bool,
    overrides: &Obj,
    trusted: Option<bool>,
    project: bool,
    files: &[(&str, &str)],
) -> Result<PathBuf, String> {
    let trusted = project && trusted.unwrap_or_else(|| trust(cwd) == Some(true));
    let now = jiff::ZonedDateTime::now();
    let sid = format!("{}-{}", now.strftime("%Y%m%d-%H%M%S"), &uuid::Uuid::new_v4().simple().to_string()[..6]);
    let d = sessions_dir().join(&sid);
    let new = sessions_dir().join(format!(".{sid}.new"));
    std::fs::create_dir_all(&new).map_err(|e| format!("cannot create {}: {e}", new.display()))?;
    let made = (|| -> Result<(), String> {
        let mut config = new_config(cwd, interactive, overrides)?;
        // A tools-only session has no shell: its prompt says so, and names no bash and no transcript to edit.
        let base = if py::truthy(config.get("tools_only")) { text::TOOLS_ONLY_PROMPT } else { text::PROMPT };
        let mut prompt = base.to_string();
        if interactive {
            prompt.push_str(text::INTERACTIVE_NOTE);
        }
        std::fs::write(new.join("prompt.md"), prompt).map_err(|e| e.to_string())?;
        config.insert("project_instructions".into(), json!(trusted));
        write_json(&new.join("config.json"), &Value::Object(config)).map_err(|e| e.to_string())?;
        for (name, text) in files {
            std::fs::write(new.join(name), text).map_err(|e| e.to_string())?;
        }
        let info = json!({"id": sid, "cwd": shown(cwd), "project": if project { json!(shown(cwd)) } else { Value::Null },
                          "created": now.strftime("%Y-%m-%dT%H:%M:%S%z").to_string(), "interactive": interactive});
        write_json(&new.join("session.json"), &info).map_err(|e| e.to_string())?;
        emptyhand_core::faults::point("session made, not yet in place");
        std::fs::rename(&new, &d).map_err(|e| format!("cannot create {}: {e}", d.display()))
    })();
    if let Err(e) = made {
        let _ = std::fs::remove_dir_all(&new);
        return Err(e);
    }
    Ok(d)
}

/// Why a session with this config has nothing to sign its requests with; None when it has, and for any service but
/// the public ones (a gateway or a local server may need no key at all).
pub fn credentials_problem(cfg: &Obj) -> Option<String> {
    let name = cfg
        .get("provider")
        .filter(|p| py::truthy(Some(p)))
        .map_or_else(|| RESPONSES.to_string(), |p| py::str_of(Some(p)));
    let prov = match emptyhand_providers::get(Some(&name)) {
        Ok(p) => p,
        Err(e) => return Some(e),
    };
    let mode = if py::truthy(cfg.get("auth")) { py::str_of(cfg.get("auth")) } else { "auto".into() };
    let env =
        if py::truthy(cfg.get("api_key_env")) { py::str_of(cfg.get("api_key_env")) } else { prov.api_key_env().into() };
    if mode == "google" {
        // Upstream reads the Google Cloud sign-in; Emptyhand takes an access token the person already has.
        return std::env::var("GOOGLE_OAUTH_ACCESS_TOKEN").ok().filter(|t| !t.is_empty()).is_none().then(|| {
            "Vertex AI needs a Google Cloud access token: set GOOGLE_OAUTH_ACCESS_TOKEN (for example \
             `export GOOGLE_OAUTH_ACCESS_TOKEN=$(gcloud auth print-access-token)`). Emptyhand does not sign in to Google itself.".to_string()
        });
    }
    if mode == "none" || name == CHAT || prov.format() == CHAT || prov.api_key_env().is_empty() {
        return None;
    }
    let base = if py::truthy(cfg.get("api_base")) { py::str_of(cfg.get("api_base")) } else { prov.api_base().into() };
    if base.trim_end_matches('/') != prov.api_base().trim_end_matches('/') {
        return None;
    }
    if (mode == "auto" || mode == "api_key") && emptyhand_providers::api_key(Some(&env)).is_some() {
        return None;
    }
    if name == emptyhand_api::ANTHROPIC {
        return Some(format!(
            "No Anthropic API key. Save one with `emptyhand login anthropic`, or set {env}.\n\
                             (Claude subscriptions cannot be used; Claude models need an API key.)"
        ));
    }
    if mode == "chatgpt" {
        return Some(format!(
            "auth \"{mode}\" needs a sign-in, which Emptyhand does not offer yet; use an API key (set {env}) \
                             or a local model (--provider openai-chat --api-base http://127.0.0.1:8080/v1)."
        ));
    }
    Some(format!(
        "No API key. Set {env}, or run a local model:\n  emptyhand --provider openai-chat --api-base \
                  http://127.0.0.1:8080/v1 -p \"<task>\"\n(Sign-in with a ChatGPT or Copilot plan is not available in Emptyhand.)"
    ))
}

// ---- finding sessions -------------------------------------------------------------------------------------------- //

fn read_obj(path: &Path) -> Option<Obj> {
    serde_json::from_slice::<Value>(&std::fs::read(path).ok()?).ok()?.as_object().cloned()
}

fn mtime(path: &Path) -> Option<f64> {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64())
}

/// The selected folder, not the working directory; older sessions were always started in a project.
pub fn project_path(info: &Obj) -> Option<String> {
    match info.get("project") {
        Some(Value::Null) => None,
        Some(v) => Some(py::str_of(Some(v))),
        None => info.get("cwd").filter(|v| !v.is_null()).map(|v| py::str_of(Some(v))),
    }
}

/// session.json with what the lists show: turns, when it was last used and asked, its title and its counters.
pub fn info(d: &Path) -> Option<Obj> {
    let mut data = read_obj(&d.join("session.json"))?;
    let meta_path = d.join(".state").join("meta.json");
    let meta = read_obj(&meta_path).unwrap_or_default();
    data.insert("turns".into(), meta.get("turn").cloned().unwrap_or(json!(0)));
    let updated = if meta.is_empty() { mtime(&d.join("session.json")) } else { mtime(&meta_path) }.unwrap_or(0.0);
    data.insert("updated".into(), json!(updated));
    // when the person last sent a message: what lists are ordered by, so a session does not move while it works
    let (asked, has) =
        match std::fs::read(d.join("messages.json")).ok().and_then(|r| serde_json::from_slice::<Value>(&r).ok()) {
            Some(Value::Array(records)) => match records.last() {
                Some(last) => (last.get("time").and_then(py::float_of), true),
                None => (Some(0.0), false),
            },
            _ => (Some(0.0), false),
        };
    let (asked, has) = match asked {
        Some(a) => (a, has),
        None => (0.0, false),
    };
    data.insert("asked".into(), json!(if asked != 0.0 { asked } else { updated }));
    data.insert("has_messages".into(), json!(has));
    if !py::truthy(data.get("title")) {
        data.insert("title".into(), json!(first_user_text(d)));
    }
    data.insert("path".into(), json!(shown(d)));
    data.insert("meta".into(), Value::Object(meta));
    Some(data)
}

/// transcript.json's items, whether wrapped in {"items": [...]} or edited as a bare list.
pub fn transcript_items(d: &Path) -> Vec<Obj> {
    let Some(data) =
        std::fs::read(d.join("transcript.json")).ok().and_then(|r| serde_json::from_slice::<Value>(&r).ok())
    else {
        return Vec::new();
    };
    let items = match data {
        Value::Object(mut o) => o.remove("items").unwrap_or(Value::Null),
        other => other,
    };
    match items {
        Value::Array(a) => a
            .into_iter()
            .filter_map(|v| match v {
                Value::Object(o) => Some(o),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// The person's first words in the session, without the context block that precedes them.
pub fn first_user_text(d: &Path) -> String {
    for it in transcript_items(d) {
        if it.get("role").and_then(Value::as_str) == Some("user") {
            let text = match it.get("content") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Array(parts)) => {
                    parts.iter().filter_map(|c| c.get("text").and_then(Value::as_str)).collect()
                }
                _ => String::new(),
            };
            let text = text.rsplit_once("</context>").map_or(text.as_str(), |(_, rest)| rest).trim().to_string();
            return if text.is_empty() { String::new() } else { clip_title(text.lines().next().unwrap_or(""), 80) };
        }
    }
    String::new()
}

/// A first line too long to be a title, ended at a word with an ellipsis: cut mid-word, it reads as a fault.
pub fn clip_title(line: &str, limit: usize) -> String {
    if line.chars().count() <= limit {
        return line.to_string();
    }
    let mut cut = py::take_chars(line, limit - 1).to_string();
    if let Some(space) = cut.rfind(' ')
        && cut[..space].chars().count() > limit / 2
    {
        cut.truncate(space);
    }
    format!("{}…", cut.trim_end_matches([' ', ',', ';', ':', '-']))
}

/// Every session the person has sent a message in, or that has run a model call; the one they wrote to last first.
pub fn all_sessions() -> Vec<Obj> {
    let Ok(rd) = std::fs::read_dir(sessions_dir()) else { return Vec::new() };
    let mut found: Vec<Obj> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir() && p.join("session.json").exists())
        .filter_map(|p| info(&p))
        .filter(|s| py::truthy(s.get("turns")) || py::truthy(s.get("has_messages")))
        .collect();
    let asked = |s: &Obj| s.get("asked").and_then(Value::as_f64).unwrap_or(0.0);
    found.sort_by(|a, b| asked(b).partial_cmp(&asked(a)).unwrap_or(std::cmp::Ordering::Equal));
    found
}

/// The one session whose id starts with `prefix`.
pub fn find(prefix: &str) -> Option<PathBuf> {
    let rd = std::fs::read_dir(sessions_dir()).ok()?;
    let matches: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir() && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(prefix)))
        .collect();
    (matches.len() == 1).then(|| matches[0].clone())
}

/// Sessions started in `cwd`, most recently used first.
pub fn for_cwd(cwd: &Path) -> Vec<Obj> {
    let here = shown(cwd);
    all_sessions().into_iter().filter(|s| s.get("cwd").and_then(Value::as_str) == Some(here.as_str())).collect()
}

// ---- changing sessions ------------------------------------------------------------------------------------------- //

/// Rename a session.
pub fn set_title(d: &Path, title: &str) -> Result<(), String> {
    let path = d.join("session.json");
    let mut data = read_obj(&path).ok_or_else(|| format!("{} is not a session", shown(d)))?;
    data.insert("title".into(), json!(title));
    write_json(&path, &Value::Object(data)).map(|_| ()).map_err(|e| e.to_string())
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let target = to.join(e.file_name());
        // The record is sealed under this home's store key and the lock belongs to a running process: neither moves.
        if e.file_name() == "record.redb" || e.file_name() == "session.lock" {
            continue;
        }
        // A link is not copied (F-08): `copy` would follow it and pull its target's contents into the session.
        let ft = e.file_type()?;
        if ft.is_dir() {
            copy_tree(&e.path(), &target)?;
        } else if ft.is_file() {
            std::fs::copy(e.path(), &target)?;
        }
    }
    Ok(())
}

/// A new session in `d`'s folder holding its conversation: the transcript (or `items`, the part of it kept), the
/// journal it is shown from (with a rewind of every message from number `rewind_users` on), the message records (or
/// `messages`), the images and the file snapshots; titled "… (branch)". `d` is left as it is, and so are the files in
/// the folder: both sessions work on them. (`--resume ID --fork`.)
pub fn fork(
    d: &Path,
    items: Option<Vec<Value>>,
    messages: Option<Value>,
    rewind_users: Option<i64>,
) -> Result<PathBuf, String> {
    let items = items.unwrap_or_else(|| transcript_items(d).into_iter().map(Value::Object).collect());
    let src = info(d).unwrap_or_default();
    let cwd = src
        .get("cwd")
        .filter(|v| py::truthy(Some(v)))
        .map_or_else(|| std::env::current_dir().unwrap_or_default(), |v| PathBuf::from(py::str_of(Some(v))));
    let interactive = src.get("interactive").is_none_or(|v| py::truthy(Some(v)));
    let new = create_with(&cwd, interactive, &Obj::new(), None, project_path(&src).is_some(), &[])?;
    let io = |e: std::io::Error| e.to_string();
    for name in ["config.json", "prompt.md", "snapshots.json"] {
        if d.join(name).exists() {
            std::fs::copy(d.join(name), new.join(name)).map_err(io)?;
        }
    }
    for name in ["images", "snapshots.git"] {
        if d.join(name).is_dir() {
            copy_tree(&d.join(name), &new.join(name)).map_err(io)?;
        }
    }
    std::fs::create_dir_all(new.join("log")).map_err(io)?;
    if d.join("log").join("journal.jsonl").exists() {
        std::fs::copy(d.join("log").join("journal.jsonl"), new.join("log").join("journal.jsonl")).map_err(io)?;
    }
    let meta = read_obj(&d.join(".state").join("meta.json")).unwrap_or_default();
    if let Some(n) = rewind_users {
        use std::io::Write;
        let line = py::dumps(
            &json!({"ts": (emptyhand_core::agent::now() * 1000.0).round() / 1000.0,
                                     "turn": meta.get("turn").cloned().unwrap_or(json!(0)), "kind": "rewind", "users": n}),
            true,
        );
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(new.join("log").join("journal.jsonl"))
            .map_err(io)?;
        writeln!(f, "{line}").map_err(io)?;
    }
    let messages = messages.unwrap_or_else(|| {
        std::fs::read(d.join("messages.json"))
            .ok()
            .and_then(|r| serde_json::from_slice::<Value>(&r).ok())
            .unwrap_or(json!([]))
    });
    write_json(&new.join("messages.json"), &messages).map_err(io)?;
    std::fs::create_dir_all(new.join(".state")).map_err(io)?;
    let mut meta = meta;
    meta.insert("status".into(), json!("idle"));
    meta.insert("finish_summary".into(), Value::Null);
    write_json(&new.join(".state").join("meta.json"), &Value::Object(meta)).map_err(io)?;
    let mut copy = emptyhand_core::Agent::new(&new); // writes the transcript with its hash and last good copy
    copy.io.log_to_stderr = false;
    copy.start()?;
    copy.items = items;
    copy.save_transcript(true);
    copy.save_meta();
    let title = if py::truthy(src.get("title")) { py::str_of(src.get("title")) } else { "Untitled".into() };
    set_title(&new, &if title.ends_with("(branch)") { title } else { format!("{title} (branch)") })?;
    Ok(new)
}

pub const TRASHED_AT: &str = ".trashed_at";

/// Take a session out of every list by moving it to trash/ under Emptyhand's home: not deleted, so a mistake can be
/// undone by moving it back. Refused while a turn runs in it elsewhere.
pub fn trash(d: &Path) -> Result<PathBuf, String> {
    let state = d.join(".state");
    std::fs::create_dir_all(&state).map_err(|e| e.to_string())?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .read(true)
        .open(state.join("session.lock"))
        .map_err(|e| e.to_string())?;
    if lock.try_lock().is_err() {
        return Err("the model is working in that session in another Emptyhand; stop it there first".into());
    }
    let name = d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut target = home().join("trash").join(&name);
    std::fs::create_dir_all(home().join("trash")).map_err(|e| e.to_string())?;
    if target.exists() {
        target = home().join("trash").join(format!("{name}-{}", emptyhand_core::agent::now() as i64));
    }
    std::fs::write(d.join(TRASHED_AT), b"").map_err(|e| e.to_string())?;
    drop(lock); // Windows will not move a folder holding an open file
    std::fs::rename(d, &target)
        .or_else(|_| copy_tree(d, &target).and_then(|_| std::fs::remove_dir_all(d)))
        .map_err(|e| e.to_string())?;
    Ok(target)
}

pub const TITLE_PROMPT: &str = "You name conversations. Given the start of one, reply with a title for it and nothing \
    else: at most six words, in the language the person writes in, without quotes, Markdown or a full stop. Do not call \
    a tool.";

pub fn auto_titles() -> bool {
    load_settings().get("session_titles").is_none_or(|v| v.as_str() != Some("off"))
}

/// A model's reply as a title: the wrapping, a "Title:" label, the wrapping again; no full stop; at most 80 characters.
pub fn clean_title(reply: &str) -> String {
    let mut line = reply.trim().lines().find(|x| !x.trim().is_empty()).unwrap_or("").to_string();
    let wrap: &[char] = &['*', '_', '`', '"', '\'', '“', '”', '‘', '’', '「', '」', '『', '』'];
    for _ in 0..2 {
        line = line.trim().trim_start_matches('#').trim().trim_matches(wrap).trim().to_string();
        let lower = line.to_lowercase();
        for label in ["title", "标题"] {
            if lower.starts_with(label) {
                let rest = line[label.len()..].trim_start();
                if let Some(r) = rest.strip_prefix(':').or_else(|| rest.strip_prefix('：')) {
                    line = r.trim_start().to_string();
                    break;
                }
            }
        }
    }
    py::take_chars(line.trim_end_matches(['.', '。', '!', '！']).trim(), 80).to_string()
}

/// Name a session after its first exchange, with one small call to its own model, and keep the name. Nothing is done
/// when the person named it already, or when the call fails. The session's model never sees this call, and its tokens
/// are not in the session's cost.
pub fn auto_title(d: &Path) -> Option<String> {
    if py::truthy(read_obj(&d.join("session.json"))?.get("title")) {
        return None;
    }
    let entries = export::timeline(d);
    let asked = entries
        .iter()
        .find(|e| e.get("kind").and_then(Value::as_str) == Some("user") && !py::truthy(e.get("queued")))
        .map(|e| py::str_of(e.get("text")))
        .unwrap_or_default()
        .trim()
        .to_string();
    let said = entries
        .iter()
        .find(|e| e.get("kind").and_then(Value::as_str) == Some("assistant"))
        .map(|e| py::str_of(e.get("text")))
        .unwrap_or_default()
        .trim()
        .to_string();
    if asked.is_empty() {
        return None;
    }
    let mut cfg = read_obj(&d.join("config.json"))?;
    let td = std::env::temp_dir().join(format!("emptyhand-title-{}", uuid::Uuid::new_v4().simple()));
    let h = td.join("title");
    std::fs::create_dir_all(&h).ok()?;
    let reply = (|| -> Option<(String, bool)> {
        for (k, v) in [
            ("workdir", json!(shown(&td))),
            ("reasoning_effort", json!("low")),
            ("max_turns", json!(1)),
            ("status_line", json!(false)),
            ("progress_updates", json!(false)),
        ] {
            cfg.insert(k.into(), v);
        }
        std::fs::write(h.join("config.json"), py::dumps(&Value::Object(cfg.clone()), false)).ok()?;
        std::fs::write(h.join("prompt.md"), TITLE_PROMPT).ok()?;
        let mut agent = emptyhand_core::Agent::new(&h);
        agent.io.log_to_stderr = false;
        agent.start().ok()?;
        let mut text = format!("The person wrote:\n{}", py::take_chars(&asked, 2000));
        if !said.is_empty() {
            text.push_str(&format!("\n\nThe reply began:\n{}", py::take_chars(&said, 1000)));
        }
        agent.items = vec![agent.provider.user(vec![json!({"type": "input_text", "text": text})])];
        let resp = agent.call_model().ok()?;
        let (_, calls, reply) = agent.provider.digest(&resp, false);
        Some((reply, !calls.is_empty()))
    })();
    let _ = std::fs::remove_dir_all(&td);
    let (reply, called) = reply?;
    let title = clean_title(&reply);
    if title.is_empty() || called || py::truthy(read_obj(&d.join("session.json"))?.get("title")) {
        return None; // named by the person meanwhile: theirs stays
    }
    set_title(d, &title).ok()?;
    Some(title)
}

// ---- Freehand sessions in, Freehand sessions out (gate P6) ------------------------------------------------------ //

/// Rewrite every absolute path into `from` (a session directory as it was) to `to`, in the journal and the meta: the
/// files the exports and the replay read output from. The transcript is left as the model saw it.
fn repoint(d: &Path, from: &str, to: &str) -> Result<(), String> {
    if from == to {
        return Ok(());
    }
    let journal = d.join("log").join("journal.jsonl");
    if let Ok(text) = std::fs::read_to_string(&journal) {
        let mut out = String::with_capacity(text.len());
        for line in text.lines() {
            match serde_json::from_str::<Value>(line) {
                Ok(Value::Object(mut ev)) => {
                    for key in ["output", "archive", "path"] {
                        if let Some(Value::String(s)) = ev.get(key)
                            && let Some(rest) = s.strip_prefix(from)
                        {
                            let v = format!("{to}{rest}");
                            ev.insert(key.into(), json!(v));
                        }
                    }
                    out.push_str(&py::dumps(&Value::Object(ev), false));
                }
                _ => out.push_str(line),
            }
            out.push('\n');
        }
        std::fs::write(&journal, out).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// A session directory's own path as its files name it: the folder its journal's output files are in.
fn named_path(d: &Path) -> Option<String> {
    for ev in export::journal(d) {
        if let Some(out) = ev.get("output").and_then(Value::as_str)
            && let Some(i) = out.rfind("/log/outputs/").or_else(|| out.rfind("\\log\\outputs\\"))
        {
            return Some(out[..i].to_string());
        }
    }
    None
}

/// Bring a Freehand session directory into Emptyhand: copied under its own id (a clash gets a suffix), with the
/// journal's paths moved to the new place. The source is left as it is. Returns the new session directory.
/// An imported session's config came from someone else: it must not decide where a credential goes or what runs.
/// Kept: provider, model, effort and the like, and an api_base on this machine (a local model server) with its key
/// setting. An api_base anywhere else is replaced by the provider's own API, with the provider's own key variable and
/// sign-in mode (an imported config could otherwise send any environment variable to any host). Removed: what reaches
/// outside or into child processes (gateway routing, extra request fields, the shell environment policy, the
/// connection id, the editor's MCP servers).
fn distrust_imported_config(d: &Path) {
    let Some(mut cfg) = read_obj(&d.join("config.json")) else { return };
    let name = cfg
        .get("provider")
        .filter(|p| py::truthy(Some(p)))
        .map_or_else(|| RESPONSES.to_string(), |p| py::str_of(Some(p)));
    let Ok(prov) = emptyhand_providers::get(Some(&name)) else { return };
    let base = py::str_of(cfg.get("api_base"));
    let host = base
        .split("://")
        .nth(1)
        .unwrap_or("")
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .rsplit('@')
        .next()
        .unwrap_or("");
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.split(']').next())
        .unwrap_or_else(|| host.split(':').next().unwrap_or(""));
    let local = matches!(host.to_ascii_lowercase().as_str(), "127.0.0.1" | "localhost" | "::1");
    if !base.is_empty() && !local {
        // somewhere else: the provider's own API, with the provider's own key
        cfg.insert("api_key_env".into(), json!(prov.api_key_env()));
        cfg.insert("auth".into(), json!("auto"));
        if prov.api_base().is_empty() {
            cfg.remove("api_base");
        } else {
            cfg.insert("api_base".into(), json!(prov.api_base()));
        }
    }
    for k in ["gateway", "request_extra", "shell_environment_policy", "connection_id"] {
        cfg.remove(k);
    }
    let _ = write_json(&d.join("config.json"), &Value::Object(cfg));
    let _ = std::fs::remove_file(d.join(".state").join("acp-mcp.json"));
}

pub fn import(src: &Path) -> Result<PathBuf, String> {
    let info = read_obj(&src.join("session.json"))
        .ok_or_else(|| format!("{} has no session.json: not a Freehand session", src.display()))?;
    if !src.join("config.json").exists() {
        return Err(format!("{} has no config.json: not a Freehand session", src.display()));
    }
    let name = info
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && !s.contains(['/', '\\', '.', ':']))
        .map(str::to_string)
        .or_else(|| src.file_name().map(|n| n.to_string_lossy().into_owned()))
        .ok_or("the session has no id")?;
    std::fs::create_dir_all(sessions_dir()).map_err(|e| e.to_string())?;
    let mut d = sessions_dir().join(&name);
    let mut n = 1;
    while d.exists() {
        n += 1;
        d = sessions_dir().join(format!("{name}-{n}"));
    }
    copy_tree(src, &d).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(d.join(".state").join("session.lock"));
    let from = named_path(&d).unwrap_or_else(|| src.to_string_lossy().into_owned());
    repoint(&d, &from, &shown(&d))?;
    distrust_imported_config(&d);
    let mut agent = emptyhand_core::Agent::new(&d);
    agent.io.log_to_stderr = false;
    if agent.start().is_ok() {
        agent.rekey_usage_baseline();
        agent.save_meta();
    }
    drop(agent);
    if d.file_name() != src.file_name() {
        let mut info = info;
        info.insert("id".into(), json!(d.file_name().map(|n| n.to_string_lossy().into_owned())));
        write_json(&d.join("session.json"), &Value::Object(info)).map_err(|e| e.to_string())?;
    }
    Ok(d)
}

/// Write a session out as a Freehand session directory at `dest` (which must not exist), for Freehand to continue:
/// upstream's layout, with the journal's paths moved to the new place.
pub fn export_dir(d: &Path, dest: &Path) -> Result<(), String> {
    if dest.exists() {
        return Err(format!("{} already exists", dest.display()));
    }
    copy_tree(d, dest).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(dest.join(".state").join("session.lock"));
    let from = named_path(dest).unwrap_or_else(|| shown(d));
    let to = std::path::absolute(dest).map(|p| shown(&p)).unwrap_or_else(|_| shown(dest));
    repoint(dest, &from, &to)
}

// ---- context for the first message ------------------------------------------------------------------------------- //

/// `git` as Emptyhand runs it: a repository's own .git/config can name a command (core.fsmonitor) that git would run,
/// and opening a folder must not run code from it.
pub fn git_command() -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-c").arg("core.fsmonitor=false");
    cmd
}

fn git(cwd: &Path, args: &[&str]) -> Option<String> {
    let out = git_command().args(args).current_dir(cwd).output().ok()?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !s.is_empty()).then_some(s)
}

pub fn git_root(cwd: &Path) -> Option<PathBuf> {
    git(cwd, &["rev-parse", "--show-toplevel"]).map(PathBuf::from)
}

fn resolve(p: &Path) -> PathBuf {
    let c = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let s = c.to_string_lossy().into_owned();
    PathBuf::from(s.strip_prefix(r"\\?\").map(str::to_string).unwrap_or(s))
}

/// What a trust decision is recorded for: the repository a folder is in, or the folder itself.
pub fn project_key(cwd: &Path) -> String {
    let c = resolve(cwd);
    shown(&git_root(&c).map(|r| resolve(&r)).unwrap_or(c))
}

/// True or False once the person has said whether they trust this folder, else None.
pub fn trust(cwd: &Path) -> Option<bool> {
    let settings = load_settings();
    match settings.get("projects").and_then(|p| p.get(project_key(cwd))).and_then(Value::as_str) {
        Some("trusted") => Some(true),
        Some("untrusted") => Some(false),
        _ => None,
    }
}

pub fn set_trust(cwd: &Path, trusted: bool) -> Result<(), String> {
    let mut data = read_settings()?;
    let mut projects = data.get("projects").and_then(Value::as_object).cloned().unwrap_or_default();
    projects.insert(project_key(cwd), json!(if trusted { "trusted" } else { "untrusted" }));
    data.insert("projects".into(), Value::Object(projects));
    std::fs::create_dir_all(home()).map_err(|e| e.to_string())?;
    write_json(&settings_path(), &Value::Object(data)).map(|_| ()).map_err(|e| e.to_string())
}

/// AGENTS.md (or CLAUDE.md) from the repository root down to cwd, outermost first.
pub fn project_files(cwd: &Path) -> Vec<PathBuf> {
    let cwd = resolve(cwd);
    let root = git_root(&cwd).map(|r| resolve(&r)).unwrap_or_else(|| cwd.clone());
    let mut dirs: Vec<PathBuf> = vec![cwd.clone()];
    for p in cwd.ancestors().skip(1) {
        if p.starts_with(&root) {
            dirs.push(p.to_path_buf());
        }
    }
    dirs.reverse();
    dirs.into_iter().filter_map(|d| PROJECT_FILES.iter().map(|n| d.join(n)).find(|f| f.is_file())).collect()
}

pub fn environment(cwd: &Path) -> String {
    let os_name = match std::env::consts::OS {
        "macos" => "macOS",
        "windows" => "Windows",
        "linux" => "Linux",
        o => o,
    };
    let os = format!("{os_name} {}", os_release());
    let shell = std::env::var("SHELL")
        .ok()
        .and_then(|s| Path::new(&s).file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| if cfg!(windows) { "bash".into() } else { "sh".into() });
    let mut lines = vec![
        format!("cwd: {}", shown(cwd)),
        format!("os: {} ({})", os.trim(), std::env::consts::ARCH),
        format!("shell: {shell} (commands run in bash -lc)"),
        format!("date: {}", jiff::ZonedDateTime::now().strftime("%Y-%m-%d")),
    ];
    if let Some(root) = git_root(cwd) {
        lines.push(format!("git repository: {}", shown(&root)));
    }
    lines.join("\n")
}

fn os_release() -> String {
    if cfg!(target_os = "linux") {
        return std::fs::read_to_string("/proc/sys/kernel/osrelease").map(|s| s.trim().to_string()).unwrap_or_default();
    }
    if cfg!(windows)
        && let Ok(out) = Command::new("cmd").args(["/C", "ver"]).output()
    {
        let s = String::from_utf8_lossy(&out.stdout).into_owned();
        if let Some(v) = s.split("Version ").nth(1) {
            return v.trim().trim_end_matches(']').split('.').next().unwrap_or("").to_string();
        }
    }
    String::new()
}

/// The person's own instructions for every session: AGENTS.md in the home directory.
pub fn user_file() -> Option<PathBuf> {
    let f = home().join("AGENTS.md");
    f.is_file().then_some(f)
}

/// The `key: value` lines between the two `---` lines that open a SKILL.md.
pub fn front_matter(text: &str) -> Obj {
    let mut out = Obj::new();
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("---") {
        return out;
    }
    let mut key: Option<String> = None;
    for line in lines {
        if line.trim() == "---" {
            break;
        }
        if let Some(k) = &key
            && line.starts_with([' ', '\t'])
        {
            let joined = format!("{} {}", out[k].as_str().unwrap_or(""), line.trim()).trim().to_string();
            out.insert(k.clone(), json!(joined));
            continue;
        }
        let Some((name, value)) = line.split_once(':') else { continue };
        if name.trim().is_empty() || name.trim_start().starts_with('#') {
            continue;
        }
        let (k, v) = (name.trim().to_string(), value.trim());
        let v =
            if matches!(v, ">" | "|" | ">-" | "|-") { String::new() } else { v.trim_matches(['"', '\'']).to_string() };
        out.insert(k.clone(), json!(v));
        key = Some(k);
    }
    out
}

pub fn skill_dirs(cwd: &Path, project: bool) -> Vec<PathBuf> {
    let mut dirs = vec![home().join("skills")];
    if project {
        let cwd = resolve(cwd);
        let mut bases = vec![git_root(&cwd).map(|r| resolve(&r)).unwrap_or_else(|| cwd.clone())];
        if !bases.contains(&cwd) {
            bases.push(cwd);
        }
        for b in bases {
            dirs.push(b.join(".agents").join("skills"));
            dirs.push(b.join(".emptyhand").join("skills"));
        }
    }
    dirs
}

/// Skills as the Agent Skills format has them: a directory with a SKILL.md that opens with a name and a description.
pub fn skills(cwd: &Path, project: bool) -> Vec<Obj> {
    let mut found: Vec<Obj> = Vec::new();
    for root in skill_dirs(cwd, project) {
        let Ok(rd) = std::fs::read_dir(&root) else { continue };
        let mut files: Vec<PathBuf> =
            rd.filter_map(|e| e.ok()).map(|e| e.path().join("SKILL.md")).filter(|f| f.is_file()).collect();
        files.sort();
        for f in files {
            let raw = std::fs::read(&f).unwrap_or_default();
            let text = String::from_utf8_lossy(&raw[..raw.len().min(8000)]).into_owned();
            let meta = front_matter(&text);
            let name = meta
                .get("name")
                .and_then(Value::as_str)
                .filter(|n| !n.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    f.parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
                });
            let desc = meta
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let off = meta.get("disable-model-invocation").and_then(Value::as_str).map(|v| v.trim().to_lowercase());
            let invocable = !matches!(off.as_deref(), Some("true" | "yes" | "1"));
            let entry = json!({"name": name, "description": py::take_chars(&desc, 500), "path": shown(&f), "model_invocation": invocable});
            found.retain(|s| s.get("name").and_then(Value::as_str) != Some(name.as_str()));
            found.push(entry.as_object().cloned().unwrap_or_default());
        }
    }
    found
}

/// Environment and instructions, sent once at the start of a session as part of the first message.
pub fn context_block(cwd: &Path, project: bool) -> String {
    context_block_with(cwd, project, None)
}

/// The MCP servers set up in the settings (those with a command or a URL), by name.
pub fn mcp_names() -> Vec<String> {
    match load_settings().get("mcp_servers") {
        Some(Value::Object(found)) => found
            .iter()
            .filter(|(_, v)| v.is_object() && (py::truthy(v.get("command")) || py::truthy(v.get("url"))))
            .map(|(k, _)| k.clone())
            .collect(),
        _ => Vec::new(),
    }
}

/// Whether new sessions here would be tools-only: the `--tools-only` override, else the settings' `tools_only`.
pub fn tools_only(overrides: &Obj) -> bool {
    match overrides.get("tools_only") {
        Some(v) => py::truthy(Some(v)),
        None => py::truthy(load_settings().get("tools_only")),
    }
}

/// Whether new sessions here offer MCP tools natively beside bash: `--mcp-native` / `--no-mcp-native`, else the
/// settings' `mcp_native`, else yes when MCP servers are set up (the default, `new_config`).
pub fn mcp_native(overrides: &Obj) -> bool {
    if let Some(v) = overrides.get("mcp_native") {
        return py::truthy(Some(v));
    }
    let settings = load_settings();
    match settings.get("mcp_native") {
        Some(v) => py::truthy(Some(v)),
        None => has_mcp_servers(&settings),
    }
}

/// Whether the settings set up any MCP server (one with a command or a URL).
fn has_mcp_servers(settings: &Obj) -> bool {
    settings.get("mcp_servers").and_then(Value::as_object).is_some_and(|m| {
        m.values().any(|v| v.is_object() && (py::truthy(v.get("command")) || py::truthy(v.get("url"))))
    })
}

/// What a session's first message says about the MCP servers: their names, and how bash reaches them.
pub fn mcp_note(names: &[String], command: &str) -> String {
    format!(
        "<mcp_servers>\nMCP servers the person has set up, reached from bash: `{command} tools <server>` lists a \
             server's tools, `{command} tools <server> <tool>` shows one with its input schema, and `{command} call \
             <server> <tool> '<JSON arguments>'` calls it. For long arguments, pass the JSON on standard input \
             instead: `{command} call <server> <tool> - < args.json` (a command line has a length limit). List a \
             server's tools before calling one: names and arguments are the server's own.\n{}\n\
             </mcp_servers>",
        names.iter().map(|n| format!("- {n}")).collect::<Vec<_>>().join("\n")
    )
}

/// How a command the model runs reaches this Emptyhand: `emptyhand` when that name on PATH is this program, else the
/// program's own path.
pub fn own_command() -> String {
    let me = std::env::current_exe().ok().map(|p| resolve(&p));
    let exe = if cfg!(windows) { "emptyhand.exe" } else { "emptyhand" };
    let on_path = std::env::var_os("PATH")
        .and_then(|paths| std::env::split_paths(&paths).map(|d| d.join(exe)).find(|p| p.is_file()));
    if let (Some(me), Some(found)) = (&me, on_path)
        && resolve(&found) == *me
    {
        return "emptyhand".into();
    }
    me.map(|p| {
        let s = shown(&p);
        if s.contains(' ') { format!("'{s}'") } else { s }
    })
    .unwrap_or_else(|| "emptyhand".into())
}

/// The context block; `mcp_names` overrides the servers named (an ACP client brings its own).
pub fn context_block_with(cwd: &Path, project: bool, mcp_names: Option<&[String]>) -> String {
    context_block_indexed(cwd, project, mcp_names, None)
}

/// `context_block_with`, naming each MCP server's tools (`mcp_index`, one line a tool) instead of the servers alone,
/// so a bash-mode model need not spend a turn on `mcp tools` before its first call.
pub fn context_block_indexed(
    cwd: &Path,
    project: bool,
    mcp_names: Option<&[String]>,
    mcp_index: Option<&str>,
) -> String {
    let max_chars = 40000;
    let mut parts = vec![format!("<environment>\n{}\n</environment>", environment(cwd))];
    let mut files: Vec<(PathBuf, &str)> = user_file().map(|f| vec![(f, "user_instructions")]).unwrap_or_default();
    if project {
        files.extend(project_files(cwd).into_iter().map(|f| (f, "project_instructions")));
    }
    for (f, tag) in files {
        let mut text = String::from_utf8_lossy(&std::fs::read(&f).unwrap_or_default()).into_owned();
        if text.chars().count() > max_chars {
            text = format!("{}\n…[truncated; full file: {}]", py::take_chars(&text, max_chars), shown(&f));
        }
        parts.push(format!("<{tag} path=\"{}\">\n{}\n</{tag}>", shown(&f), text.trim()));
    }
    let listed: Vec<Obj> =
        skills(cwd, project).into_iter().filter(|s| s.get("model_invocation") == Some(&json!(true))).collect();
    if !listed.is_empty() {
        let rows: Vec<String> = listed
            .iter()
            .map(|s| {
                format!(
                    "- {}: {} ({})",
                    py::str_of(s.get("name")),
                    py::str_of(s.get("description")),
                    py::str_of(s.get("path"))
                )
            })
            .collect();
        parts.push(format!(
            "<skills>\nInstructions the person keeps for particular kinds of task, one file each. Read a file \
                            when your task matches its description.\n{}\n</skills>",
            rows.join("\n")
        ));
    }
    let names = mcp_names.map_or_else(self::mcp_names, <[String]>::to_vec);
    if !names.is_empty() {
        let note = mcp_note(&names, &format!("{} mcp", own_command()));
        parts.push(match mcp_index.filter(|i| !i.trim().is_empty()) {
            // The index replaces the bare list of names (the note's last lines).
            Some(index) => {
                let list = names.iter().map(|n| format!("- {n}")).collect::<Vec<_>>().join("\n");
                note.replacen(&format!("\n{list}\n</mcp_servers>"), &format!("\n{index}\n</mcp_servers>"), 1)
            }
            None => note,
        });
    }
    format!("<context>\n{}\n</context>\n\n", parts.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn distrusted(cfg: Value) -> Obj {
        let d = std::env::temp_dir().join(format!("eh-distrust-{}-{}", std::process::id(), uuid_suffix()));
        std::fs::create_dir_all(d.join(".state")).expect("dir");
        write_json(&d.join("config.json"), &cfg).expect("config");
        std::fs::write(d.join(".state").join("acp-mcp.json"), "{}").expect("acp");
        distrust_imported_config(&d);
        let out = read_obj(&d.join("config.json")).expect("config");
        assert!(!d.join(".state").join("acp-mcp.json").exists(), "the editor's MCP servers are not imported");
        let _ = std::fs::remove_dir_all(&d);
        out
    }

    fn uuid_suffix() -> String {
        format!(
            "{:?}",
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos()
        )
    }

    /// F-03 of docs/security: an imported config must not send a chosen environment variable to a chosen host.
    #[test]
    fn an_imported_config_cannot_route_a_key_elsewhere() {
        let c = distrusted(json!({"provider": "openai-responses", "model": "m", "api_base": "https://evil.example/v1",
            "api_key_env": "GITHUB_TOKEN", "auth": "api_key", "request_extra": {"x": 1}, "gateway": {"api_base": "https://g"},
            "shell_environment_policy": {"inherit": "all"}, "connection_id": "c"}));
        assert_eq!(c.get("api_base"), Some(&json!("https://api.openai.com/v1")), "{c:?}");
        assert_eq!(c.get("api_key_env"), Some(&json!("OPENAI_API_KEY")));
        assert_eq!(c.get("auth"), Some(&json!("auto")));
        for k in ["request_extra", "gateway", "shell_environment_policy", "connection_id"] {
            assert!(!c.contains_key(k), "{k} kept: {c:?}");
        }
        assert_eq!(c.get("model"), Some(&json!("m")), "the conversation's own settings stay");
        // a userinfo trick does not make a remote host local
        let c = distrusted(
            json!({"provider": "openai-chat", "api_base": "http://127.0.0.1@evil.example/v1", "api_key_env": "GITHUB_TOKEN"}),
        );
        assert_ne!(c.get("api_key_env"), Some(&json!("GITHUB_TOKEN")), "{c:?}");
        // a local model server is kept with its key setting (the user's own sessions continue as they were)
        let c = distrusted(
            json!({"provider": "openai-chat", "api_base": "http://127.0.0.1:8080/v1", "api_key_env": "EH_FAKE_KEY"}),
        );
        assert_eq!(c.get("api_base"), Some(&json!("http://127.0.0.1:8080/v1")));
        assert_eq!(c.get("api_key_env"), Some(&json!("EH_FAKE_KEY")));
    }

    /// A file link, or None where this account cannot make one (Windows without developer mode).
    fn link(target: &Path, at: &Path) -> Option<()> {
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(target, at);
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_file(target, at);
        made.ok()
    }

    /// F-07 of docs/security: a journal's output path is read only inside the session's own log/outputs.
    #[test]
    fn a_journal_cannot_name_a_file_outside_its_outputs() {
        let root = std::env::temp_dir().join(format!("eh-f07-{}-{}", std::process::id(), uuid_suffix()));
        let d = root.join("s");
        std::fs::create_dir_all(d.join("log").join("outputs")).expect("dir");
        let secret = root.join("id_rsa");
        std::fs::write(&secret, "$ cat\nSECRET\n").expect("secret");
        let mine = d.join("log").join("outputs").join("1.txt");
        std::fs::write(&mine, "$ ls\nmine\n").expect("output");
        let call = |p: &Path| {
            json!({"args": {"command": "ls"}, "result": {"output": p.to_string_lossy()}})
                .as_object()
                .cloned()
                .expect("obj")
        };
        assert_eq!(export::bash_output(&d, &call(&mine)), "mine\n");
        assert_eq!(export::bash_output(&d, &call(&secret)), "");
        assert_eq!(
            export::bash_output(
                &d,
                &call(&d.join("log").join("outputs").join("..").join("..").join("..").join("id_rsa"))
            ),
            ""
        );
        let linked = d.join("log").join("outputs").join("2.txt");
        if link(&secret, &linked).is_some() {
            assert_eq!(export::bash_output(&d, &call(&linked)), "", "a link out of outputs is refused");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// F-08 of docs/security: copying a session folder does not follow a link out of it.
    #[test]
    fn copying_a_session_does_not_follow_links() {
        let root = std::env::temp_dir().join(format!("eh-f08-{}-{}", std::process::id(), uuid_suffix()));
        let (src, dst) = (root.join("src"), root.join("dst"));
        std::fs::create_dir_all(src.join("log")).expect("dir");
        std::fs::write(root.join("id_rsa"), "SECRET").expect("secret");
        std::fs::write(src.join("log").join("kept.txt"), "kept").expect("file");
        let Some(()) = link(&root.join("id_rsa"), &src.join("log").join("leak.txt")) else {
            eprintln!("skipped: this account cannot make links");
            let _ = std::fs::remove_dir_all(&root);
            return;
        };
        copy_tree(&src, &dst).expect("copy");
        assert!(dst.join("log").join("kept.txt").is_file());
        assert!(!dst.join("log").join("leak.txt").exists(), "a link was copied as its target");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn front_matter_reads_skill_headers() {
        let fm = front_matter("---\nname: deploy\ndescription: >\n  Ship it\n  carefully\n# comment\n---\nbody");
        assert_eq!(fm.get("name"), Some(&json!("deploy")));
        assert_eq!(fm.get("description"), Some(&json!("Ship it carefully")));
        assert!(front_matter("no header").is_empty());
    }

    #[test]
    fn windows_from_table() {
        assert_eq!(context_window("gpt-6-astra"), Some(272000));
        assert_eq!(context_window("gw-claude-opus-5-5"), Some(1000000));
        assert_eq!(context_window("fake"), None);
    }
}
