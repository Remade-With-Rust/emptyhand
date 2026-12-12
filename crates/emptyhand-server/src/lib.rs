//! `emptyhand web`: the sessions of this machine in a browser window, and what the desktop app shows. A port of
//! Freehand's `server.py` (v0.1.5).
//!
//! A small HTTP server on the loopback interface. It serves the page (the Dioxus app in `emptyhand-web`) and a JSON
//! API over the same sessions the terminal interface uses (`emptyhand_control::control` runs them), with one stream
//! of events per session (server-sent events).
//!
//! Whoever can call this API can run commands as you, so three things keep it to the person who started it:
//! - it listens on 127.0.0.1 only;
//! - every request needs the token made at startup. The address `emptyhand web` opens carries it once; the page keeps
//!   it in this origin's storage and sends it with each request. URLs the browser loads itself (images, PDFs,
//!   EventSource, downloads and the UI bootstrap) use short-lived, path-scoped tickets instead of the token;
//! - the Host header must be this server's own, so a foreign name that was pointed at 127.0.0.1 (DNS rebinding) is
//!   refused, and a request that changes something must come from this server's own page (Origin).

pub mod assets;
pub mod daemon;
pub mod http;
pub mod workbench;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use emptyhand_api::{Obj, Value, json, py};
use emptyhand_control::control::{self, ControlError, Controller, history};
use emptyhand_control::{mcp, uitext, usercommands};
use emptyhand_session as session;

use http::{Conn, Request};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// A comment line this often keeps an idle event stream open through proxies and sleeps.
pub const PING_S: u64 = 15;
/// A short-lived, path-scoped ticket for URLs that cannot carry an Authorization header.
pub const TICKET_TTL_S: f64 = 1800.0;
/// How long the link a browser is opened with stays good.
pub const LOGIN_TTL_S: f64 = 120.0;
/// What a session's asset ticket opens. Not `events` (F-09): the asset ticket ends up in copied image URLs, and the
/// live conversation is read with its own ticket, scoped to `/api/sessions/<id>/events` alone.
pub const TICKET_ROUTES: &[&str] = &["images", "queued-images", "file", "pdf"];
/// A message may carry a few images.
pub const BODY_MAX: usize = 64_000_000;
/// What the terminal interface accepts for one image.
pub const IMAGE_MAX: usize = 4_000_000;
/// Files looked through for an @ mention.
pub const FILES_MAX: usize = 20000;
/// Projects in the sidebar, and sessions sent for each, at first.
pub const MAX_LISTED: usize = 60;
pub const DOWNLOAD_MAX: u64 = 100_000_000;
pub const TEXT_PREVIEW_MAX: u64 = 2_000_000;
/// The page's own slash commands: a command file or skill of the same name does not take their place.
pub const PAGE_COMMANDS: &[&str] = &[
    "new", "model", "effort", "diff", "undo", "rewind", "context", "rename", "export", "copy", "mcp", "skills",
    "login", "settings", "help", "pin", "archive",
];
/// What the page may change in config.json, and the values each takes (null: back to the default).
pub const SETTINGS: &[(&str, &[&str])] = &[
    ("show_thinking", &["titles", "full", "off"]),
    ("web_theme", &["system", "light", "dark"]),
    ("notify", &["bell", "system", "off"]),
    ("progress_updates", &[]),
    ("next_question", &[]),
];
pub const PREVIEW_FILES: &[&str] =
    &[".pdf", ".png", ".jpg", ".jpeg", ".gif", ".webp", ".tif", ".tiff", ".bmp", ".heic"];
pub const OPEN_EXTRA: &[&str] = &[
    ".txt", ".md", ".csv", ".tsv", ".json", ".log", ".rtf", ".docx", ".xlsx", ".pptx", ".odt", ".ods", ".odp", ".svg",
];
pub const HTML_FILES: &[&str] = &[".html", ".htm"];
pub const EDITOR_FILES: &[&str] = &[
    ".txt",
    ".md",
    ".markdown",
    ".json",
    ".jsonl",
    ".log",
    ".csv",
    ".tsv",
    ".yaml",
    ".yml",
    ".toml",
    ".ini",
    ".cfg",
    ".xml",
    ".svg",
    ".css",
    ".scss",
    ".less",
    ".js",
    ".mjs",
    ".cjs",
    ".jsx",
    ".ts",
    ".tsx",
    ".py",
    ".pyi",
    ".rb",
    ".go",
    ".rs",
    ".java",
    ".c",
    ".h",
    ".cpp",
    ".hpp",
    ".cs",
    ".swift",
    ".kt",
    ".sh",
    ".bash",
    ".zsh",
    ".sql",
    ".r",
    ".vue",
    ".svelte",
    ".html",
    ".htm",
];

/// A refusal with its HTTP status and JSON body.
#[derive(Debug)]
pub struct ApiError {
    pub status: u16,
    pub payload: Value,
}

impl ApiError {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Self::code(status, message, "error")
    }

    pub fn code(status: u16, message: impl Into<String>, code: &str) -> Self {
        Self { status, payload: json!({"error": message.into(), "code": code}) }
    }

    pub fn with(mut self, key: &str, value: Value) -> Self {
        self.payload[key] = value;
        self
    }
}

impl From<ControlError> for ApiError {
    fn from(e: ControlError) -> Self {
        Self { status: 409, payload: json!({"error": e.0, "code": "refused", "detail": e.1}) }
    }
}

impl From<workbench::WorkbenchError> for ApiError {
    fn from(e: workbench::WorkbenchError) -> Self {
        Self { status: e.status, payload: json!({"error": e.message, "code": e.code}) }
    }
}

pub type Result<T> = std::result::Result<T, ApiError>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn token_urlsafe(n: usize) -> String {
    use base64::Engine;
    let mut bytes = vec![0u8; n];
    getrandom::fill(&mut bytes).expect("the system's random numbers");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// HMAC-SHA256 of `nonce` under the token, in hex: how a client learns that the server on a port is the one whose
/// token it holds, without sending the token to it (F-11).
pub fn proof(token: &str, nonce: &str) -> String {
    use hmac::{KeyInit, Mac};
    let mut m = hmac::Hmac::<sha2::Sha256>::new_from_slice(token.as_bytes()).expect("HMAC takes a key of any length");
    m.update(b"emptyhand-prove\0");
    m.update(nonce.as_bytes());
    m.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect()
}

/// Equal in constant time, as `hmac.compare_digest`.
fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn now() -> f64 {
    emptyhand_core::agent::now()
}

/// What a ticket or a login is stored under: its SHA-256. A lookup then compares only hashes of what the caller sent,
/// so its timing says nothing about a live secret (H-35).
type Key = [u8; 32];

fn key(secret: &str) -> Key {
    use sha2::Digest;
    sha2::Sha256::digest(secret.as_bytes()).into()
}

fn suffix(path: &Path) -> String {
    path.extension().map(|e| format!(".{}", e.to_string_lossy().to_lowercase())).unwrap_or_default()
}

fn is_picture(name: &str) -> bool {
    let (stem, ext) = name.split_once('.').unwrap_or((name, ""));
    stem.len() == 4 && stem.bytes().all(|b| b.is_ascii_digit()) && matches!(ext, "png" | "jpg" | "gif" | "webp")
}

/// What a linked file allows: opened, browsed, edited, previewed.
pub fn linked_file_info(path: &Path) -> Value {
    let ext = suffix(path);
    let can_open = (PREVIEW_FILES.contains(&ext.as_str()) || OPEN_EXTRA.contains(&ext.as_str()))
        && (cfg!(windows) || !executable(path));
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    json!({"path": path.to_string_lossy(), "name": name, "can_open": can_open, "can_browse": HTML_FILES.contains(&ext.as_str()),
           "can_edit": EDITOR_FILES.contains(&ext.as_str()) || name == "Makefile" || name == "Dockerfile",
           "can_preview": can_open && cfg!(target_os = "macos") && PREVIEW_FILES.contains(&ext.as_str()),
           "reveal_label": if cfg!(target_os = "macos") { "Show in Finder" } else { "Show in folder" }})
}

#[cfg(unix)]
fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn executable(_: &Path) -> bool {
    false
}

/// A file's preview: only data; executable documents are served apart (`HtmlPreviews`).
pub fn file_preview(path: &Path) -> Result<Value> {
    let info = linked_file_info(path);
    let ext = suffix(path);
    let image = matches!(ext.as_str(), ".png" | ".jpg" | ".jpeg" | ".gif" | ".webp");
    let refuse = |status: u16, message: &str| ApiError::new(status, message).with("file", info.clone());
    if matches!(ext.as_str(), ".docx" | ".xlsx" | ".pptx" | ".odt" | ".ods" | ".odp" | ".zip") {
        return Err(refuse(
            415,
            "This document type has no inline preview. Download it or open it with an app instead.",
        ));
    }
    let meta = std::fs::metadata(path).map_err(|_| ApiError::new(404, "This file could not be found or read."))?;
    let mut out = info.clone();
    if ext == ".pdf" {
        if meta.len() > 30_000_000 {
            return Err(refuse(413, "PDF preview is limited to 30 MB. Use Download or Open in app."));
        }
        let head = std::fs::read(path).map(|b| b.into_iter().take(5).collect::<Vec<u8>>()).unwrap_or_default();
        if !head.starts_with(b"%PDF-") {
            return Err(refuse(415, "This file does not look like a PDF."));
        }
        out["kind"] = json!("pdf");
        out["size"] = json!(meta.len());
        return Ok(out);
    }
    let limit = if image { IMAGE_MAX as u64 } else { TEXT_PREVIEW_MAX };
    if meta.len() > limit {
        return Err(refuse(
            413,
            &format!(
                "This file is too large to preview (limit {} MB). Download it or open it with an app instead.",
                limit / 1_000_000
            ),
        ));
    }
    if image {
        out["kind"] = json!("image");
        out["size"] = json!(meta.len());
        return Ok(out);
    }
    let data = std::fs::read(path).map_err(|_| ApiError::new(404, "This file could not be found or read."))?;
    let binary = || refuse(415, "This is a binary file or not UTF-8 text. Download it or open it with an app instead.");
    let text =
        std::str::from_utf8(data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&data)).map_err(|_| binary())?.to_string();
    if text.chars().any(|c| (c as u32) < 32 && !"\n\r\t\x0c".contains(c)) {
        return Err(binary());
    }
    if ext == ".csv" || ext == ".tsv" {
        let sep = if ext == ".tsv" { b'\t' } else { b',' };
        let mut rows: Vec<Vec<String>> = Vec::new();
        for row in csv_rows(&text, sep) {
            rows.push(row.into_iter().take(100).collect());
            if rows.len() > 1000 {
                break;
            }
        }
        let cut = rows.len() > 1000;
        rows.truncate(1000);
        out["kind"] = json!("csv");
        out["size"] = json!(data.len());
        out["rows"] = json!(rows);
        out["cut"] = json!(cut);
        return Ok(out);
    }
    out["kind"] = json!(if py::truthy(info.get("can_browse")) { "html" } else { "text" });
    out["size"] = json!(data.len());
    out["text"] = json!(text);
    Ok(out)
}

pub fn csv_rows_pub(text: &str, sep: u8) -> Vec<Vec<String>> {
    csv_rows(text, sep)
}

pub fn quote_pub(s: &str) -> String {
    quote(s)
}

/// CSV rows as Python's `csv.reader` reads them (quotes doubled inside a quoted field).
fn csv_rows(text: &str, sep: u8) -> Vec<Vec<String>> {
    let sep = sep as char;
    let (mut rows, mut row, mut field) = (Vec::new(), Vec::new(), String::new());
    let (mut quoted, mut chars) = (false, text.chars().peekable());
    while let Some(c) = chars.next() {
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    field.push('"');
                    chars.next();
                } else {
                    quoted = false;
                }
            } else {
                field.push(c);
            }
        } else if c == '"' && field.is_empty() {
            quoted = true;
        } else if c == sep {
            row.push(std::mem::take(&mut field));
        } else if c == '\n' || c == '\r' {
            if c == '\r' && chars.peek() == Some(&'\n') {
                chars.next();
            }
            row.push(std::mem::take(&mut field));
            rows.push(std::mem::take(&mut row));
        } else {
            field.push(c);
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

/// Open, reveal or edit a linked file with the system's own programs.
pub fn linked_file_action(path: &Path, action: &str, browser_url: &str, editor: &str) -> Result<()> {
    let info = linked_file_info(path);
    if !matches!(action, "open" | "reveal" | "preview" | "browser" | "editor") {
        return Err(ApiError::new(400, "Unknown file action."));
    }
    if action == "open" && !py::truthy(info.get("can_open")) {
        return Err(ApiError::new(
            415,
            "This type of file is not opened automatically. Use Show in folder or Download instead.",
        ));
    }
    if action == "preview" && !py::truthy(info.get("can_preview")) {
        return Err(ApiError::new(415, "Preview is available for PDFs and images on macOS."));
    }
    if action == "browser" && (!py::truthy(info.get("can_browse")) || browser_url.is_empty()) {
        return Err(ApiError::new(415, "Open in browser is available for HTML pages."));
    }
    if action == "editor"
        && (!py::truthy(info.get("can_edit")) || !matches!(editor, "code" | "cursor" | "windsurf" | "zed"))
    {
        return Err(ApiError::new(415, "Choose a supported editor and a text or code file."));
    }
    let p = path.to_string_lossy().into_owned();
    let target = if action == "browser" { browser_url.to_string() } else { p.clone() };
    let args: Vec<String> = if action == "editor" {
        if cfg!(target_os = "macos") {
            let app = match editor {
                "code" => "Visual Studio Code",
                "cursor" => "Cursor",
                "windsurf" => "Windsurf",
                _ => "Zed",
            };
            vec!["/usr/bin/open".into(), "-a".into(), app.into(), p]
        } else {
            vec![editor.to_string(), p]
        }
    } else if cfg!(target_os = "macos") {
        let mut a = vec!["/usr/bin/open".to_string()];
        match action {
            "reveal" => a.push("-R".into()),
            "preview" => a.extend(["-a".into(), "Preview".into()]),
            _ => {}
        }
        a.push(target);
        a
    } else if cfg!(windows) {
        if action == "open" || action == "browser" {
            // the shell's own open handler, never cmd: cmd would read & | ^ % in a file's name as commands
            vec!["rundll32".into(), "url.dll,FileProtocolHandler".into(), target]
        } else {
            vec!["explorer.exe".into(), format!("/select,{p}")]
        }
    } else {
        vec![
            "xdg-open".into(),
            if action == "reveal" {
                path.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default()
            } else {
                target
            },
        ]
    };
    let status = std::process::Command::new(&args[0])
        .args(&args[1..])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    match status {
        // explorer.exe /select answers 1 even when it showed the file
        Ok(s) if s.success() || (cfg!(windows) && action == "reveal") => Ok(()),
        Ok(_) => Err(ApiError::new(
            409,
            "The system could not open this file. Check that a suitable application is installed.",
        )),
        Err(_) => Err(ApiError::new(409, "The system could not open this file. Use Download or Copy path instead.")),
    }
}

/// A file a reply links to, for the session's own folders only: its working directory, its Git worktrees, the
/// session's folder and the temporary directories. A link in a reply is not permission to read files elsewhere.
pub fn linked_file(c: &Controller, raw: &str) -> Result<PathBuf> {
    let bad = || ApiError::new(400, "That is not a local file path.");
    if raw.is_empty() || raw.chars().any(|ch| (ch as u32) < 32) {
        return Err(bad());
    }
    let mut raw = raw.to_string();
    let lower = raw.to_ascii_lowercase();
    let drive = |s: &str| {
        let b = s.as_bytes();
        b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'/' || b[2] == b'\\')
    };
    if lower.starts_with("file:") {
        let rest = &raw[5..];
        let (netloc, path) = match rest.strip_prefix("//") {
            Some(r) => {
                r.split_once('/').map_or((r, ""), |(h, p)| (h, p)).pipe(|(h, p)| (h.to_string(), format!("/{p}")))
            }
            None => (String::new(), rest.to_string()),
        };
        if !(netloc.is_empty() || netloc == "localhost") || !path.starts_with('/') {
            return Err(bad());
        }
        raw = path.split(['?', '#']).next().unwrap_or("").to_string();
        if cfg!(windows) && drive(&raw[1.min(raw.len())..]) {
            raw = raw[1..].to_string();
        }
    } else {
        let scheme = raw.split_once(':').is_some_and(|(s, _)| {
            !s.is_empty()
                && s.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                && s.chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
        });
        if scheme && !(cfg!(windows) && drive(&raw)) {
            return Err(bad());
        }
    }
    let raw = http::percent_decode(&raw.replace('+', "%2B"));
    if raw.starts_with("//") || raw.starts_with('\\') || raw.chars().any(|ch| (ch as u32) < 32) {
        return Err(bad());
    }
    let workdir = c.workdir();
    let workdir = workdir.canonicalize().unwrap_or(workdir);
    let given = expand_user(&raw);
    let given = if given.is_absolute() { given } else { workdir.join(given) };
    let path = given
        .canonicalize()
        .map_err(|_| ApiError::new(404, "This file no longer exists, or is not a regular file."))?;
    let roots: Vec<PathBuf> = [workdir.clone(), c.dir.clone(), std::env::temp_dir(), PathBuf::from("/tmp")]
        .into_iter()
        .filter_map(|r| r.canonicalize().ok())
        .collect();
    if !roots.iter().any(|r| path.starts_with(r)) && !workbench::in_related_worktree(&workdir, &path) {
        return Err(ApiError::new(
            404,
            "This file is outside the session's working directory, its Git worktrees, and the session or temporary directories.",
        ));
    }
    if !path.is_file() {
        return Err(ApiError::new(404, "This file no longer exists, or is not a regular file."));
    }
    Ok(path)
}

trait Pipe: Sized {
    fn pipe<T>(self, f: impl FnOnce(Self) -> T) -> T {
        f(self)
    }
}
impl<T> Pipe for T {}

fn expand_user(raw: &str) -> PathBuf {
    match raw.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\') => {
            let home = std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(PathBuf::from)
                .unwrap_or_default();
            home.join(rest.trim_start_matches(['/', '\\']))
        }
        _ => PathBuf::from(raw),
    }
}

/// The page itself, with the chosen theme already on it: the opening animation and the first paint come before the
/// script that asks for the settings, and would otherwise be in the system's colours.
pub fn themed(page: &[u8]) -> Vec<u8> {
    let theme = session::load_settings().get("web_theme").and_then(Value::as_str).unwrap_or("dark").to_string();
    if theme != "light" && theme != "dark" {
        return page.to_vec();
    }
    let text = String::from_utf8_lossy(page);
    text.replacen("<html lang=\"en\">", &format!("<html lang=\"en\" data-theme=\"{theme}\">"), 1).into_bytes()
}

/// What one server process holds: the token, the folder it was started in, and the sessions it has open.
pub struct Hub {
    pub cwd: PathBuf,
    pub token: String,
    tickets: Mutex<HashMap<Key, (String, f64)>>,
    /// One-use links that open the page (F-10): the browser launcher's arguments carry one of these, not the token.
    logins: Mutex<HashMap<Key, f64>>,
    pub controllers: Mutex<BTreeMap<String, Arc<Controller>>>,
    /// Set by a background server (daemon.rs), for its client.
    pub build: Mutex<String>,
    /// The last request: a background server ends once idle.
    pub active: Mutex<f64>,
    pub workbench: workbench::Workbench,
    /// A background server: how /api/shutdown stops it.
    pub on_shutdown: Mutex<Option<Box<dyn Fn() + Send>>>,
    pub port: Mutex<u16>,
}

impl Hub {
    pub fn new(cwd: &Path) -> Arc<Self> {
        let cwd = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
        Arc::new(Self {
            cwd: strip_unc(cwd),
            token: token_urlsafe(24),
            tickets: Mutex::new(HashMap::new()),
            logins: Mutex::new(HashMap::new()),
            controllers: Mutex::new(BTreeMap::new()),
            build: Mutex::new(String::new()),
            active: Mutex::new(now()),
            workbench: workbench::Workbench::default(),
            on_shutdown: Mutex::new(None),
            port: Mutex::new(0),
        })
    }

    /// A value for one GET scope, so an image/PDF/EventSource URL does not have to carry the session token. `held` is
    /// the ticket the page already has for this scope: while still good it is given more time rather than replaced.
    pub fn issue_ticket(&self, scope: &str, held: &str) -> String {
        let mut tickets = lock(&self.tickets);
        let t = now();
        tickets.retain(|_, (_, until)| *until > t);
        let ticket = if !held.is_empty() && tickets.get(&key(held)).is_some_and(|(s, _)| s == scope) {
            held.to_string()
        } else {
            token_urlsafe(24)
        };
        tickets.insert(key(&ticket), (scope.to_string(), t + TICKET_TTL_S));
        ticket
    }

    /// A one-use login good for LOGIN_TTL_S.
    pub fn issue_login(&self) -> String {
        let mut logins = lock(&self.logins);
        let t = now();
        logins.retain(|_, until| *until > t);
        let login = token_urlsafe(24);
        logins.insert(key(&login), t + LOGIN_TTL_S);
        login
    }

    /// Spend a login: true once, while it is fresh.
    pub fn redeem_login(&self, login: &str) -> bool {
        lock(&self.logins).remove(&key(login)).is_some_and(|until| until > now())
    }

    pub fn ticket_allows(&self, ticket: &str, path: &str) -> bool {
        let scope = {
            let mut tickets = lock(&self.tickets);
            let k = key(ticket);
            match tickets.get(&k) {
                Some((s, until)) if *until > now() => s.clone(),
                _ => {
                    tickets.remove(&k);
                    return false;
                }
            }
        };
        if scope == "/api/workbench/bootstrap.js" || scope.ends_with("/events") {
            return path == scope;
        }
        if scope.starts_with("/api/sessions/") && scope.ends_with('/') && path.starts_with(&scope) {
            // A ticket that ends up in a copied image URL must not read the whole session.
            let route = path[scope.len()..].split('/').next().unwrap_or("");
            return TICKET_ROUTES.contains(&route);
        }
        false
    }

    pub fn busy(&self) -> bool {
        lock(&self.controllers).values().any(|c| c.busy())
    }

    /// How long nothing has run and no page has been open (0 while either).
    pub fn idle_for(&self) -> f64 {
        let watched = lock(&self.controllers).values().any(|c| c.listening());
        if self.busy() || watched || self.workbench.terminals_running() {
            *lock(&self.active) = now();
            return 0.0;
        }
        now() - *lock(&self.active)
    }

    pub fn folder(&self, raw: Option<&Value>) -> Result<PathBuf> {
        let path = match raw.filter(|r| py::truthy(Some(r))) {
            Some(r) => expand_user(&py::str_of(Some(r))),
            None => self.cwd.clone(),
        };
        if !path.exists() {
            return Err(ApiError::new(400, format!("{} does not exist.", path.display())));
        }
        if !path.is_dir() {
            return Err(ApiError::new(400, format!("{} is not a folder.", path.display())));
        }
        Ok(strip_unc(path.canonicalize().unwrap_or(path)))
    }

    /// An explicit No project selection is different from omitting cwd (the server's launch folder).
    pub fn location(&self, data: &Obj) -> Result<Option<PathBuf>> {
        let no = data.get("no_project");
        if no == Some(&json!(true)) || no == Some(&json!("1")) || data.get("project").is_some_and(Value::is_null) {
            return Ok(None);
        }
        self.folder(data.get("cwd")).map(Some)
    }

    pub fn controller(&self, sid: &str) -> Result<Arc<Controller>> {
        let mut controllers = lock(&self.controllers);
        if let Some(c) = controllers.get(sid) {
            return Ok(Arc::clone(c));
        }
        let d = session::sessions_dir().join(sid);
        if sid.contains('/')
            || sid.contains('\\')
            || sid == "."
            || sid == ".."
            || sid.is_empty()
            || !d.join("session.json").is_file()
        {
            return Err(ApiError::new(404, "No such session."));
        }
        let info = session::info(&d).unwrap_or_default();
        let cwd = info
            .get("cwd")
            .filter(|c| py::truthy(Some(c)))
            .map_or_else(|| self.cwd.clone(), |c| PathBuf::from(py::str_of(Some(c))));
        let c = Controller::open(&d, &cwd).map_err(|e| ApiError::new(500, e))?;
        controllers.insert(sid.to_string(), Arc::clone(&c));
        Ok(c)
    }

    fn sid_of(s: &Obj) -> String {
        s.get("id")
            .filter(|i| py::truthy(Some(i)))
            .map(|i| py::str_of(Some(i)))
            .or_else(|| s.get("dir").map(|d| py::str_of(Some(d))))
            .unwrap_or_default()
    }

    pub fn listed_sessions(&self) -> Vec<Obj> {
        let mut found = all_sessions();
        let known: Vec<String> = found.iter().map(Self::sid_of).collect();
        // a first message being set up (snapshot, files) is not on disk yet
        let starting: Vec<Arc<Controller>> = lock(&self.controllers)
            .iter()
            .filter(|(id, c)| c.busy() && !known.contains(id))
            .map(|(_, c)| Arc::clone(c))
            .collect();
        for c in starting {
            if let Some(mut s) = session::info(&c.dir) {
                s.insert("id".into(), json!(c.dir.file_name().map(|n| n.to_string_lossy().into_owned())));
                let asked = c.asked_at();
                if asked > 0.0 {
                    s.insert("asked".into(), json!(asked));
                }
                found.push(s);
            }
        }
        found.sort_by(|a, b| f(b, "asked").partial_cmp(&f(a, "asked")).unwrap_or(std::cmp::Ordering::Equal));
        found
    }

    /// A session as the sidebar lists it.
    pub fn row(&self, s: &Obj) -> Value {
        let id = Self::sid_of(s);
        let c = lock(&self.controllers).get(&id).cloned();
        let folder = project_of(s);
        let project = folder.as_ref().map_or_else(|| "No project".to_string(), |p| name_of(p));
        json!({"id": id, "title": py::str_or_empty(s.get("title")), "updated": s.get("updated"), "asked": s.get("asked"),
               "project": project, "branch": py::str_or_empty(s.get("worktree").and_then(|w| w.get("branch"))),
               "calls": s.get("turns").cloned().unwrap_or(json!(0)), "busy": c.is_some_and(|c| c.busy() || c.elsewhere()),
               "pinned": py::truthy(s.get("pinned")), "archived": py::truthy(s.get("archived"))})
    }

    /// The sidebar's projects, each a folder with its sessions: every folder an interactive session was started in
    /// and every folder added by hand, less the ones taken off the list. `cwd`, the folder being looked at, is always
    /// there. Folders with sessions come first, the one written to last at the top, then folders without one yet.
    pub fn projects(
        &self,
        cwd: Option<&Path>,
        limit: usize,
        every: &[Option<String>],
        found: Option<&[Obj]>,
    ) -> Vec<Value> {
        let saved =
            session::load_settings().get("web_projects").and_then(Value::as_object).cloned().unwrap_or_default();
        let listed;
        let found = match found {
            Some(f) => f,
            None => {
                listed = self.listed_sessions();
                &listed
            }
        };
        let mut order: Vec<String> = Vec::new();
        let mut rows: HashMap<String, Vec<Value>> = HashMap::new();
        let mut archived: HashMap<String, usize> = HashMap::new();
        for s in found {
            let Some(folder) = project_of(s) else { continue };
            if !py::truthy(s.get("interactive")) {
                continue;
            }
            if !rows.contains_key(&folder) {
                order.push(folder.clone());
            }
            let list = rows.entry(folder.clone()).or_default();
            if py::truthy(s.get("archived")) {
                *archived.entry(folder).or_default() += 1;
                continue;
            }
            list.push(self.row(s));
        }
        for list in rows.values_mut() {
            list.sort_by_key(|r| !py::truthy(r.get("pinned"))); // stable: pinned first, each part newest first
        }
        let strings = |k: &str| {
            saved
                .get(k)
                .and_then(Value::as_array)
                .map(|a| a.iter().map(|v| py::str_of(Some(v))).collect::<Vec<_>>())
                .unwrap_or_default()
        };
        let cwd_s = cwd.map(|c| c.to_string_lossy().into_owned());
        let mut fresh: Vec<String> = Vec::new();
        for p in cwd_s.iter().cloned().chain(strings("added").into_iter().rev()) {
            if !rows.contains_key(&p) && !fresh.contains(&p) && Path::new(&p).is_dir() {
                fresh.push(p);
            }
        }
        let hidden: Vec<String> = strings("hidden").into_iter().filter(|h| Some(h) != cwd_s.as_ref()).collect();
        let shown: Vec<String> = order.into_iter().chain(fresh).filter(|p| !hidden.contains(p)).collect();
        // two folders of one name (~/a/proj, ~/b/proj) read as two "proj": the one above tells them apart
        let names: Vec<String> = shown.iter().map(|p| name_of(p)).collect();
        shown
            .iter()
            .zip(&names)
            .take(limit.max(1))
            .map(|(p, n)| {
                let twice = names.iter().filter(|m| *m == n).count() > 1;
                let parent = Path::new(p)
                    .parent()
                    .and_then(|d| d.file_name())
                    .map(|d| d.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let all = rows.get(p).cloned().unwrap_or_default();
                let wanted = every.iter().any(|e| e.as_deref() == Some(p.as_str()));
                json!({"path": p, "name": if twice && !parent.is_empty() { format!("{parent}/{n}") } else { n.clone() },
                   "missing": !Path::new(p).is_dir(),
                   "sessions": if wanted { all.clone() } else { all.iter().take(MAX_LISTED).cloned().collect() },
                   "count": all.len(), "archived": archived.get(p).copied().unwrap_or(0)})
            })
            .collect()
    }

    /// Pin a session to the top of its project, or archive it out of the list (search still finds it).
    pub fn flag(&self, sid: &str, name: &str, on: bool) -> Result<()> {
        let c = self.controller(sid)?;
        let path = c.dir.join("session.json");
        let mut data: Obj = std::fs::read(&path)
            .ok()
            .and_then(|r| serde_json::from_slice::<Value>(&r).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        if on {
            data.insert(name.into(), json!(true));
        } else {
            data.remove(name);
        }
        if name == "archived" && on {
            data.remove("pinned"); // an archived session is out of the list, pins too
        }
        emptyhand_core::write_json(&path, &Value::Object(data)).map_err(|e| ApiError::new(500, e.to_string()))?;
        c.emit(json!({"type": "flags", "state": c.state()})); // the other tabs
        Ok(())
    }

    /// The sessions whose name, project or conversation has `q` in it, newest first, with the line it is in.
    pub fn search(&self, q: &str, limit: usize) -> Vec<Value> {
        let needle = q.trim().to_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }
        let mut hits = Vec::new();
        for s in all_sessions() {
            if !(py::truthy(s.get("interactive")) && py::truthy(s.get("cwd"))) {
                continue;
            }
            let title = py::str_or_empty(s.get("title"));
            let mut row = self.row(&s);
            let project = py::str_or_empty(row.get("project"));
            let mut line = String::new();
            if !title.to_lowercase().contains(&needle) && !project.to_lowercase().contains(&needle) {
                let d = session::sessions_dir().join(Self::sid_of(&s));
                let Ok(raw) = std::fs::read(d.join("log").join("journal.jsonl")) else { continue };
                if !String::from_utf8_lossy(&raw).to_lowercase().contains(&needle) {
                    continue; // most sessions are passed over without parsing
                }
                let found = emptyhand_session::export::timeline(&d)
                    .into_iter()
                    .filter(|e| matches!(e.get("kind").and_then(Value::as_str), Some("user" | "assistant")))
                    .flat_map(|e| {
                        py::str_or_empty(e.get("text")).lines().map(|l| l.trim().to_string()).collect::<Vec<_>>()
                    })
                    .find(|l| l.to_lowercase().contains(&needle));
                let Some(found) = found else { continue }; // only in commands or their output
                let lower = found.to_lowercase();
                let at_byte = lower.find(&needle).unwrap_or(0);
                let at = lower[..at_byte].chars().count();
                let chars: Vec<char> = found.chars().collect();
                let start = at.saturating_sub(40);
                line = format!(
                    "{}{}",
                    if at > 40 { "…" } else { "" },
                    chars[start..(at + 80).min(chars.len())].iter().collect::<String>()
                );
            }
            row["line"] = json!(line);
            hits.push(row);
            if hits.len() >= limit {
                break;
            }
        }
        hits
    }

    /// Put a folder on the sidebar's list of projects, or take it off. Its sessions are not touched.
    pub fn list_project(&self, raw: Option<&Value>, listed: bool) -> Result<String> {
        let path = if listed {
            self.folder(raw)?.to_string_lossy().into_owned()
        } else {
            raw.map(|r| py::str_of(Some(r))).unwrap_or_default()
        };
        if path.is_empty() {
            return Err(ApiError::new(400, "Which folder?"));
        }
        let saved =
            session::load_settings().get("web_projects").and_then(Value::as_object).cloned().unwrap_or_default();
        let strings = |k: &str| {
            saved
                .get(k)
                .and_then(Value::as_array)
                .map(|a| a.iter().map(|v| py::str_of(Some(v))).filter(|p| *p != path).collect::<Vec<_>>())
                .unwrap_or_default()
        };
        let (mut added, mut hidden) = (strings("added"), strings("hidden"));
        if listed {
            added.push(path.clone())
        } else {
            hidden.push(path.clone())
        }
        session::services::save_setting("web_projects", json!({"added": added, "hidden": hidden}))
            .map_err(|e| ApiError::new(400, e))?;
        Ok(path)
    }

    /// The sidebar's projects whose folder name has `q` in it, for the search to offer them.
    pub fn found_projects(&self, q: &str, cwd: Option<&Path>) -> Vec<Value> {
        let needle = q.trim().to_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }
        self.projects(cwd, usize::MAX, &[], None)
            .into_iter()
            .filter(|p| {
                py::str_or_empty(p.get("name")).to_lowercase().contains(&needle) && !py::truthy(p.get("missing"))
            })
            .take(10)
            .map(|p| json!({"path": p["path"], "name": p["name"], "count": p["count"]}))
            .collect()
    }

    pub fn overview(&self, cwd: Option<&Path>, limit: usize, every: &[Option<String>]) -> Value {
        let found = self.listed_sessions();
        let mut projects = self.projects(cwd, usize::MAX, every, Some(&found));
        let listed: Vec<String> = projects.iter().map(|p| py::str_or_empty(p.get("path"))).collect();
        let loose: Vec<&Obj> =
            found.iter().filter(|s| py::truthy(s.get("interactive")) && project_of(s).is_none()).collect();
        let archived = loose.iter().filter(|s| py::truthy(s.get("archived"))).count();
        let mut loose_rows: Vec<Value> =
            loose.iter().filter(|s| !py::truthy(s.get("archived"))).map(|s| self.row(s)).collect();
        loose_rows.sort_by_key(|r| !py::truthy(r.get("pinned")));
        let all_loose = every.iter().any(Option::is_none);
        let no_project = json!({"path": null, "name": "No project", "missing": false,
                                "sessions": if all_loose { loose_rows.clone() } else { loose_rows.iter().take(MAX_LISTED).cloned().collect() },
                                "count": loose_rows.len(), "archived": archived});
        // every pinned conversation, from any project or none, also above both lists: newest first
        let pinned: Vec<Value> = found
            .iter()
            .filter(|s| {
                py::truthy(s.get("interactive"))
                    && py::truthy(s.get("pinned"))
                    && !py::truthy(s.get("archived"))
                    && project_of(s).is_none_or(|p| listed.contains(&p))
            })
            .map(|s| self.row(s))
            .collect();
        let total = projects.len();
        projects.truncate(limit.max(1));
        let rows = match cwd {
            Some(c) => projects
                .iter()
                .find(|p| p.get("path").and_then(Value::as_str) == Some(&*c.to_string_lossy()))
                .and_then(|p| p.get("sessions").cloned())
                .unwrap_or(json!([])),
            None => no_project["sessions"].clone(),
        };
        let settings = session::load_settings();
        let fresh = session::new_config(cwd.unwrap_or(&self.cwd), true, &Obj::new()).unwrap_or_default();
        json!({"version": VERSION, "message_modes": ["steer", "queue"], "cwd": cwd.map(|c| c.to_string_lossy().into_owned()),
               "no_project": no_project, "home": home_dir().to_string_lossy(), "sessions": rows,
               "model": fresh.get("model"), "reasoning_effort": fresh.get("reasoning_effort"),
               "models_scope": uitext::models_scope(&fresh), "service": uitext::service_text(&fresh),
               "connection": fresh.get("connection_id").filter(|c| py::truthy(Some(c))).cloned().unwrap_or(json!("current")),
               "projects": projects, "projects_total": total, "pinned": pinned,
               "trust": cwd.map(session::trust), "project": cwd.map(session::project_key),
               "efforts": session::models::model_efforts(&fresh, None), "default_efforts": uitext::EFFORTS,
               "theme": settings.get("web_theme").filter(|t| py::truthy(Some(t))).cloned().unwrap_or(json!("dark")),
               // not set, the page shows thoughts as text; the work of a turn is folded into one line either way
               "show_thinking": settings.get("show_thinking").filter(|t| py::truthy(Some(t))).cloned().unwrap_or(json!("full")),
               "ready": self.ready(&settings), "git": cwd.is_some_and(|c| session::git_root(c).is_some())})
    }

    /// Whether a new session would have something to sign its requests with.
    pub fn ready(&self, settings: &Obj) -> bool {
        if py::truthy(settings.get("gateway")) {
            return true;
        }
        let mut cfg = Obj::new();
        for k in ["provider", "api_base", "api_key_env", "auth"] {
            if let Some(v) = settings.get(k).filter(|v| !v.is_null()) {
                cfg.insert(k.into(), v.clone());
            }
        }
        session::credentials_problem(&cfg).is_none()
    }

    /// Every credential Emptyhand could use; never the credentials themselves.
    pub fn credentials(&self) -> Vec<Value> {
        let home = emptyhand_core::home::home();
        let mut rows = vec![
            json!({"id": "chatgpt", "label": "ChatGPT", "name": "ChatGPT", "present": false, "source": "", "detail": "", "primary": true, "stub": true}),
            json!({"id": "copilot", "name": "GitHub Copilot", "label": "GitHub Copilot", "present": false, "source": "", "detail": "",
                   "provider": "copilot", "primary": true, "stub": true}),
        ];
        for s in session::services::SERVICES {
            let Some(env) = s.api_key_env else { continue };
            let source = if std::env::var_os(env).is_some_and(|v| !v.is_empty()) {
                "environment"
            } else if emptyhand_store::keys::get(&home, env).is_some() {
                "saved"
            } else {
                ""
            };
            rows.push(json!({"id": s.name, "label": format!("{} API key", s.label), "name": s.label, "present": !source.is_empty(),
                             "source": source, "detail": env, "provider": s.provider, "primary": s.name == "openai" || s.name == "anthropic"}));
        }
        rows
    }

    /// Which row of credentials() new sessions use: None for a gateway or an endpoint of the person's own.
    pub fn current_service(s: &Obj) -> Option<String> {
        if py::truthy(s.get("gateway")) {
            return None;
        }
        let name = uitext::provider_of(s);
        let own = emptyhand_providers::get(Some(&name)).ok()?.api_base().trim_end_matches('/').to_string();
        let base = s
            .get("api_base")
            .filter(|b| py::truthy(Some(b)))
            .map_or(own.clone(), |b| py::str_of(Some(b)))
            .trim_end_matches('/')
            .to_string();
        if name == emptyhand_api::RESPONSES && base == own {
            return Some("openai".into());
        }
        session::services::service_of(&name, &base).map(String::from)
    }

    /// What the settings panel shows: credentials, the defaults of new sessions, MCP servers, skills.
    pub fn settings(&self, cwd: Option<&Path>) -> Value {
        let s = session::load_settings();
        let user = session::user_file();
        let home = emptyhand_core::home::home();
        let mut values = Obj::new();
        for (k, _) in SETTINGS {
            values.insert((*k).into(), s.get(*k).cloned().unwrap_or(Value::Null));
        }
        let servers = mcp::servers(&s);
        let mcp_rows: Vec<Value> = servers
            .iter()
            .map(|(n, spec)| {
                json!({"name": n, "target": mcp::describe(spec),
            "kind": if py::truthy(spec.get("url")) { "url" } else { "command" }})
            })
            .collect();
        let project = cwd.is_some_and(|c| session::trust(c) == Some(true));
        let skills: Vec<Value> =
            session::skills(cwd.unwrap_or(&home), project).into_iter().map(Value::Object).collect();
        json!({"credentials": self.credentials(), "signin": {"url": null, "error": null, "done": false, "code": null, "service": null},
               "provider": s.get("provider").filter(|p| py::truthy(Some(p))).cloned().unwrap_or(json!(emptyhand_api::RESPONSES)),
               "model": session::new_config(cwd.unwrap_or(&self.cwd), true, &Obj::new()).unwrap_or_default().get("model"),
               "current": Self::current_service(&s), "gateway": py::truthy(s.get("gateway")), "api_base": s.get("api_base"),
               "connection_name": null, "connection_credential": {"ready": self.ready(&s)},
               "values": values, "mcp": mcp_rows, "skills": skills,
               "instructions": user.map(|u| u.to_string_lossy().into_owned()), "home": home.to_string_lossy(), "version": VERSION,
               "paths": {"config": session::settings_path().to_string_lossy(), "sessions": session::sessions_dir().to_string_lossy()}})
    }

    /// An API key typed into the page: kept as `emptyhand login <service>` keeps it. The only credential there is
    /// (or when `make_default` is set) becomes what new sessions use.
    pub fn save_key(&self, service: &str, key: &str, make_default: bool) -> Result<()> {
        let Some(spec) = session::services::service(service).filter(|s| s.api_key_env.is_some()) else {
            return Err(ApiError::new(400, "No key was given."));
        };
        if key.trim().is_empty() {
            return Err(ApiError::new(400, "No key was given."));
        }
        let env = spec.api_key_env.unwrap_or_default();
        let home = emptyhand_core::home::home();
        let others = session::services::SERVICES
            .iter()
            .filter_map(|s| s.api_key_env)
            .any(|e| emptyhand_providers::api_key(Some(e)).is_some());
        crate::keys_set(&home, env, Some(key.trim())).map_err(|e| ApiError::new(500, e))?;
        if make_default || !others {
            self.use_service(service)?;
        }
        Ok(())
    }

    /// Make an already-configured built-in service the default for new sessions.
    pub fn use_service(&self, service: &str) -> Result<()> {
        if service == "chatgpt" || service == "copilot" {
            return Err(ApiError::new(
                400,
                format!(
                    "Signing in with {} is not available yet: use an API key or a local model.",
                    if service == "chatgpt" { "ChatGPT" } else { "GitHub Copilot" }
                ),
            ));
        }
        let Some(spec) = session::services::service(service).filter(|s| s.api_key_env.is_some()) else {
            return Err(ApiError::new(400, format!("Unknown service '{service}'.")));
        };
        let preset = if service == "openai" {
            json!({"auth": "api_key"}).as_object().cloned().unwrap_or_default()
        } else {
            session::services::service_settings(service, &Obj::new(), None)
                .map_err(|e| ApiError::new(400, format!("{e} Add it in Settings → Models.")))?
        };
        session::services::set_default_provider(spec.provider, &preset).map_err(|e| ApiError::new(400, e))?;
        Ok(())
    }

    pub fn sign_out(&self, service: &str) -> Result<()> {
        let home = emptyhand_core::home::home();
        match session::services::service(service).and_then(|s| s.api_key_env) {
            Some(env) => crate::keys_set(&home, env, None).map_err(|e| ApiError::new(500, e)),
            None => Err(ApiError::new(400, "There is no such credential.")),
        }
    }

    /// Take a session out of the list. Its directory is moved to trash/ under Emptyhand's home, not deleted.
    pub fn remove(&self, sid: &str) -> Result<()> {
        let c = self.controller(sid)?;
        c.idle()?;
        if c.locked_elsewhere() {
            return Err(ApiError::new(409, "This session is working in another process. Stop it before deleting it."));
        }
        if self.workbench.owned_terminals_running(sid) {
            return Err(ApiError::new(409, "Close this conversation's integrated terminals before deleting it."));
        }
        self.workbench.forget_terminals(sid);
        c.emit(json!({"type": "deleted"})); // a page open on it elsewhere moves on, and says why
        c.closed.store(true, std::sync::atomic::Ordering::SeqCst);
        lock(&self.controllers).remove(sid);
        session::trash(&c.dir).map_err(|e| ApiError::new(500, e))?;
        Ok(())
    }

    /// Paths in `cwd` that match what was typed after an @, best first: git's own list where there is one.
    pub fn files(&self, cwd: &Path, q: &str) -> Vec<String> {
        let listed = session::git_command()
            .args(["ls-files", "-z", "--cached", "--others", "--exclude-standard"])
            .current_dir(cwd)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .split('\0')
                    .filter(|n| !n.is_empty())
                    .map(String::from)
                    .collect::<Vec<_>>()
            });
        let names = listed.unwrap_or_else(|| {
            let mut names = Vec::new();
            walk(cwd, cwd, &mut names);
            names
        });
        let q = q.to_lowercase();
        let base = |n: &str| n.rsplit(['/', '\\']).next().unwrap_or(n).to_lowercase();
        let mut hits: Vec<String> =
            names.into_iter().take(FILES_MAX).filter(|n| n.to_lowercase().contains(&q)).collect();
        hits.sort_by_key(|n| (!base(n).contains(&q), !base(n).starts_with(&q), n.chars().count()));
        hits.truncate(30);
        hits
    }

    /// The slash commands that are messages, for the page's `/` menu: the project's own only where the session (or,
    /// before there is one, the folder) is trusted, as for its skills.
    pub fn commands(&self, cwd: Option<&Path>, c: Option<&Controller>) -> Vec<Value> {
        let home = emptyhand_core::home::home();
        let (root, project) = match c {
            Some(c) => (c.cwd.clone(), c.cfg().get("project_instructions") != Some(&json!(false))),
            None => (
                cwd.map_or_else(|| home.clone(), Path::to_path_buf),
                cwd.is_some_and(|d| session::trust(d) == Some(true)),
            ),
        };
        usercommands::available(&root, project, PAGE_COMMANDS)
            .into_iter()
            .map(|c| json!({"name": c.name, "description": c.description, "kind": c.kind}))
            .collect()
    }

    /// A message that starts with the name of a command (`/review this`): the text it stands for.
    pub fn expand(&self, c: &Controller, text: &str) -> String {
        if !text.trim_start().starts_with('/') {
            return text.to_string();
        }
        let project = c.cfg().get("project_instructions") != Some(&json!(false));
        usercommands::expand(&c.cwd, text, project, PAGE_COMMANDS).unwrap_or_else(|| text.to_string())
    }

    /// Images kept with the session, by name, to send again (a message tried again or edited).
    pub fn pictures(&self, c: &Controller, names: Option<&Value>) -> Result<control::Images> {
        let mut found = Vec::new();
        for name in names.and_then(Value::as_array).into_iter().flatten().take(control::IMAGES_MAX) {
            let name = py::str_of(Some(name));
            let path = c.dir.join("images").join(&name);
            if !is_picture(&name) || !path.is_file() {
                return Err(ApiError::new(404, "An image of that message is no longer there."));
            }
            found.push((
                name,
                std::fs::read(&path).map_err(|_| ApiError::new(404, "An image of that message is no longer there."))?,
            ));
        }
        Ok(found)
    }

    /// A new session in `cwd`, started as the terminal interface starts one: a folder nobody has decided about is
    /// asked about first (code "needs_trust").
    pub fn create(&self, cwd: Option<&Path>, worktree: Option<&Value>) -> Result<Arc<Controller>> {
        if let Some(c) = cwd
            && session::trust(c).is_none()
        {
            return Err(ApiError::code(409, "Do you trust the files in this folder?", "needs_trust")
                .with("project", json!(session::project_key(c))));
        }
        let d = match (worktree.filter(|w| py::truthy(Some(w))), cwd) {
            (Some(w), Some(c)) => {
                let Some(w) = w.as_object() else { return Err(ApiError::new(400, "Invalid worktree.")) };
                let branch = py::str_or_empty(w.get("branch"));
                let base = py::str_or_empty(w.get("base"));
                let target = workbench::new_worktree(c, &branch, &base)?;
                let extra = json!({"project": c.to_string_lossy(), "branch": branch, "base": base});
                let d = session::create_with(&target, true, &Obj::new(), None, true, &[])
                    .map_err(|e| ApiError::new(500, e))?;
                set_session_field(&d, "worktree", extra);
                set_session_field(&d, "project", json!(c.to_string_lossy()));
                d
            }
            _ => match cwd {
                Some(c) => {
                    session::create_with(c, true, &Obj::new(), None, true, &[]).map_err(|e| ApiError::new(500, e))?
                }
                None => {
                    // No project: a folder of its own under the home, the session's working directory
                    let home = home_dir();
                    session::create_with(&home, true, &Obj::new(), None, false, &[])
                        .map_err(|e| ApiError::new(500, e))?
                }
            },
        };
        set_session_field(&d, "web", json!(true));
        if let Some(c) = cwd {
            let hidden = session::load_settings()
                .get("web_projects")
                .and_then(|w| w.get("hidden"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if hidden.iter().any(|h| h.as_str() == Some(&*c.to_string_lossy())) {
                let _ = self.list_project(Some(&json!(c.to_string_lossy())), true); // worked in again: a project again
            }
        }
        let info = session::info(&d).unwrap_or_default();
        let ccwd = info.get("cwd").map_or_else(|| self.cwd.clone(), |c| PathBuf::from(py::str_of(Some(c))));
        let c = Controller::open(&d, &ccwd).map_err(|e| ApiError::new(500, e))?;
        let sid = d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        lock(&self.controllers).insert(sid, Arc::clone(&c));
        Ok(c)
    }

    pub fn close(&self) {
        for c in lock(&self.controllers).values() {
            c.closed.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        self.workbench.close();
    }
}

/// A saved key set (Some) or removed (None).
pub fn keys_set(home: &Path, name: &str, key: Option<&str>) -> std::result::Result<(), String> {
    match key {
        Some(k) => emptyhand_store::keys::save(home, name, k).map(|_| ()).map_err(|e| e.to_string()),
        None => emptyhand_store::keys::remove(home, name).map(|_| ()).map_err(|e| e.to_string()),
    }
}

/// A session's project folder in this system's own form: sessions keep `C:/x`, the page and the folders `C:\\x`.
pub fn project_of(s: &Obj) -> Option<String> {
    session::project_path(s).map(|p| native(&p))
}

pub fn native(p: &str) -> String {
    Path::new(p).components().collect::<PathBuf>().to_string_lossy().into_owned()
}

fn set_session_field(d: &Path, key: &str, value: Value) {
    let path = d.join("session.json");
    if let Some(mut data) = std::fs::read(&path)
        .ok()
        .and_then(|r| serde_json::from_slice::<Value>(&r).ok())
        .and_then(|v| v.as_object().cloned())
    {
        data.insert(key.into(), value);
        let _ = emptyhand_core::write_json(&path, &Value::Object(data));
    }
}

fn f(s: &Obj, k: &str) -> f64 {
    s.get(k).and_then(py::float_of).unwrap_or(0.0)
}

fn name_of(p: &str) -> String {
    Path::new(p)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| p.to_string())
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// `\\?\C:\x` as `C:\x`: what canonicalize gives on Windows is not the path anyone typed.
pub fn strip_unc(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC") => PathBuf::from(rest),
        _ => p,
    }
}

fn walk(root: &Path, dir: &Path, names: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.filter_map(|e| e.ok()) {
        if names.len() > FILES_MAX {
            return;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        let path = e.path();
        if path.is_dir() {
            if !name.starts_with('.') && name != "node_modules" && name != "__pycache__" {
                walk(root, &path, names);
            }
        } else if let Ok(rel) = path.strip_prefix(root) {
            names.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
}

/// Every session with an id (the folder's name).
fn all_sessions() -> Vec<Obj> {
    let dir = session::sessions_dir();
    let mut out = session::all_sessions();
    for s in &mut out {
        if !py::truthy(s.get("id")) {
            // all_sessions reads session.json, whose folder is the id
            if let Some(id) = std::fs::read_dir(&dir)
                .ok()
                .and_then(|_| s.get("path"))
                .and_then(Value::as_str)
                .and_then(|p| Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()))
            {
                s.insert("id".into(), json!(id));
            }
        }
    }
    out
}

/// A failure nobody planned for, said as one: what to do first, and the technical detail kept apart.
fn unexpected(detail: &str) -> Value {
    json!({"error": "Something went wrong in Emptyhand's local service. Try again; if it happens again, Service health in Settings has diagnostics to copy.",
           "detail": py::take_chars(detail, 2000), "code": "error"})
}

/// The server's request handler.
pub struct Web {
    pub hub: Arc<Hub>,
}

impl Web {
    fn own_origin(&self) -> [String; 2] {
        let port = *lock(&self.hub.port);
        [format!("http://127.0.0.1:{port}"), format!("http://localhost:{port}")]
    }

    /// The Host header must be this server's own, before any static file is served too (DNS rebinding).
    fn own_host(&self, req: &Request) -> bool {
        let host = format!("http://{}", req.header("host").unwrap_or(""));
        self.own_origin().contains(&host)
    }

    fn allowed(&self, req: &Request, changing: bool) -> bool {
        if !self.own_host(req) {
            return false;
        }
        if let Some(origin) = req.header("origin")
            && !self.own_origin().iter().any(|o| o == origin)
        {
            return false;
        }
        if changing
            && req.header("content-type").unwrap_or("").split(';').next().unwrap_or("").trim() != "application/json"
        {
            return false; // a plain form posted from another page cannot be JSON
        }
        if !changing
            && let Some(ticket) = req.query.get("ticket").filter(|t| !t.is_empty())
            && self.hub.ticket_allows(ticket, &req.path)
        {
            return true; // EventSource, images, PDF frames and downloads cannot set headers
        }
        let given = req.header("authorization").and_then(|b| b.strip_prefix("Bearer ")).unwrap_or("");
        same(given, &self.hub.token)
    }

    fn json(conn: &mut Conn, status: u16, payload: &Value) {
        conn.reply(status, py::dumps(payload, false).as_bytes(), "application/json; charset=utf-8", &[]);
    }

    pub fn handle(&self, req: &Request, conn: &mut Conn) {
        *lock(&self.hub.active) = now();
        match req.method.as_str() {
            "GET" | "HEAD" => self.do_get(req, conn),
            "POST" => self.do_post(req, conn),
            _ => conn.reply(405, b"", "text/plain", &[]),
        }
    }

    fn do_get(&self, req: &Request, conn: &mut Conn) {
        if !self.own_host(req) {
            conn.reply(403, b"Not this server's host.\n", "text/plain; charset=utf-8", &[]);
            return;
        }
        if req.path == "/"
            && let Some(login) = req.query.get("login")
        {
            // F-10: the browser was opened with a one-use login, so no other process's arguments held the token.
            // It is spent here and the page gets the token in the redirect, which only the browser sees.
            if self.hub.redeem_login(login) {
                conn.reply(302, b"", "text/plain", &[("Location", format!("/?token={}", self.hub.token))]);
            } else {
                conn.reply(
                    403,
                    b"This link was used already or is too old. Run emptyhand web again.\n",
                    "text/plain; charset=utf-8",
                    &[],
                );
            }
            return;
        }
        if let Some((data, kind)) = assets::get(&req.path) {
            if req.path == "/"
                && let Some(t) = req.query.get("token")
                && !same(t, &self.hub.token)
            {
                conn.reply(403, b"This link is not valid for the running server.\n", "text/plain; charset=utf-8", &[]);
                return;
            }
            let data = if req.path == "/" || req.path == "/index.html" { themed(&data) } else { data.into_owned() };
            let csp = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; \
                       frame-src 'self' blob: http://localhost:* http://127.0.0.1:*; connect-src 'self'; frame-ancestors 'none'";
            conn.reply(200, &data, kind, &[("Content-Security-Policy", csp.into())]);
            return;
        }
        if req.path == "/api/prove" {
            // Answered without the token: it says only that this server holds it (see `proof`).
            let nonce = req.query.get("nonce").map_or("", |n| n.as_str());
            if (16..=128).contains(&nonce.len()) {
                Self::json(conn, 200, &json!({"proof": proof(&self.hub.token, nonce)}));
            } else {
                Self::json(conn, 400, &json!({"error": "a nonce of 16 to 128 characters"}));
            }
            return;
        }
        if !self.allowed(req, false) {
            conn.reply(
                403,
                b"Open Emptyhand with the address `emptyhand web` printed; this one carries no sign-in.\n",
                "text/plain; charset=utf-8",
                &[],
            );
            return;
        }
        match self.get(req, conn) {
            Ok(Some(v)) => Self::json(conn, 200, &v),
            Ok(None) => {}
            Err(e) => Self::json(conn, e.status, &e.payload),
        }
    }

    fn q<'a>(req: &'a Request, k: &str) -> &'a str {
        req.query.get(k).map(String::as_str).unwrap_or("")
    }

    fn query_obj(req: &Request) -> Obj {
        req.query.iter().map(|(k, v)| (k.clone(), json!(v))).collect()
    }

    fn get(&self, req: &Request, conn: &mut Conn) -> Result<Option<Value>> {
        let hub = &self.hub;
        let parts: Vec<&str> = req.path.split('/').filter(|p| !p.is_empty()).collect();
        let query = Self::query_obj(req);
        match parts.as_slice() {
            ["api", "ticket"] => {
                let scope = Self::q(req, "scope");
                let ok = scope == "/api/workbench/bootstrap.js"
                    || scope
                        .strip_prefix("/api/sessions/")
                        .and_then(|r| r.strip_suffix('/').or_else(|| r.strip_suffix("/events")))
                        .is_some_and(|id| {
                            !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c))
                        });
                if !ok {
                    return Err(ApiError::new(400, "That scope cannot receive a ticket."));
                }
                Ok(Some(json!({"ticket": hub.issue_ticket(scope, Self::q(req, "held")), "expires_in": TICKET_TTL_S})))
            }
            ["api", "workbench", "bootstrap.js"] => {
                let values = py::dumps(&workbench::saved_state(), true).replace('<', "\\u003c");
                conn.reply(
                    200,
                    format!("window.emptyhandSavedState={values};").as_bytes(),
                    "text/javascript; charset=utf-8",
                    &[],
                );
                Ok(None)
            }
            ["api", "workbench", action] => Ok(Some(hub.workbench.get(hub, action, &query)?)),
            ["api", "sessions", sid, "pdf"] => {
                let c = hub.controller(sid)?;
                let file = linked_file(&c, Self::q(req, "path"))?;
                let info = file_preview(&file)?;
                if info.get("kind").and_then(Value::as_str) != Some("pdf") {
                    return Err(ApiError::new(415, "Not a PDF."));
                }
                let body =
                    std::fs::read(&file).map_err(|_| ApiError::new(404, "This file could not be found or read."))?;
                conn.reply(
                    200,
                    &body,
                    "application/pdf",
                    &[
                        ("Content-Disposition", "inline".into()),
                        ("Content-Security-Policy", "sandbox; frame-ancestors 'self'".into()),
                    ],
                );
                Ok(None)
            }
            ["api", "ping"] => Ok(Some(json!({"build": *lock(&hub.build), "version": VERSION,
                                              "busy": hub.busy() || hub.workbench.terminals_running(), "pid": std::process::id()}))),
            ["api", "state"] => {
                let limit = Self::q(req, "projects").parse::<usize>().unwrap_or(MAX_LISTED);
                let mut every: Vec<Option<String>> =
                    Self::q(req, "all").split('\n').filter(|p| !p.is_empty()).map(|p| Some(p.to_string())).collect();
                if Self::q(req, "all_no_project") == "1" {
                    every.push(None);
                }
                let cwd = hub.location(&query)?;
                Ok(Some(hub.overview(cwd.as_deref(), limit, &every)))
            }
            ["api", "models"] => {
                let cwd = hub.location(&query)?.unwrap_or_else(|| hub.cwd.clone());
                let cfg = session::new_config(&cwd, true, &Obj::new()).map_err(|e| ApiError::new(400, e))?;
                uitext::models_reply(&cfg).map(Some).map_err(|m| ApiError::code(502, m, "discovery_error"))
            }
            ["api", "archived"] => {
                let project =
                    if Self::q(req, "no_project") == "1" { None } else { Some(Self::q(req, "path").to_string()) };
                let hits: Vec<Value> = all_sessions()
                    .iter()
                    .filter(|s| {
                        py::truthy(s.get("archived")) && py::truthy(s.get("interactive")) && project_of(s) == project
                    })
                    .map(|s| hub.row(s))
                    .collect();
                Ok(Some(json!({"hits": hits})))
            }
            ["api", "commands"] => {
                let sid = Self::q(req, "session");
                let c = if sid.is_empty() { None } else { Some(hub.controller(sid)?) };
                let cwd = hub.location(&query)?;
                Ok(Some(json!({"commands": hub.commands(cwd.as_deref(), c.as_deref())})))
            }
            ["api", "settings"] => {
                let cwd = hub.location(&query)?;
                Ok(Some(hub.settings(cwd.as_deref())))
            }
            ["api", "search"] => {
                let q: String = Self::q(req, "q").chars().take(200).collect();
                let cwd = hub.location(&query)?;
                Ok(Some(json!({"hits": hub.search(&q, 40), "projects": hub.found_projects(&q, cwd.as_deref())})))
            }
            ["api", "files"] => {
                let cwd = hub.location(&query)?;
                Ok(Some(json!({"files": cwd.map(|c| hub.files(&c, Self::q(req, "q"))).unwrap_or_default()})))
            }
            ["api", "mcp", name, "tools"] => {
                let servers = mcp::servers(&session::load_settings());
                let Some(spec) = servers.get(*name) else { return Err(ApiError::new(404, "No such MCP server.")) };
                let mut client =
                    mcp::open_client(name, spec, 30.0).map_err(|e| ApiError::new(502, format!("{name}: {e}")))?;
                let tools = client.tools().map_err(|e| ApiError::new(502, format!("{name}: {e}")))?;
                let rows: Vec<Value> = tools
                    .iter()
                    .map(|t| {
                        json!({"name": t.get("name"),
                    "description": py::take_chars(py::str_or_empty(t.get("description")).trim(), 400)})
                    })
                    .collect();
                Ok(Some(json!({"tools": rows})))
            }
            ["api", "sessions", sid] => {
                let c = hub.controller(sid)?;
                Ok(Some(json!({"state": c.state(), "history": history(&c.dir),
                               "asset_ticket": hub.issue_ticket(&format!("/api/sessions/{sid}/"), ""), "asset_ticket_expires_in": TICKET_TTL_S,
                               "events_ticket": hub.issue_ticket(&format!("/api/sessions/{sid}/events"), "")})))
            }
            ["api", "sessions", sid, kind @ ("images" | "queued-images"), name] => {
                if !is_picture(name) {
                    return Err(ApiError::new(404, "No such image."));
                }
                let mut folder = hub.controller(sid)?.dir.clone();
                if *kind == "queued-images" {
                    folder = folder.join(".state").join("queue");
                }
                let path = folder.join("images").join(name);
                let data = std::fs::read(&path).map_err(|_| ApiError::new(404, "No such image."))?;
                let mime = match name.rsplit('.').next() {
                    Some("png") => "image/png",
                    Some("jpg") => "image/jpeg",
                    Some("gif") => "image/gif",
                    _ => "image/webp",
                };
                conn.reply(200, &data, mime, &[("Cache-Control", "private, max-age=86400".into())]);
                Ok(None)
            }
            ["api", "sessions", sid, "file"] => {
                let c = hub.controller(sid)?;
                let (data, mime) = c
                    .reply_image(Self::q(req, "path"), &workbench::in_related_worktree)
                    .map_err(|(s, m)| ApiError::new(s, m))?;
                conn.reply(200, &data, &mime, &[]);
                Ok(None)
            }
            ["api", "sessions", sid, what @ ("file-info" | "file-preview" | "download")] => {
                let c = hub.controller(sid)?;
                let path = linked_file(&c, Self::q(req, "path"))?;
                match *what {
                    "file-info" => Ok(Some(linked_file_info(&path))),
                    "file-preview" => Ok(Some(file_preview(&path)?)),
                    _ => {
                        let too_big = || {
                            ApiError::new(413, "This file is too large to download here. Use Show in folder instead.")
                        };
                        let meta = std::fs::metadata(&path)
                            .map_err(|_| ApiError::new(404, "This file could not be found or read."))?;
                        if meta.len() > DOWNLOAD_MAX {
                            return Err(too_big());
                        }
                        let body = std::fs::read(&path)
                            .map_err(|_| ApiError::new(404, "This file could not be found or read."))?;
                        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        // Never serve model-written HTML/SVG as our page's origin, even when opened outside the UI.
                        conn.reply(
                            200,
                            &body,
                            "application/octet-stream",
                            &[
                                (
                                    "Content-Disposition",
                                    format!("attachment; filename=download; filename*=UTF-8''{}", quote(&name)),
                                ),
                                (
                                    "Content-Security-Policy",
                                    "sandbox; default-src 'none'; frame-ancestors 'none'".into(),
                                ),
                            ],
                        );
                        Ok(None)
                    }
                }
            }
            ["api", "sessions", sid, "changes"] => {
                let c = hub.controller(sid)?;
                let sha = |v: &str| {
                    (7..=64).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                };
                for name in ["commit", "to"] {
                    let v = Self::q(req, name);
                    if !v.is_empty() && !sha(v) {
                        return Err(ApiError::new(400, "That is not a checkpoint."));
                    }
                }
                let (commit, to) = (
                    Some(Self::q(req, "commit")).filter(|v| !v.is_empty()),
                    Some(Self::q(req, "to")).filter(|v| !v.is_empty()),
                );
                Ok(Some(c.changes(commit, to)?))
            }
            ["api", "sessions", sid, "rewind-preview"] => {
                let c = hub.controller(sid)?;
                let preview = c.rewind_preview(Self::q(req, "n").parse().unwrap_or(-1))?;
                if hub.workbench.idle_folder(hub, &c.workdir(), false).is_err() {
                    return Ok(Some(
                        json!({"files": [], "off": "Another conversation is working in this folder. Only the conversation will be undone."}),
                    ));
                }
                Ok(Some(preview))
            }
            ["api", "sessions", sid, "context"] => Ok(Some(hub.controller(sid)?.context())),
            ["api", "sessions", sid, "export"] => {
                let c = hub.controller(sid)?;
                let md = Self::q(req, "format") == "md";
                let body = if md {
                    emptyhand_session::export::export_markdown(&c.dir, 0)
                } else {
                    emptyhand_session::export::export_html(&c.dir)
                };
                let ext = if md { "md" } else { "html" };
                let title_raw =
                    session::info(&c.dir).and_then(|i| i.get("title").map(|t| py::str_of(Some(t)))).unwrap_or_default();
                let cleaned: String =
                    title_raw.chars().filter(|ch| !"\\/:*?\"<>|".contains(*ch) && (*ch as u32) >= 32).collect();
                let title: String = cleaned
                    .split(|ch: char| ch.is_whitespace() || ch == '.')
                    .filter(|w| !w.is_empty())
                    .collect::<Vec<_>>()
                    .join("-")
                    .trim_matches(['-', '_'])
                    .chars()
                    .take(80)
                    .collect();
                let dirname = c.dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let plain: String = title
                    .chars()
                    .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '_' || *ch == '-')
                    .collect::<String>()
                    .trim_matches(['-', '_'])
                    .to_string();
                let plain = if plain.is_empty() { dirname.clone() } else { plain };
                let wide = quote(&format!("emptyhand-{}.{ext}", if title.is_empty() { &dirname } else { &title }));
                conn.reply(
                    200,
                    body.as_bytes(),
                    if md { "text/markdown; charset=utf-8" } else { "text/html; charset=utf-8" },
                    &[
                        (
                            "Content-Disposition",
                            format!("attachment; filename=\"emptyhand-{plain}.{ext}\"; filename*=UTF-8''{wide}"),
                        ),
                        ("Content-Security-Policy", "sandbox".into()),
                    ],
                );
                Ok(None)
            }
            ["api", "sessions", sid, "models"] => {
                let c = hub.controller(sid)?;
                uitext::models_reply(&c.cfg()).map(Some).map_err(|m| ApiError::code(502, m, "discovery_error"))
            }
            ["api", "sessions", sid, "events"] => {
                let raw_after =
                    req.header("last-event-id").map(String::from).or_else(|| req.query.get("after").cloned());
                let after = raw_after.and_then(|a| a.parse::<u64>().ok());
                let c = hub.controller(sid)?;
                events(&c, after, conn);
                Ok(None)
            }
            _ => Err(ApiError::new(404, "Not found.")),
        }
    }

    fn do_post(&self, req: &Request, conn: &mut Conn) {
        if !self.allowed(req, true) {
            // the body is not read: the connection cannot carry another request, which would start inside it
            conn.close = true;
            Self::json(
                conn,
                403,
                &json!({"error": "This request did not come from Emptyhand's own page.", "code": "forbidden"}),
            );
            return;
        }
        let data = match conn.body(BODY_MAX) {
            Err(413) => return Self::json(conn, 413, &json!({"error": "The request is too large.", "code": "error"})),
            Err(_) => {
                return Self::json(conn, 400, &json!({"error": "Invalid Content-Length header.", "code": "error"}));
            }
            Ok(raw) if raw.is_empty() => Obj::new(),
            Ok(raw) => match serde_json::from_slice::<Value>(&raw) {
                Ok(Value::Object(o)) => o,
                Ok(_) => {
                    return Self::json(
                        conn,
                        400,
                        &json!({"error": "The request body must be a JSON object.", "code": "error"}),
                    );
                }
                Err(_) => {
                    return Self::json(conn, 400, &json!({"error": "The request body is not JSON.", "code": "error"}));
                }
            },
        };
        let parts: Vec<&str> = req.path.split('/').filter(|p| !p.is_empty()).collect();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.post(&parts, data)));
        match result {
            Ok(Ok(v)) => Self::json(conn, 200, &v),
            Ok(Err(e)) => {
                if e.status == 400 || e.status == 413 {
                    conn.close = true;
                }
                Self::json(conn, e.status, &e.payload)
            }
            Err(p) => {
                let detail = p
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
                    .unwrap_or_default();
                Self::json(conn, 500, &unexpected(&detail))
            }
        }
    }

    fn post(&self, parts: &[&str], data: Obj) -> Result<Value> {
        let hub = &self.hub;
        let s = |k: &str| py::str_or_empty(data.get(k));
        match parts {
            ["api", "model-icons"] => Ok(json!({"icons": {}})),
            ["api", "workbench", action] => Ok(hub.workbench.post(hub, action, &data)?),
            ["api", "shutdown"] => {
                let stop = lock(&hub.on_shutdown);
                let Some(stop) = stop.as_ref() else { return Err(ApiError::new(404, "Not found.")) };
                if hub.busy() {
                    return Err(ApiError::new(409, "Something is running here."));
                }
                stop();
                Ok(json!({"ok": true}))
            }
            ["api", "trust"] => {
                let folder = hub.folder(data.get("cwd"))?;
                session::set_trust(&folder, py::truthy(data.get("trusted"))).map_err(|e| ApiError::new(500, e))?;
                Ok(json!({"ok": true}))
            }
            ["api", "sessions"] => {
                let cwd = hub.location(&data)?;
                let c = hub.create(cwd.as_deref(), data.get("worktree"))?;
                Ok(json!({"id": c.dir.file_name().map(|n| n.to_string_lossy().into_owned())}))
            }
            ["api", "projects"] => {
                Ok(json!({"path": hub.list_project(data.get("path"), !py::truthy(data.get("remove")))?}))
            }
            ["api", "settings"] => {
                let key = s("key");
                let value = data.get("value").cloned().unwrap_or(Value::Null);
                let Some((_, allowed)) = SETTINGS.iter().find(|(k, _)| *k == key) else {
                    return Err(ApiError::new(400, format!("{key} cannot be set to that here.")));
                };
                let ok = value.is_null()
                    || if allowed.is_empty() {
                        value.is_boolean()
                    } else {
                        value.as_str().is_some_and(|v| allowed.contains(&v))
                    };
                if !ok {
                    return Err(ApiError::new(400, format!("{key} cannot be set to that here.")));
                }
                if value.is_null() {
                    let mut kept = session::read_settings().map_err(|e| ApiError::new(409, e))?;
                    kept.remove(&key);
                    session::services::write_settings(&kept).map_err(|e| ApiError::new(500, e))?;
                } else {
                    session::services::save_setting(&key, value).map_err(|e| ApiError::new(500, e))?;
                }
                let cwd = hub.location(&data)?;
                Ok(hub.settings(cwd.as_deref()))
            }
            ["api", "login"] => {
                let service = s("service");
                if service == "chatgpt" || service == "copilot" {
                    return Err(ApiError::new(
                        400,
                        format!(
                            "Signing in with {} is not available yet: add an API key, or use a local model.",
                            if service == "chatgpt" { "ChatGPT" } else { "GitHub Copilot" }
                        ),
                    ));
                }
                hub.save_key(&service, &s("key"), py::truthy(data.get("default")))?;
                let cwd = hub.location(&data)?;
                Ok(hub.settings(cwd.as_deref()))
            }
            ["api", "provider"] => {
                hub.use_service(&s("service"))?;
                let cwd = hub.location(&data)?;
                Ok(hub.settings(cwd.as_deref()))
            }
            ["api", "logout"] => {
                hub.sign_out(&s("service"))?;
                let cwd = hub.location(&data)?;
                Ok(hub.settings(cwd.as_deref()))
            }
            ["api", "mcp"] => {
                let name = s("name");
                let raw = session::read_settings()
                    .ok()
                    .and_then(|st| st.get("mcp_servers").and_then(Value::as_object).cloned())
                    .unwrap_or_default();
                if py::truthy(data.get("remove")) {
                    let kept: Obj = raw.into_iter().filter(|(k, _)| *k != name).collect();
                    session::services::save_setting("mcp_servers", Value::Object(kept))
                        .map_err(|e| ApiError::new(500, e))?;
                } else {
                    let valid = name.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
                        && name.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c));
                    if !valid {
                        return Err(ApiError::new(400, "A server's name is letters, digits, `_`, `.` and `-`."));
                    }
                    let (argv, pairs) = if data.contains_key("command_line") || data.contains_key("pairs_line") {
                        let (a, p) = workbench::parse_mcp(&s("command_line"), &s("pairs_line"))?;
                        (Some(a), p)
                    } else {
                        let a = data
                            .get("argv")
                            .and_then(Value::as_array)
                            .filter(|a| !a.is_empty() && a.iter().all(Value::is_string))
                            .map(|a| a.iter().map(|v| py::str_of(Some(v))).collect::<Vec<_>>());
                        let p: Obj = data
                            .get("pairs")
                            .and_then(Value::as_object)
                            .map(|o| {
                                o.iter().filter(|(_, v)| v.is_string()).map(|(k, v)| (k.clone(), v.clone())).collect()
                            })
                            .unwrap_or_default();
                        (a, p)
                    };
                    let url = s("url");
                    let spec = if url.starts_with("http://") || url.starts_with("https://") {
                        let mut o = json!({"url": url});
                        if !pairs.is_empty() {
                            o["headers"] = Value::Object(pairs);
                        }
                        o
                    } else if let Some(argv) = argv {
                        let mut o = json!({"command": argv[0], "args": argv[1..]});
                        if !pairs.is_empty() {
                            o["env"] = Value::Object(pairs);
                        }
                        o
                    } else {
                        return Err(ApiError::new(
                            400,
                            "Give the command that starts the server, or its http(s) address.",
                        ));
                    };
                    let mut all = raw;
                    all.insert(name, spec);
                    session::services::save_setting("mcp_servers", Value::Object(all))
                        .map_err(|e| ApiError::new(500, e))?;
                }
                let cwd = hub.location(&data)?;
                Ok(hub.settings(cwd.as_deref()))
            }
            ["api", "sessions", sid, action] => self.session_post(sid, action, &data),
            _ => Err(ApiError::new(404, "Not found.")),
        }
    }

    fn session_post(&self, sid: &str, action: &str, data: &Obj) -> Result<Value> {
        let hub = &self.hub;
        let c = hub.controller(sid)?;
        let s = |k: &str| py::str_or_empty(data.get(k));
        let int = |k: &str| data.get(k).and_then(py::int_of).unwrap_or(-1);
        match action {
            "file-action" => {
                let path = linked_file(&c, &s("path"))?;
                let editor = if s("editor").is_empty() { "code".into() } else { s("editor") };
                linked_file_action(&path, &s("action"), "", &editor)?;
                Ok(json!({"ok": true}))
            }
            "message" => {
                use base64::Engine;
                let mut images: control::Images = Vec::new();
                for img in data.get("images").and_then(Value::as_array).into_iter().flatten().take(control::IMAGES_MAX)
                {
                    let raw = base64::engine::general_purpose::STANDARD
                        .decode(py::str_or_empty(img.get("data")))
                        .map_err(|_| ApiError::new(400, "An image could not be read."))?;
                    let name = img
                        .get("name")
                        .filter(|n| py::truthy(Some(n)))
                        .map_or_else(|| "image".into(), |n| py::str_of(Some(n)));
                    if raw.len() > IMAGE_MAX {
                        return Err(ApiError::new(413, format!("{name} is larger than 4 MB.")));
                    }
                    images.push((name, raw));
                }
                images.extend(hub.pictures(&c, data.get("pictures"))?); // kept with the session: sent once more
                images.truncate(control::IMAGES_MAX);
                let mode = if data.contains_key("mode") { s("mode") } else { "steer".into() };
                if mode != "steer" && mode != "queue" {
                    return Err(ApiError::new(400, "Message mode must be steer or queue."));
                }
                let text = hub.expand(&c, &s("text"));
                Ok(json!({"result": c.send(&text, images, &mode)?}))
            }
            "shell" => Ok(c.shell(&s("command"), data.get("share") != Some(&json!(false)))?),
            "revert-files" => {
                let paths: Vec<String> = data
                    .get("paths")
                    .and_then(Value::as_array)
                    .filter(|a| !a.is_empty() && a.iter().all(Value::is_string))
                    .map(|a| a.iter().map(|v| py::str_of(Some(v))).collect())
                    .ok_or_else(|| ApiError::new(400, "Choose the files to put back."))?;
                Ok(c.revert_files(&paths)?)
            }
            "put-back" | "undo" => {
                hub.workbench.idle_folder(hub, &c.workdir(), false)?;
                let mut done = if action == "undo" { c.undo()? } else { c.put_back()? };
                done["state"] = c.state();
                Ok(done)
            }
            "rewind" => {
                c.idle()?;
                let what = s("what");
                if (what == "code" || what == "both") && hub.workbench.idle_folder(hub, &c.workdir(), false).is_err() {
                    return Err(ApiError::code(
                        409,
                        "Another conversation is working in this folder. Uncheck ‘Revert file changes’ to undo the \
                                                    conversation only, or stop that conversation first.",
                        "folder_busy",
                    ));
                }
                let n = int("n");
                let asked: Option<Value> = history(&c.dir)
                    .into_iter()
                    .find(|e| e["type"] == "user" && e.get("n").and_then(py::int_of) == Some(n));
                let mut done = c.rewind(n, &what, data.get("force") == Some(&json!(true)))?;
                // the message's images, for the input (or to send again): they stay in the session's folder
                let pictures = if py::truthy(done.get("conversation")) {
                    asked.and_then(|a| a.get("pictures").cloned()).unwrap_or(json!([]))
                } else {
                    json!([])
                };
                done["pictures"] = pictures;
                done["state"] = c.state();
                done["history"] = json!(history(&c.dir));
                Ok(done)
            }
            "flag" => {
                let name = s("name");
                if name != "pinned" && name != "archived" {
                    return Err(ApiError::new(400, "A session is pinned or archived."));
                }
                hub.flag(sid, &name, py::truthy(data.get("on")))?;
                Ok(json!({"state": c.state()}))
            }
            "branch" => Ok(json!({"id": c.branch(int("n"))?.file_name().map(|n| n.to_string_lossy().into_owned())})),
            "delete" => {
                hub.remove(sid)?;
                Ok(json!({"ok": true}))
            }
            "interrupt" => {
                c.interrupt();
                Ok(json!({"ok": true}))
            }
            "unqueue" => {
                c.unqueue(&s("text"), &s("queue_id"))?;
                Ok(json!({"state": c.state()}))
            }
            "suggestion" => Ok(c.suggest(&s("turn"), data.get("cancel") == Some(&json!(true)))),
            "config" => {
                c.configure(&s("key"), data.get("value").cloned().unwrap_or(Value::Null))?;
                Ok(json!({"state": c.state()}))
            }
            "title" => {
                let title: String =
                    s("title").split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect();
                session::set_title(&c.dir, &title).map_err(|e| ApiError::new(500, e))?;
                let state = c.state();
                c.emit(json!({"type": "title", "title": state.get("title").cloned().unwrap_or(json!(""))})); // the other tabs
                Ok(json!({"state": state}))
            }
            _ => Err(ApiError::new(404, "Not found.")),
        }
    }
}

/// `urllib.parse.quote(s, safe="")`.
fn quote(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"_.-~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// Server-sent events: the session's state first, then any missed buffered events (Last-Event-ID), then live.
fn events(c: &Arc<Controller>, after: Option<u64>, conn: &mut Conn) {
    let (tx, rx) = std::sync::mpsc::channel::<Value>();
    let tx = Mutex::new(tx);
    let (id, missed, state, hello_seq) = c.listen_from(
        after,
        Box::new(move |e: &Value| {
            let _ = lock(&tx).send(e.clone());
        }),
    );
    let mut stream = conn.stream("text/event-stream; charset=utf-8");
    let mut pending: Vec<Value> =
        vec![json!({"type": "hello", "state": state, "resumed": missed.is_some(), "seq": hello_seq})];
    pending.extend(missed.unwrap_or_default());
    let mut pending = pending.into_iter();
    loop {
        let event = match pending.next() {
            Some(e) => Some(e),
            None => match rx.recv_timeout(std::time::Duration::from_secs(PING_S)) {
                Ok(e) => Some(e),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                Err(_) => break,
            },
        };
        let data = match event {
            Some(e) => {
                let eid = e.get("seq").map(|s| format!("id: {}\n", py::str_of(Some(s)))).unwrap_or_default();
                format!("{eid}data: {}\n\n", py::dumps(&e, false))
            }
            None => ": ping\n\n".to_string(),
        };
        if !stream.write(&data) {
            break;
        }
    }
    c.unlisten(id);
}

/// Start a server for `cwd` on `port` (0: any free one): the hub and the address the page is opened at.
pub fn serve(cwd: &Path, port: u16) -> std::io::Result<(Arc<Hub>, http::Server)> {
    let hub = Hub::new(cwd);
    let web = Arc::new(Web { hub: Arc::clone(&hub) });
    let server = http::Server::start(port, Arc::new(move |req: &Request, conn: &mut Conn| web.handle(req, conn)))?;
    *lock(&hub.port) = server.port();
    Ok((hub, server))
}

/// The address that opens the page with the token.
pub fn address(hub: &Hub) -> String {
    format!("http://127.0.0.1:{}/?token={}", *lock(&hub.port), hub.token)
}

/// An address to open a browser with: a one-use login, not the token, because a launcher's arguments are visible to
/// the machine's other users (F-10).
pub fn login_address(hub: &Hub) -> String {
    format!("http://127.0.0.1:{}/?login={}", *lock(&hub.port), hub.issue_login())
}
