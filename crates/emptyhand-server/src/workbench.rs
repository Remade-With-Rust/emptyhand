//! What the page does around a conversation that is not the conversation: the Git panel, the file tree, integrated
//! terminals, project scripts, the trash and the workspaces, skills, the advanced settings, service health. A port of
//! Freehand's `workbench.py`, `gitflow.py` and `terminals.py` (v0.1.5). Integrated terminals run here on Windows too
//! (ConPTY through portable-pty), where upstream has none.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use emptyhand_api::{Obj, Value, json, py};
use emptyhand_session as session;

use crate::Hub;

#[derive(Debug)]
pub struct WorkbenchError {
    pub message: String,
    pub status: u16,
    pub code: String,
}

impl WorkbenchError {
    pub fn new(message: impl Into<String>, status: u16) -> Self {
        Self { message: message.into(), status, code: "workbench".into() }
    }
}

pub type Result<T> = std::result::Result<T, WorkbenchError>;

pub fn require(condition: bool, message: &str, status: u16) -> Result<()> {
    if condition { Ok(()) } else { Err(WorkbenchError::new(message, status)) }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn home() -> PathBuf {
    emptyhand_core::home::home()
}

fn canon(p: &Path) -> PathBuf {
    crate::strip_unc(p.canonicalize().unwrap_or_else(|_| p.to_path_buf()))
}

fn read_json(path: &Path) -> Obj {
    std::fs::read(path)
        .ok()
        .and_then(|r| serde_json::from_slice::<Value>(&r).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

/// `raw` under `root`, refusing anything that resolves outside it.
pub fn inside(root: &Path, raw: &str, exists: bool) -> Result<PathBuf> {
    require(!raw.chars().any(|c| (c as u32) < 32), "Invalid path.", 400)?;
    let root = canon(root);
    let joined = root.join(if raw.is_empty() { "." } else { raw });
    let path = if joined.exists() { canon(&joined) } else { normalize(&joined) };
    require(path == root || path.starts_with(&root), "That path is outside this working folder.", 403)?;
    require(!exists || path.exists(), "That path no longer exists.", 404)?;
    Ok(path)
}

fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

fn inventory(root: &Path) -> (u64, u64, bool) {
    let (mut size, mut count) = (0u64, 0u64);
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.filter_map(|e| e.ok()) {
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                stack.push(e.path());
            } else if let Ok(m) = e.metadata() {
                size += m.len();
                count += 1;
                if count >= 200_000 {
                    return (size, count, true);
                }
            }
        }
    }
    (size, count, false)
}

fn all_records(trash: bool) -> Vec<Obj> {
    let root = home().join(if trash { "trash" } else { "sessions" });
    let Ok(rd) = std::fs::read_dir(&root) else { return Vec::new() };
    rd.filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir() && !p.is_symlink() && p.join("session.json").is_file())
        .filter_map(|p| {
            let mut s = session::info(&p)?;
            s.insert("id".into(), json!(p.file_name().map(|n| n.to_string_lossy().into_owned())));
            s.insert("trash".into(), json!(trash));
            s.insert("dir".into(), json!(p.to_string_lossy()));
            Some(s)
        })
        .collect()
}

fn record_cwd(s: &Obj) -> PathBuf {
    canon(Path::new(&s.get("cwd").filter(|c| py::truthy(Some(c))).map_or_else(|| "/".into(), |c| py::str_of(Some(c)))))
}

/// Run a program with Git's environment kept out (and its prompts off); its output, or what it said went wrong.
pub fn run(cwd: &Path, args: &[&str], timeout_s: u64) -> Result<String> {
    let mut cmd = std::process::Command::new(args[0]);
    cmd.args(&args[1..])
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    for (k, _) in std::env::vars() {
        if k.starts_with("GIT_") {
            cmd.env_remove(k);
        }
    }
    cmd.env("GIT_LITERAL_PATHSPECS", "1").env("GIT_TERMINAL_PROMPT", "0");
    let mut child =
        cmd.spawn().map_err(|_| WorkbenchError::new(format!("Could not start {}. Is it installed?", args[0]), 409))?;
    let (mut out, mut errs) = (child.stdout.take(), child.stderr.take());
    let reader = std::thread::spawn(move || {
        let mut s = Vec::new();
        if let Some(o) = out.as_mut() {
            let _ = o.read_to_end(&mut s);
        }
        s
    });
    let err_reader = std::thread::spawn(move || {
        let mut s = Vec::new();
        if let Some(e) = errs.as_mut() {
            let _ = e.read_to_end(&mut s);
        }
        s
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout_s);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10))
            }
            _ => {
                let _ = child.kill();
                return Err(WorkbenchError::new(
                    "The operation timed out. Check the terminal before trying it again.",
                    409,
                ));
            }
        }
    };
    let stdout = String::from_utf8_lossy(&reader.join().unwrap_or_default()).into_owned();
    let stderr = String::from_utf8_lossy(&err_reader.join().unwrap_or_default()).into_owned();
    if !status.success() {
        let said = if !stderr.is_empty() {
            stderr
        } else if !stdout.is_empty() {
            stdout
        } else {
            "The operation failed.".into()
        };
        return Err(WorkbenchError::new(py::last_chars(&said, 4000), 409));
    }
    Ok(py::take_chars(&stdout, 1_000_000).to_string())
}

pub fn git(cwd: &Path, args: &[&str]) -> Result<String> {
    git_t(cwd, args, 20)
}

pub fn git_t(cwd: &Path, args: &[&str], timeout_s: u64) -> Result<String> {
    // session::git_command's program AND its arguments: they keep a repository's own .git/config from naming a
    // command git would run (core.fsmonitor), and opening a folder must not run code from it
    let base = session::git_command();
    let program = base.get_program().to_string_lossy().into_owned();
    let fixed: Vec<String> = base.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    let mut all: Vec<&str> = vec![&program];
    all.extend(fixed.iter().map(String::as_str));
    all.extend(["-c", "credential.interactive=false"]);
    all.extend_from_slice(args);
    run(cwd, &all, timeout_s)
}

fn try_git(root: &Path, args: &[&str]) -> String {
    git(root, args).map(|s| s.trim().to_string()).unwrap_or_default()
}

/// Allow a resolved reply file only in another live, registered worktree of cwd's repository.
pub fn in_related_worktree(cwd: &Path, path: &Path) -> bool {
    let identity = |folder: &Path| -> Option<(PathBuf, PathBuf)> {
        let out = git_t(folder, &["rev-parse", "--show-toplevel", "--git-common-dir"], 2).ok()?;
        let lines: Vec<&str> = out.lines().collect();
        (lines.len() == 2 && lines.iter().all(|l| !l.is_empty()))
            .then(|| (canon(&folder.join(lines[0])), canon(&folder.join(lines[1]))))
    };
    let Ok(listing) = git_t(cwd, &["worktree", "list", "--porcelain", "-z"], 2) else { return false };
    // NUL framing preserves spaces, quotes and Unicode; truncated output must not grant access.
    if !listing.ends_with("\0\0") {
        return false;
    }
    for block in listing.split("\0\0") {
        let fields: BTreeMap<&str, &str> = block.split('\0').map(|f| f.split_once(' ').unwrap_or((f, ""))).collect();
        let Some(raw) = fields.get("worktree").filter(|r| !r.is_empty()) else { continue };
        if fields.contains_key("bare") || fields.contains_key("prunable") {
            continue;
        }
        let root = canon(Path::new(raw));
        if !path.starts_with(&root) || path == root {
            continue;
        }
        let Some(source) = identity(cwd) else { continue };
        if root == source.0 {
            continue;
        }
        // A stale registration or a replaced/symlinked directory is not an authorization.
        return identity(&root) == Some((root.clone(), source.1));
    }
    false
}

pub fn git_root(cwd: &Path) -> Result<PathBuf> {
    Ok(canon(Path::new(git(cwd, &["rev-parse", "--show-toplevel"])?.trim())))
}

pub fn git_status(cwd: &Path) -> Result<Value> {
    let root = git_root(cwd)?;
    let raw = git(&root, &["status", "--porcelain=v1", "-z", "--untracked-files=normal"])?;
    let mut fields: std::collections::VecDeque<&str> = raw.split('\0').collect();
    let mut rows = Vec::new();
    while let Some(row) = fields.pop_front() {
        if row.len() < 3 {
            continue;
        }
        let (x, y) = (&row[0..1], &row[1..2]);
        let old = if "RC".contains(x) || "RC".contains(y) { fields.pop_front().map(String::from) } else { None };
        rows.push(json!({"index": x, "worktree": y, "path": &row[3..], "from": old}));
    }
    let branch = git(&root, &["branch", "--show-current"])?.trim().to_string();
    let branches: Vec<String> =
        git(&root, &["for-each-ref", "--format=%(refname:short)", "refs/heads"])?.lines().map(String::from).collect();
    let mut worktrees = Vec::new();
    for block in git(&root, &["worktree", "list", "--porcelain"])?.trim().split("\n\n") {
        let entry: Obj = block
            .lines()
            .map(|l| {
                let (k, v) = l.split_once(' ').unwrap_or((l, ""));
                (k.to_string(), json!(v))
            })
            .collect();
        if py::truthy(entry.get("worktree")) {
            worktrees.push(Value::Object(entry));
        }
    }
    let log = if branches.is_empty() {
        String::new()
    } else {
        git(&root, &["log", "-30", "--format=%h%x09%an%x09%ar%x09%s"]).unwrap_or_default()
    };
    let (mut upstream, mut ahead, mut behind) = (String::new(), 0, 0);
    if let Ok(u) = git(&root, &["rev-parse", "--abbrev-ref", "@{upstream}"]) {
        upstream = u.trim().to_string();
        if let Ok(c) = git(&root, &["rev-list", "--left-right", "--count", "HEAD...@{upstream}"]) {
            let n: Vec<i64> = c.split_whitespace().filter_map(|x| x.parse().ok()).collect();
            if n.len() == 2 {
                (ahead, behind) = (n[0], n[1]);
            }
        }
    }
    Ok(json!({"root": root.to_string_lossy(), "branch": branch, "branches": branches, "files": rows, "log": log,
              "upstream": upstream, "ahead": ahead, "behind": behind, "worktrees": worktrees,
              "remotes": git(&root, &["remote"])?.lines().collect::<Vec<_>>(),
              "stashes": git(&root, &["stash", "list"])?.lines().collect::<Vec<_>>()}))
}

pub fn endpoint(value: Option<&Value>) -> Result<String> {
    let v = value.and_then(Value::as_str).ok_or_else(|| WorkbenchError::new("An endpoint must be a URL.", 400))?;
    let bad = "Use an http(s) endpoint without credentials, query parameters or fragments.";
    let (scheme, rest) = v.split_once("://").ok_or_else(|| WorkbenchError::new(bad, 400))?;
    let host_port = rest.split('/').next().unwrap_or("");
    require(
        (scheme == "http" || scheme == "https")
            && !host_port.is_empty()
            && !host_port.contains('@')
            && !v.contains('?')
            && !v.contains('#'),
        bad,
        400,
    )?;
    let host = if host_port.starts_with('[') {
        host_port.split(']').next().unwrap_or("").trim_start_matches('[')
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    require(
        scheme == "https" || matches!(host, "127.0.0.1" | "localhost" | "::1"),
        "Remote endpoints must use HTTPS. HTTP is allowed only on loopback.",
        400,
    )?;
    Ok(v.trim_end_matches('/').to_string())
}

pub fn parse_mcp(command: &str, pairs: &str) -> Result<(Vec<String>, Obj)> {
    let argv =
        shlex::split(command).ok_or_else(|| WorkbenchError::new("Check the quotes: No closing quotation", 400))?;
    let entries =
        shlex::split(pairs).ok_or_else(|| WorkbenchError::new("Check the quotes: No closing quotation", 400))?;
    require(
        entries.iter().all(|e| e.split_once('=').is_some_and(|(k, _)| !k.is_empty())),
        "Use NAME=VALUE for each entry.",
        400,
    )?;
    Ok((argv, entries.iter().filter_map(|e| e.split_once('=')).map(|(k, v)| (k.to_string(), json!(v))).collect()))
}

/// The person's own commands for a project (Run in the header), from their settings, never from the repository.
pub fn scripts(project: Option<&str>) -> Vec<Value> {
    let saved = session::load_settings().get("project_scripts").and_then(Value::as_object).cloned().unwrap_or_default();
    project
        .and_then(|p| saved.get(p))
        .and_then(Value::as_array)
        .map(|a| a.iter().filter(|i| i.is_object()).cloned().collect())
        .unwrap_or_default()
}

pub fn save_scripts(project: &str, items: Option<&Value>) -> Result<Vec<Value>> {
    let items = items
        .and_then(Value::as_array)
        .filter(|a| a.len() <= 30)
        .ok_or_else(|| WorkbenchError::new("Save up to 30 scripts.", 400))?;
    let mut clean = Vec::new();
    for item in items {
        require(item.is_object(), "Invalid script.", 400)?;
        let name = py::str_or_empty(item.get("name")).trim().to_string();
        let command = py::str_or_empty(item.get("command")).trim().to_string();
        require(
            !name.is_empty()
                && !command.is_empty()
                && name.chars().count() <= 60
                && command.chars().count() <= 4000
                && !command.contains('\n'),
            "Each script needs a name (up to 60 characters) and one command line.",
            400,
        )?;
        clean.push(json!({"name": name, "command": command, "setup": py::truthy(item.get("setup"))}));
    }
    let mut saved =
        session::load_settings().get("project_scripts").and_then(Value::as_object).cloned().unwrap_or_default();
    if clean.is_empty() {
        saved.remove(project);
    } else {
        saved.insert(project.into(), json!(clean));
    }
    session::services::save_setting("project_scripts", Value::Object(saved))
        .map_err(|e| WorkbenchError::new(e, 500))?;
    Ok(clean)
}

pub const ADVANCED: &[&str] = &[
    "provider",
    "model",
    "api_base",
    "api_key_env",
    "auth",
    "reasoning_effort",
    "gateway",
    "request_extra",
    "bash_timeout_s",
    "retry_budget_s",
    "shell_environment_policy",
    "request_max_retries",
    "stream_max_retries",
    "unbounded_connection_retries",
    "stream_idle_timeout_ms",
    "compaction",
    "context_window",
    "max_output_tokens",
    "model_options",
    "service_tier",
];

fn env_name(v: &str) -> bool {
    v.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

pub fn validate_advanced(values: &Obj) -> Result<()> {
    for (key, value) in values {
        if value.is_null() {
            continue;
        }
        let int = value.as_i64().filter(|_| value.is_i64() || value.is_u64());
        match key.as_str() {
            "compaction" => {
                emptyhand_core::compaction::validate(Some(value)).map_err(|e| WorkbenchError::new(e, 400))?;
            }
            "api_base" => {
                endpoint(Some(value))?;
            }
            "gateway" => {
                let g = value
                    .as_object()
                    .filter(|g| {
                        g.keys().all(|k| {
                            ["api_base", "api_key_env", "accounts", "anthropic_api_base"].contains(&k.as_str())
                        })
                    })
                    .ok_or_else(|| {
                        WorkbenchError::new(
                            "Gateway uses api_base, api_key_env, accounts and optional anthropic_api_base.",
                            400,
                        )
                    })?;
                endpoint(g.get("api_base"))?;
                if g.contains_key("anthropic_api_base") {
                    endpoint(g.get("anthropic_api_base"))?;
                }
                let accounts = g.get("accounts").cloned().unwrap_or(json!({}));
                require(
                    accounts.as_object().is_some_and(|a| a.len() <= 100 && a.values().all(Value::is_string)),
                    "Gateway accounts must map model prefixes to account names.",
                    400,
                )?;
                let key_env = g.get("api_key_env").and_then(Value::as_str).unwrap_or("OPENAI_API_KEY");
                require(env_name(key_env), "Choose the environment variable containing the gateway key.", 400)?;
            }
            "provider" => require(
                value.as_str().is_some_and(|p| emptyhand_providers::get(Some(p)).is_ok()),
                "Unknown provider.",
                400,
            )?,
            "auth" => require(
                value.as_str().is_some_and(|a| ["auto", "chatgpt", "api_key", "google", "none"].contains(&a)),
                "Unknown authentication method.",
                400,
            )?,
            "api_key_env" => require(
                value.as_str().is_some_and(env_name),
                "Choose the environment variable containing the API key.",
                400,
            )?,
            "service_tier" => require(
                value
                    .as_str()
                    .is_some_and(|v| !v.is_empty() && v.chars().count() <= 100 && !v.chars().any(char::is_whitespace)),
                "Service tier must be a nonempty name, or null to leave it unspecified.",
                400,
            )?,
            "context_window" | "max_output_tokens" => require(
                int.is_some_and(|i| (1..=100_000_000).contains(&i)),
                &format!("Invalid {key} token limit."),
                400,
            )?,
            "model_options" => {
                let o = value
                    .as_object()
                    .filter(|o| o.len() <= 200)
                    .ok_or_else(|| WorkbenchError::new("Model options must be an object of model IDs.", 400))?;
                for (model, options) in o {
                    let opts = options
                        .as_object()
                        .filter(|op| {
                            !model.is_empty()
                                && model.chars().count() <= 1000
                                && op.keys().all(|k| {
                                    [
                                        "context_window",
                                        "max_output_tokens",
                                        "reasoning_effort",
                                        "request_extra",
                                        "service_tier",
                                    ]
                                    .contains(&k.as_str())
                                })
                        })
                        .ok_or_else(|| WorkbenchError::new("Invalid model options.", 400))?;
                    validate_advanced(opts)?;
                }
            }
            "request_extra" | "shell_environment_policy" => {
                require(value.is_object(), &format!("{key} must be a JSON object."), 400)?
            }
            "bash_timeout_s" | "retry_budget_s" => require(
                value.as_f64().is_some_and(|v| (1.0..=86400.0).contains(&v)) && !value.is_boolean(),
                &format!("{key} must be 1–86400 seconds."),
                400,
            )?,
            "request_max_retries" | "stream_max_retries" => {
                require(int.is_some_and(|i| (0..=100).contains(&i)), &format!("{key} must be 0–100 retries."), 400)?
            }
            "stream_idle_timeout_ms" => require(
                int.is_some_and(|i| (1..=86_400_000).contains(&i)),
                &format!("{key} must be 1–86400000 milliseconds."),
                400,
            )?,
            "unbounded_connection_retries" => {
                require(value.is_boolean(), &format!("{key} must be true or false."), 400)?
            }
            _ => require(value.as_str().is_some_and(|v| v.chars().count() <= 1000), &format!("Invalid {key}."), 400)?,
        }
    }
    Ok(())
}

/// Whether a session in `path` holds its lock: another process runs a turn of it.
fn locked(path: &Path) -> bool {
    let Ok(f) = std::fs::File::open(path.join(".state").join("session.lock")) else { return false };
    match f.try_lock_shared() {
        Ok(()) => {
            let _ = f.unlock();
            false
        }
        Err(_) => true,
    }
}

/// The page's saved state (drafts, folds, the sidebar), as the bootstrap script gives it.
pub fn saved_state() -> Value {
    emptyhand_store::ui::UiState::open(&home()).and_then(|u| u.read()).map(Value::Object).unwrap_or(json!({}))
}

// ---- integrated terminals ------------------------------------------------------------------------------------------ //

/// A user-operated PTY. It does not send commands or output to the agent.
pub struct Terminal {
    pub id: String,
    pub owner: String,
    pub cwd: String,
    pub name: String,
    started: f64,
    out: Arc<Mutex<(String, usize)>>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    child: Mutex<Box<dyn portable_pty::Child + Send + Sync>>,
    master: Mutex<Box<dyn portable_pty::MasterPty + Send>>,
}

impl Terminal {
    pub fn start(cwd: &Path, owner: &str) -> Result<Self> {
        use portable_pty::{CommandBuilder, PtySize, native_pty_system};
        let pair = native_pty_system()
            .openpty(PtySize { rows: 30, cols: 100, pixel_width: 0, pixel_height: 0 })
            .map_err(|e| WorkbenchError::new(format!("Could not open a terminal: {e}"), 409))?;
        let shell = if cfg!(windows) {
            emptyhand_core::bash::find_shell()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".into()))
        } else {
            std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".into())
        };
        let mut cmd = CommandBuilder::new(&shell);
        if shell.ends_with("bash") || shell.ends_with("bash.exe") {
            cmd.arg("-l");
        }
        cmd.cwd(cwd);
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| WorkbenchError::new(format!("Could not start {shell}: {e}"), 409))?;
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().map_err(|e| WorkbenchError::new(e.to_string(), 409))?;
        let writer: Arc<Mutex<Box<dyn Write + Send>>> =
            Arc::new(Mutex::new(pair.master.take_writer().map_err(|e| WorkbenchError::new(e.to_string(), 409))?));
        let out = Arc::new(Mutex::new((String::new(), 0usize)));
        let o = Arc::clone(&out);
        let answer = Arc::clone(&writer);
        let _ = std::thread::Builder::new().name("emptyhand-terminal".into()).spawn(move || {
            let mut buf = [0u8; 16384];
            let mut pending: Vec<u8> = Vec::new();
            loop {
                let n = match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                pending.extend_from_slice(&buf[..n]);
                let cut = match std::str::from_utf8(&pending) {
                    Ok(_) => pending.len(),
                    Err(e) => e.valid_up_to(),
                };
                let mut text = String::from_utf8_lossy(&pending[..cut]).into_owned();
                pending.drain(..cut);
                // ConPTY asks where the cursor is before it shows anything, and waits for the answer: given here, and
                // kept from the page, so the terminal there does not answer it a second time.
                if text.contains("\x1b[6n") {
                    let mut w = lock(&answer);
                    let _ = w.write_all(b"\x1b[1;1R").and_then(|_| w.flush());
                    text = text.replace("\x1b[6n", "");
                }
                let mut g = lock(&o);
                g.0.push_str(&text);
                let len = g.0.chars().count();
                if len > 1_000_000 {
                    let drop_n = len - 1_000_000;
                    let at = g.0.char_indices().nth(drop_n).map_or(g.0.len(), |(i, _)| i);
                    g.0.drain(..at);
                    g.1 += drop_n;
                }
            }
        });
        Ok(Self {
            id: uuid::Uuid::new_v4().simple().to_string(),
            owner: owner.into(),
            cwd: cwd.to_string_lossy().into_owned(),
            name: String::new(),
            started: emptyhand_core::agent::now(),
            out,
            writer,
            child: Mutex::new(child),
            master: Mutex::new(pair.master),
        })
    }

    pub fn exit(&self) -> Option<u32> {
        lock(&self.child).try_wait().ok().flatten().map(|s| s.exit_code())
    }

    pub fn running(&self) -> bool {
        self.exit().is_none()
    }

    pub fn read(&self, after: usize) -> Value {
        let g = lock(&self.out);
        let skip = after.saturating_sub(g.1);
        let output: String = g.0.chars().skip(skip).collect();
        json!({"id": self.id, "cwd": self.cwd, "owner": self.owner, "started": self.started, "name": self.name,
               "output": output, "reset": after < g.1, "cursor": g.1 + g.0.chars().count(), "exit": self.exit()})
    }

    pub fn write(&self, text: &str) -> Result<()> {
        require(self.running(), "This terminal has exited. Start a new terminal.", 400)?;
        require(text.len() <= 65536, "Terminal input is limited to 64 KB.", 400)?;
        let mut w = lock(&self.writer);
        w.write_all(text.as_bytes())
            .and_then(|_| w.flush())
            .map_err(|_| WorkbenchError::new("This terminal has closed.", 400))
    }

    pub fn resize(&self, rows: i64, cols: i64) {
        if self.running() {
            let size = portable_pty::PtySize {
                rows: rows.clamp(2, 200) as u16,
                cols: cols.clamp(10, 500) as u16,
                pixel_width: 0,
                pixel_height: 0,
            };
            let _ = lock(&self.master).resize(size);
        }
    }

    pub fn close(&self) {
        if self.running() {
            let _ = lock(&self.child).kill();
        }
    }
}

// ---- the workbench ----------------------------------------------------------------------------------------------------- //

#[derive(Default)]
pub struct Workbench {
    pub terminals: Mutex<BTreeMap<String, Arc<Terminal>>>,
    started: std::sync::OnceLock<f64>,
    busy: Mutex<()>,
}

impl Workbench {
    fn started(&self) -> f64 {
        *self.started.get_or_init(emptyhand_core::agent::now)
    }

    pub fn terminals_running(&self) -> bool {
        lock(&self.terminals).values().any(|t| t.running())
    }

    pub fn owned_terminals_running(&self, sid: &str) -> bool {
        lock(&self.terminals).values().any(|t| t.owner == sid && t.running())
    }

    pub fn forget_terminals(&self, sid: &str) {
        lock(&self.terminals).retain(|_, t| t.owner != sid);
    }

    pub fn close(&self) {
        for t in lock(&self.terminals).values() {
            t.close();
        }
    }

    pub fn config_problem() -> Option<String> {
        session::read_settings().err()
    }

    fn context(&self, hub: &Hub, data: &Obj) -> Result<(Arc<emptyhand_control::control::Controller>, PathBuf)> {
        let sid = py::str_or_empty(data.get("session"));
        require(!sid.is_empty(), "Open or create a conversation first.", 409)?;
        let c = hub.controller(&sid).map_err(|e| WorkbenchError {
            message: py::str_or_empty(e.payload.get("error")),
            status: e.status,
            code: "workbench".into(),
        })?;
        let cwd = canon(&c.workdir());
        require(
            cwd.is_dir(),
            "The working folder is missing. Restore it or start a conversation in another folder.",
            409,
        )?;
        Ok((c, cwd))
    }

    /// A conversation's folder and project, or, before there is a conversation, a project of the sidebar.
    fn place(&self, hub: &Hub, data: &Obj) -> Result<(PathBuf, Option<String>)> {
        if py::truthy(data.get("session")) {
            let (c, cwd) = self.context(hub, data)?;
            return Ok((cwd, session::info(&c.dir).and_then(|i| crate::project_of(&i))));
        }
        let raw = py::str_or_empty(data.get("folder"));
        require(!raw.is_empty(), "Choose a project first.", 409)?;
        let folder = canon(Path::new(&raw));
        let listed: Vec<PathBuf> = hub
            .projects(Some(&hub.cwd), usize::MAX, &[], None)
            .iter()
            .map(|p| canon(Path::new(&py::str_or_empty(p.get("path")))))
            .collect();
        require(listed.contains(&folder) && folder.is_dir(), "That folder is not a project of the sidebar.", 404)?;
        let s = folder.to_string_lossy().into_owned();
        Ok((folder, Some(s)))
    }

    /// Refused while a conversation works in `cwd` (here or in another process), or a terminal there runs.
    pub fn idle_folder(&self, hub: &Hub, cwd: &Path, terminals: bool) -> Result<()> {
        let cwd = canon(cwd);
        if terminals {
            require(
                !lock(&self.terminals).values().any(|t| canon(Path::new(&t.cwd)) == cwd && t.running()),
                "Close terminals in this working folder before moving or removing it.",
                409,
            )?;
        }
        let controllers: Vec<_> = lock(&hub.controllers).values().cloned().collect();
        for c in controllers {
            if canon(&c.workdir()) == cwd {
                require(!c.busy(), "This waits until the model is done.", 409)?;
            }
        }
        for record in all_records(false) {
            if record_cwd(&record) == cwd {
                require(
                    !locked(Path::new(&py::str_or_empty(record.get("dir")))),
                    "A session is working in this folder.",
                    409,
                )?;
            }
        }
        Ok(())
    }

    pub fn get(&self, hub: &Hub, action: &str, data: &Obj) -> crate::Result<Value> {
        Ok(self.get_inner(hub, action, data)?)
    }

    fn get_inner(&self, hub: &Hub, action: &str, data: &Obj) -> Result<Value> {
        let s = |k: &str| py::str_or_empty(data.get(k));
        match action {
            "connections" => return Ok(json!({"connections": [], "active": null})),
            "state" => return Ok(saved_state()),
            "health" => {
                let problem = Self::config_problem();
                return Ok(
                    json!({"version": crate::VERSION, "pid": std::process::id(), "started": self.started(), "busy": hub.busy(),
                                 "build": *lock(&hub.build), "home": home().to_string_lossy(), "git": session::git_command().arg("--version").output().is_ok(),
                                 "disk_free": null, "ui_bytes": emptyhand_store::ui::UiState::size(&home()), "terminals": lock(&self.terminals).len(),
                                 "config_ok": problem.is_none(), "config_error": problem}),
                );
            }
            "trash" => {
                let items: Vec<Value> = all_records(true).iter().map(|s| json!({"id": s.get("id"), "title": s.get("title"), "cwd": s.get("cwd"), "updated": s.get("updated")})).collect();
                return Ok(json!({"items": items}));
            }
            "workspaces" => {
                let records: Vec<Obj> = all_records(false).into_iter().chain(all_records(true)).collect();
                let mut rows = Vec::new();
                let root = home().join("workspaces");
                let mut paths: Vec<PathBuf> = std::fs::read_dir(&root)
                    .map(|r| r.filter_map(|e| e.ok()).map(|e| e.path()).collect())
                    .unwrap_or_default();
                paths.sort();
                for path in paths {
                    if !path.is_dir() || path.is_symlink() {
                        continue;
                    }
                    let (size, count, cut) = inventory(&path);
                    let owners: Vec<Value> = records
                        .iter()
                        .filter(|r| record_cwd(r) == canon(&path))
                        .map(|r| json!({"id": r.get("id"), "title": r.get("title"), "trash": r.get("trash")}))
                        .collect();
                    rows.push(json!({"id": path.file_name().map(|n| n.to_string_lossy().into_owned()), "path": path.to_string_lossy(),
                                     "bytes": size, "files": count, "partial": cut, "owners": owners}));
                }
                return Ok(json!({"items": rows, "free": null}));
            }
            "usage" | "tasks" => {
                let saved = saved_state();
                let seen: Obj = saved
                    .get("emptyhand.seen")
                    .and_then(Value::as_str)
                    .and_then(|t| serde_json::from_str::<Value>(t).ok())
                    .and_then(|v| v.as_object().cloned())
                    .unwrap_or_default();
                let mut rows = Vec::new();
                for s in hub.listed_sessions() {
                    let mut row = hub.row(&s);
                    let meta = s.get("meta").and_then(Value::as_object).cloned().unwrap_or_default();
                    let id = py::str_or_empty(row.get("id"));
                    let dir = session::sessions_dir().join(&id);
                    let busy = py::truthy(row.get("busy")) || locked(&dir);
                    row["busy"] = json!(busy);
                    let ended = read_json(&dir.join(".state").join("workbench.json"));
                    let outcome = ended.get("outcome").filter(|o| py::truthy(Some(o))).map(|o| py::str_of(Some(o)));
                    let mut state = outcome.clone().unwrap_or_else(|| py::str_or_empty(meta.get("status")));
                    if !busy && meta.get("status").and_then(Value::as_str) == Some("running") {
                        state = "interrupted".into();
                    }
                    let config = read_json(&dir.join("config.json"));
                    let service = emptyhand_control::uitext::service_text(&config);
                    row["updated"] = s.get("updated").cloned().unwrap_or(Value::Null);
                    row["cost"] = meta.get("cost_usd").cloned().unwrap_or(json!(0));
                    row["cost_known"] = meta.get("cost_known").cloned().unwrap_or(json!(true));
                    row["model"] = config.get("model").cloned().unwrap_or(json!(""));
                    row["service"] = json!(service);
                    row["plan"] = json!(false);
                    row["input"] = meta.get("input_tokens").cloned().unwrap_or(json!(0));
                    row["output"] = meta.get("output_tokens").cloned().unwrap_or(json!(0));
                    row["seen"] = seen.get(&id).cloned().unwrap_or(json!(0));
                    row["summary"] = json!(if outcome.as_deref() == Some(state.as_str()) {
                        py::str_or_empty(ended.get("summary"))
                    } else {
                        String::new()
                    });
                    row["status"] = json!(state);
                    if busy {
                        let c = lock(&hub.controllers).get(&id).cloned();
                        let live = c.as_ref().map(|c| c.state()).unwrap_or(json!({}));
                        let since = c
                            .as_ref()
                            .map(|c| c.asked_at())
                            .filter(|a| *a > 0.0)
                            .map(|a| json!(a))
                            .or_else(|| live.get("since").filter(|v| !v.is_null()).cloned())
                            .or_else(|| s.get("asked").cloned())
                            .unwrap_or(json!(s.get("updated")));
                        row["since"] = since;
                        row["doing"] = c.as_ref().filter(|c| c.busy()).and_then(|c| c.doing()).unwrap_or(Value::Null);
                        row["steps"] = live
                            .get("model_calls")
                            .cloned()
                            .or_else(|| meta.get("model_calls").cloned())
                            .unwrap_or(json!(0));
                        row["commands"] = live
                            .get("commands")
                            .cloned()
                            .or_else(|| meta.get("bash_calls").cloned())
                            .unwrap_or(json!(0));
                    }
                    rows.push(row);
                }
                return Ok(
                    json!({"items": rows, "note": "Local session estimates, not a provider bill or remaining subscription quota."}),
                );
            }
            // a service nothing can report on has no row: none is made up
            "limits" => return Ok(json!({"items": []})),
            "model-metadata" => {
                let model = s("model");
                require(model.chars().count() <= 500, "Invalid model ID.", 400)?;
                return Ok(json!({"model": model, "metadata": session::models::model_metadata(&model)}));
            }
            "advanced" => {
                let settings = session::read_settings().map_err(|e| WorkbenchError::new(e, 409))?;
                // Arbitrary request bodies may contain credentials. Only the routing/knob allowlist is returned.
                let values: Obj = settings.into_iter().filter(|(k, _)| ADVANCED.contains(&k.as_str())).collect();
                return Ok(json!({"values": values, "defaults": {"models": {}, "reasoning_effort": "high"},
                                 "providers": ["openai-responses", "openai-chat", "anthropic", "mylodon"]}));
            }
            "skills" => {
                let root = home().join("skills");
                let mut rows = Vec::new();
                let mut dirs: Vec<PathBuf> = std::fs::read_dir(&root)
                    .map(|r| r.filter_map(|e| e.ok()).map(|e| e.path()).collect())
                    .unwrap_or_default();
                dirs.sort();
                for d in dirs {
                    let p = d.join("SKILL.md");
                    if d.is_symlink()
                        || p.is_symlink()
                        || !p.is_file()
                        || std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0) > 1_000_000
                    {
                        continue;
                    }
                    rows.push(json!({"name": d.file_name().map(|n| n.to_string_lossy().into_owned()), "text": std::fs::read_to_string(&p).unwrap_or_default(),
                                     "path": p.to_string_lossy()}));
                }
                return Ok(json!({"items": rows}));
            }
            "git-summary" | "scripts" => {
                let (cwd, project) = self.place(hub, data)?;
                if action == "scripts" {
                    return Ok(json!({"items": scripts(project.as_deref()), "project": project}));
                }
                return Ok(summary(&cwd, s("pr") != "0"));
            }
            _ => {}
        }
        let (c, cwd) = self.context(hub, data)?;
        match action {
            "files" => {
                let base = canon(&if s("root") == "session" { c.dir.clone() } else { cwd.clone() });
                let folder = inside(&base, &s("path"), true)?;
                require(folder.is_dir(), "Select a directory.", 400)?;
                let mut entries: Vec<PathBuf> = std::fs::read_dir(&folder)
                    .map(|r| r.filter_map(|e| e.ok()).map(|e| e.path()).collect())
                    .unwrap_or_default();
                entries.sort_by_key(|p| {
                    (!p.is_dir(), p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default())
                });
                let mut rows = Vec::new();
                for path in entries {
                    if rows.len() >= 2000 {
                        break;
                    }
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    if name == ".git" || !canon(&path).starts_with(&base) {
                        continue;
                    }
                    if let Ok(m) = std::fs::metadata(&path) {
                        let modified = m
                            .modified()
                            .ok()
                            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                            .map_or(0.0, |d| d.as_secs_f64());
                        rows.push(json!({"name": name, "path": path.to_string_lossy(), "directory": m.is_dir(), "bytes": m.len(),
                                         "modified": modified, "symlink": path.is_symlink()}));
                    }
                }
                let cut = rows.len() == 2000;
                Ok(
                    json!({"root": base.to_string_lossy(), "folder": folder.to_string_lossy(), "items": rows, "cut": cut}),
                )
            }
            "git" => git_status(&cwd),
            "git-commit" => {
                let rev = s("commit");
                require(
                    (4..=64).contains(&rev.len()) && rev.bytes().all(|b| b.is_ascii_hexdigit()),
                    "Invalid commit ID.",
                    400,
                )?;
                let patch =
                    git(&git_root(&cwd)?, &["show", "--no-ext-diff", "--no-textconv", "--no-color", &rev, "--"])?;
                Ok(json!({"patch": py::take_chars(&patch, 400_000), "cut": patch.chars().count() > 400_000}))
            }
            "git-diff" => {
                let root = git_root(&cwd)?;
                let target = inside(&root, &s("path"), false)?;
                let path =
                    target.strip_prefix(&root).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_default();
                let path = if path.is_empty() { ".".to_string() } else { path };
                let patch = if s("untracked") == "1" {
                    let file = inside(&root, &path, true)?;
                    require(
                        file.is_file() && std::fs::metadata(&file).map(|m| m.len()).unwrap_or(u64::MAX) <= 1_000_000,
                        "This file is too large to show as a diff.",
                        400,
                    )?;
                    match std::fs::read_to_string(&file) {
                        Ok(t) => t.lines().map(|l| format!("+{l}")).collect::<Vec<_>>().join("\n"),
                        Err(_) => "Binary file. Open the file preview instead.".into(),
                    }
                } else {
                    let mut args = vec!["diff", "--no-ext-diff", "--no-textconv", "--no-color"];
                    if s("staged") == "1" {
                        args.push("--cached");
                    }
                    args.extend(["--", &path]);
                    git(&root, &args)?
                };
                Ok(
                    json!({"patch": py::take_chars(&patch, 400_000), "cut": patch.chars().count() > 400_000, "path": path}),
                )
            }
            "terminals" => {
                let owner = c.dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let after = s("after").parse::<usize>().unwrap_or(0);
                let id = s("id");
                let items: Vec<Value> = lock(&self.terminals)
                    .values()
                    .filter(|t| t.owner == owner && (id.is_empty() || t.id == id))
                    .map(|t| t.read(after))
                    .collect();
                Ok(json!({"items": items}))
            }
            "csv" => {
                let path = inside(&cwd, &s("path"), true)?;
                require(
                    path.is_file() && std::fs::metadata(&path).map(|m| m.len()).unwrap_or(u64::MAX) <= 2_000_000,
                    "CSV preview is limited to 2 MB.",
                    400,
                )?;
                let raw = std::fs::read(&path).map_err(|_| WorkbenchError::new("That path no longer exists.", 404))?;
                let text = std::str::from_utf8(raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw))
                    .map_err(|_| WorkbenchError::new("CSV must be UTF-8 encoded.", 400))?;
                let sep = if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("tsv")) { b'\t' } else { b',' };
                let mut rows: Vec<Vec<String>> = crate::csv_rows_pub(text, sep)
                    .into_iter()
                    .take(1001)
                    .map(|r| r.into_iter().take(100).collect())
                    .collect();
                let cut = rows.len() > 1000;
                rows.truncate(1000);
                Ok(json!({"rows": rows, "cut": cut, "path": path.to_string_lossy()}))
            }
            _ => Err(WorkbenchError::new("Not found.", 404)),
        }
    }

    pub fn post(&self, hub: &Hub, action: &str, data: &Obj) -> crate::Result<Value> {
        if matches!(
            action,
            "state" | "endpoint-key" | "advanced" | "connection" | "connection-models" | "limits-install"
        ) {
            return Ok(self.post_inner(hub, action, data)?);
        }
        let _one = lock(&self.busy);
        Ok(self.post_inner(hub, action, data)?)
    }

    fn post_inner(&self, hub: &Hub, action: &str, data: &Obj) -> Result<Value> {
        let s = |k: &str| py::str_or_empty(data.get(k));
        let confirmed = data.get("confirm") == Some(&json!(true));
        let id_ok = |v: &str| !v.is_empty() && v.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c));
        match action {
            "connection" | "connection-models" => {
                return Err(WorkbenchError::new("Saved connections are managed with `emptyhand login` for now.", 400));
            }
            "limits-install" => {
                return Err(WorkbenchError::new("No usage-limit reader is available for this service.", 400));
            }
            "state" => {
                let changes = data
                    .get("changes")
                    .and_then(Value::as_object)
                    .cloned()
                    .ok_or_else(|| WorkbenchError::new("Invalid UI state patch.", 400))?;
                let seq = data.get("seq").and_then(Value::as_u64).unwrap_or(0);
                emptyhand_store::ui::UiState::open(&home())
                    .and_then(|u| u.patch(&changes, &s("client"), seq))
                    .map_err(|e| WorkbenchError::new(e, 400))?;
                return Ok(json!({"ok": true}));
            }
            "restore" => {
                let name = s("id");
                require(id_ok(&name), "Invalid trash entry.", 400)?;
                let source = inside(&home().join("trash"), &name, true)?;
                require(source.is_dir() && source.join("session.json").is_file(), "Not a session.", 400)?;
                let target = session::sessions_dir().join(&name);
                require(!target.exists(), "A session already has this name; nothing was overwritten.", 409)?;
                let _ = std::fs::remove_file(source.join(session::TRASHED_AT));
                std::fs::rename(&source, &target).map_err(|e| WorkbenchError::new(e.to_string(), 500))?;
                return Ok(json!({"id": name}));
            }
            "cleanup" => {
                let root = canon(&home().join("workspaces"));
                let path = inside(&root, &s("id"), true)?;
                require(path.parent() == Some(root.as_path()) && path.is_dir(), "Select a workspace.", 400)?;
                require(
                    s("confirm") == path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    "Type the workspace ID to confirm removal.",
                    400,
                )?;
                let refs = all_records(false).into_iter().chain(all_records(true)).any(|r| record_cwd(&r) == path);
                require(
                    !refs,
                    "This workspace is still owned by sessions (including Trash). Restore or remove them first.",
                    409,
                )?;
                self.idle_folder(hub, &path, true)?;
                std::fs::remove_dir_all(&path).map_err(|e| WorkbenchError::new(e.to_string(), 500))?;
                return Ok(json!({"ok": true}));
            }
            "purge" => {
                let name = s("id");
                require(id_ok(&name), "Invalid trash entry.", 400)?;
                require(s("confirm") == name, "Type the session ID to permanently delete it.", 400)?;
                let path = inside(&home().join("trash"), &name, true)?;
                require(path.join("session.json").is_file(), "Not a session.", 400)?;
                std::fs::remove_dir_all(&path).map_err(|e| WorkbenchError::new(e.to_string(), 500))?;
                return Ok(json!({"ok": true}));
            }
            "endpoint-key" => {
                let name = s("name");
                require(
                    name.chars().next().is_some_and(|c| c.is_ascii_uppercase() || c == '_')
                        && name.chars().count() <= 101
                        && name.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'),
                    "Use an uppercase environment-variable name, such as CUSTOM_API_KEY.",
                    400,
                )?;
                let key = data.get("key").filter(|k| !k.is_null());
                require(
                    key.is_none_or(|k| k.as_str().is_some_and(|k| !k.trim().is_empty() && k.chars().count() <= 20000)),
                    "Invalid API key.",
                    400,
                )?;
                crate::keys_set(&home(), &name, key.and_then(Value::as_str).map(str::trim))
                    .map_err(|e| WorkbenchError::new(e, 500))?;
                return Ok(json!({"ok": true}));
            }
            "advanced" => {
                let values = data
                    .get("values")
                    .and_then(Value::as_object)
                    .filter(|v| v.keys().all(|k| ADVANCED.contains(&k.as_str())))
                    .cloned()
                    .ok_or_else(|| WorkbenchError::new("Unknown advanced setting.", 400))?;
                require(
                    py::dumps(&Value::Object(values.clone()), true).len() <= 100_000,
                    "Settings are too large.",
                    400,
                )?;
                validate_advanced(&values)?;
                let _held = session::services::settings_lock();
                let mut settings = session::read_settings().map_err(|e| WorkbenchError::new(e, 409))?;
                for (k, v) in values {
                    if v.is_null() {
                        settings.remove(&k);
                    } else {
                        settings.insert(k, v);
                    }
                }
                session::services::sync_connection(&mut settings);
                session::services::write_settings(&settings).map_err(|e| WorkbenchError::new(e, 500))?;
                return Ok(json!({"ok": true}));
            }
            "skill" => {
                let name = s("name");
                require(
                    name.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
                        && name.chars().count() <= 81
                        && name.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c)),
                    "Use letters, numbers, dots, underscores or dashes for the skill name.",
                    400,
                )?;
                let root = home().join("skills");
                let _ = std::fs::create_dir_all(&root);
                let path = inside(&root, &name, false)?;
                require(
                    path.parent() == Some(canon(&root).as_path()) && !path.is_symlink(),
                    "Invalid skill folder.",
                    400,
                )?;
                let target = path.join("SKILL.md");
                require(!target.is_symlink(), "A linked skill cannot be edited here.", 400)?;
                if py::truthy(data.get("remove")) {
                    require(confirmed, "Confirm removal.", 400)?;
                    std::fs::remove_file(&target).map_err(|e| WorkbenchError::new(e.to_string(), 404))?;
                } else {
                    let text = s("text");
                    require(!text.is_empty() && text.len() <= 1_000_000, "Skill text is empty or too large.", 400)?;
                    require(
                        !target.exists() || data.get("replace") == Some(&json!(true)),
                        "This skill exists. Confirm replacement.",
                        409,
                    )?;
                    std::fs::create_dir_all(&path).map_err(|e| WorkbenchError::new(e.to_string(), 500))?;
                    let temp = path.join(".SKILL.md.tmp");
                    std::fs::write(&temp, text)
                        .and_then(|_| std::fs::rename(&temp, &target))
                        .map_err(|e| WorkbenchError::new(e.to_string(), 500))?;
                }
                return Ok(json!({"ok": true}));
            }
            "repair-config" => {
                require(
                    confirmed && Self::config_problem().is_some(),
                    "Only an invalid config can be reset here.",
                    400,
                )?;
                let path = session::settings_path();
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                let backup = path.with_file_name(format!("config.recovery-{stamp}.json"));
                std::fs::rename(&path, &backup).map_err(|e| WorkbenchError::new(e.to_string(), 500))?;
                session::services::write_settings(&Obj::new()).map_err(|e| WorkbenchError::new(e, 500))?;
                return Ok(json!({"backup": backup.to_string_lossy()}));
            }
            "scripts" => {
                let (_, project) = self.place(hub, data)?;
                let project = project.ok_or_else(|| {
                    WorkbenchError::new("Project scripts belong to a project; this conversation has none.", 409)
                })?;
                return Ok(json!({"items": save_scripts(&project, data.get("items"))?}));
            }
            _ => {}
        }
        let (c, cwd) = self.context(hub, data)?;
        let owner = c.dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        match action {
            "terminal" => {
                let op = s("action");
                if op == "start" {
                    require(
                        lock(&self.terminals).len() < 12,
                        "Close a terminal before opening another (maximum 12).",
                        409,
                    )?;
                    let command = data.get("command").filter(|v| !v.is_null());
                    require(
                        command.is_none_or(|c| c.as_str().is_some_and(|c| c.chars().count() <= 4000)),
                        "A script is one command line of up to 4000 characters.",
                        400,
                    )?;
                    let mut term = Terminal::start(&cwd, &owner)?;
                    term.name = data
                        .get("name")
                        .and_then(Value::as_str)
                        .map(|n| n.chars().take(60).collect())
                        .unwrap_or_default();
                    let term = Arc::new(term);
                    lock(&self.terminals).insert(term.id.clone(), Arc::clone(&term));
                    if let Some(cmd) = command.and_then(Value::as_str).filter(|c| !c.trim().is_empty()) {
                        term.write(&format!("{}\r", cmd.trim()))?;
                    }
                    return Ok(term.read(0));
                }
                let term = lock(&self.terminals)
                    .get(&s("id"))
                    .cloned()
                    .filter(|t| t.owner == owner)
                    .ok_or_else(|| WorkbenchError::new("No such terminal in this session.", 404))?;
                match op.as_str() {
                    "input" => {
                        let text = data
                            .get("text")
                            .and_then(Value::as_str)
                            .ok_or_else(|| WorkbenchError::new("Terminal input must be text.", 400))?;
                        term.write(text)?;
                    }
                    "resize" => term.resize(
                        data.get("rows").and_then(py::int_of).unwrap_or(30),
                        data.get("cols").and_then(py::int_of).unwrap_or(100),
                    ),
                    "close" => {
                        term.close();
                        lock(&self.terminals).remove(&term.id);
                    }
                    _ => return Err(WorkbenchError::new("Unknown terminal operation.", 400)),
                }
                Ok(json!({"ok": true}))
            }
            "open-folder" => {
                let p = cwd.to_string_lossy().into_owned();
                let args: Vec<&str> = if cfg!(target_os = "macos") {
                    vec!["/usr/bin/open", &p]
                } else if cfg!(windows) {
                    vec!["explorer.exe", &p]
                } else {
                    vec!["xdg-open", &p]
                };
                let _ = run(&cwd, &args, 20); // explorer.exe answers 1 when it opened the folder
                Ok(json!({"ok": true}))
            }
            "editor" => {
                let editor = if s("editor").is_empty() { "code".to_string() } else { s("editor") };
                require(
                    ["code", "cursor", "windsurf", "zed"].contains(&editor.as_str()),
                    "Choose a supported editor.",
                    400,
                )?;
                let target = inside(&cwd, &s("path"), true)?;
                let line = data.get("line").and_then(py::int_of).unwrap_or(1).max(1);
                let t = target.to_string_lossy().into_owned();
                let goto = format!("{t}:{line}");
                let args: Vec<&str> = if target.is_file() && editor != "zed" {
                    vec![&editor, "--goto", &goto]
                } else {
                    vec![&editor, &t]
                };
                run(&cwd, &args, 20)?;
                Ok(json!({"ok": true}))
            }
            "save-as" | "promote" => self.save_as(hub, action, &c, &cwd, data),
            "git" => self.git_op(hub, &cwd, data),
            _ => Err(WorkbenchError::new("Not found.", 404)),
        }
    }

    fn save_as(
        &self,
        hub: &Hub,
        action: &str,
        c: &emptyhand_control::control::Controller,
        cwd: &Path,
        data: &Obj,
    ) -> Result<Value> {
        self.idle_folder(hub, cwd, false)?;
        let source = inside(cwd, &py::str_or_empty(data.get("path")), true)?;
        let raw = py::str_or_empty(data.get("destination"));
        let absolute = raw.starts_with('/') || raw.starts_with('~') || Path::new(&raw).is_absolute();
        require(absolute, "Choose an absolute destination path.", 400)?;
        let target = normalize(&if let Some(rest) = raw.strip_prefix('~') {
            PathBuf::from(std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).unwrap_or_default())
                .join(rest.trim_start_matches(['/', '\\']))
        } else {
            PathBuf::from(&raw)
        });
        require(!target.exists(), "The destination already exists. Choose a new name; nothing was overwritten.", 409)?;
        require(target.parent().is_some_and(Path::is_dir), "The destination's parent folder does not exist.", 400)?;
        require(target != source && !target.starts_with(&source), "Choose a destination outside the source.", 400)?;
        let info = session::info(&c.dir).unwrap_or_default();
        if action == "promote" {
            require(crate::project_of(&info).is_none(), "Only No project workspaces can be moved here.", 400)?;
            require(source == canon(cwd), "Move the whole workspace, not a subdirectory.", 400)?;
        }
        if action == "promote" && py::truthy(data.get("move")) {
            self.idle_folder(hub, cwd, true)?;
            require(
                data.get("confirm") == Some(&json!(true)),
                "Confirm moving the files; the old conversation stays in place.",
                400,
            )?;
            let refs =
                all_records(false).into_iter().chain(all_records(true)).filter(|r| record_cwd(r) == canon(cwd)).count();
            require(
                refs == 1,
                "This workspace is shared with another conversation or Trash entry. Copy it instead, so the other conversation keeps its files.",
                409,
            )?;
            require(
                !cwd.join(".git").is_file(),
                "This is a linked worktree. Manage its location in Git instead.",
                400,
            )?;
            std::fs::rename(cwd, &target).map_err(|e| WorkbenchError::new(e.to_string(), 500))?;
            let _ = std::fs::create_dir_all(cwd);
            let _ = hub.list_project(Some(&json!(target.to_string_lossy())), true);
            return Ok(json!({"path": target.to_string_lossy(), "needs_trust": true, "original_kept": false}));
        }
        // Never follow links out of the selected tree while exporting an artifact.
        if source.is_dir() {
            copy_dir(&source, &target)?
        } else {
            std::fs::copy(&source, &target).map(|_| ()).map_err(|e| WorkbenchError::new(e.to_string(), 500))?
        }
        if action == "promote" {
            let _ = hub.list_project(Some(&json!(target.to_string_lossy())), true);
            return Ok(json!({"path": target.to_string_lossy(), "needs_trust": true, "original_kept": true}));
        }
        Ok(json!({"path": target.to_string_lossy()}))
    }

    fn git_op(&self, hub: &Hub, cwd: &Path, data: &Obj) -> Result<Value> {
        self.idle_folder(hub, cwd, false)?;
        let root = git_root(cwd)?;
        let s = |k: &str| py::str_or_empty(data.get(k));
        let confirmed = data.get("confirm") == Some(&json!(true));
        let op = s("action");
        let raw_paths = data.get("paths").cloned().unwrap_or(json!([]));
        let raw_paths = raw_paths
            .as_array()
            .filter(|a| a.iter().all(Value::is_string))
            .ok_or_else(|| WorkbenchError::new("Invalid paths.", 400))?;
        let mut paths = Vec::new();
        for p in raw_paths {
            let full = inside(&root, &py::str_of(Some(p)), false)?;
            paths.push(full.strip_prefix(&root).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_default());
        }
        let refname = s("branch");
        let with_paths = |head: &[&str]| -> Vec<String> {
            head.iter()
                .map(|s| s.to_string())
                .chain(std::iter::once("--".to_string()))
                .chain(paths.iter().cloned())
                .collect()
        };
        let run_git = |args: Vec<String>, t: u64| {
            let a: Vec<&str> = args.iter().map(String::as_str).collect();
            git_t(&root, &a, t)
        };
        let out = match op.as_str() {
            "stage" | "unstage" | "discard" => {
                require(!paths.is_empty(), "Select at least one file.", 400)?;
                match op.as_str() {
                    "stage" => run_git(with_paths(&["add"]), 20)?,
                    "unstage" => {
                        if git(&root, &["rev-parse", "--verify", "HEAD"]).is_ok() {
                            run_git(with_paths(&["restore", "--staged"]), 20)?
                        } else {
                            run_git(with_paths(&["rm", "--cached"]), 20)?
                        }
                    }
                    _ => {
                        require(confirmed, "Confirm discarding these unstaged changes.", 400)?;
                        run_git(with_paths(&["restore", "--worktree"]), 20)?
                    }
                }
            }
            "commit-all" | "commit-push" | "push-auto" | "create-pr" | "merge-back" => {
                require(op == "commit-all" || confirmed, "Confirm the push.", 400)?;
                let mut out = String::new();
                if op == "commit-all" || op == "commit-push" {
                    out = commit_all(&root, &s("message"))?;
                }
                if op == "commit-push" || op == "push-auto" {
                    out.push_str(&push(&root)?);
                }
                if op == "create-pr" {
                    let commit =
                        if s("message").trim().is_empty() { String::new() } else { commit_all(&root, &s("message"))? };
                    let mut pr = create_pr(&root, &s("title"), &s("body"))?;
                    pr["commit"] = json!(commit);
                    return Ok(pr);
                }
                if op == "merge-back" {
                    return merge_back(&root);
                }
                return Ok(json!({"output": out}));
            }
            "commit" => {
                let message = s("message");
                require(!message.trim().is_empty(), "Write a commit message.", 400)?;
                git_t(&root, &["commit", "-m", py::take_chars(&message, 10000)], 120)?
            }
            "remote-add" | "remote-remove" => {
                let name = s("name");
                require(
                    name.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
                        && name.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c)),
                    "Choose a valid remote name.",
                    400,
                )?;
                require(confirmed, "Confirm the remote configuration change.", 400)?;
                if op == "remote-add" {
                    let url = s("url");
                    let scp = url
                        .split_once('@')
                        .and_then(|(u, rest)| rest.split_once(':').map(|(h, r)| (u, h, r)))
                        .is_some_and(|(u, h, r)| !u.is_empty() && !h.is_empty() && !r.is_empty());
                    require(url.starts_with("https://") || scp, "Use an HTTPS or user@host:repository Git URL.", 400)?;
                    if url.starts_with("https://") {
                        endpoint(Some(&json!(url)))?;
                    }
                    git(&root, &["remote", "add", &name, &url])?
                } else {
                    git(&root, &["remote", "remove", &name])?
                }
            }
            "branch-delete" => {
                git(&root, &["check-ref-format", "--branch", &refname])?;
                require(confirmed && !refname.starts_with('-'), "Confirm deleting the merged branch.", 400)?;
                git(&root, &["branch", "--delete", "--", &refname])?
            }
            "fetch" | "pull" | "push" => {
                require(confirmed, "Confirm the remote operation.", 400)?;
                let mut args: Vec<String> = vec![op.clone()];
                if op == "pull" {
                    args.push("--ff-only".into());
                }
                if op == "push" && py::truthy(data.get("upstream")) {
                    let remote = s("upstream");
                    require(git(&root, &["remote"])?.lines().any(|r| r == remote), "Choose a configured remote.", 400)?;
                    let branch = git(&root, &["branch", "--show-current"])?.trim().to_string();
                    require(!branch.is_empty(), "Switch to a branch before setting its upstream.", 400)?;
                    args.extend(["--set-upstream".into(), remote, branch]);
                }
                run_git(args, 120)?
            }
            "switch" | "branch" | "merge" | "worktree-add" => {
                git(&root, &["check-ref-format", "--branch", &refname])?;
                require(!refname.starts_with('-'), "Invalid branch.", 400)?;
                if op == "worktree-add" {
                    let parent = home().join("worktrees");
                    let _ = std::fs::create_dir_all(&parent);
                    let stamp = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_nanos())
                        .unwrap_or(0);
                    let target = parent.join(format!("{}-{stamp}", safe_name(&refname, 60)));
                    let out = git(&root, &["worktree", "add", "-b", &refname, &target.to_string_lossy()])?;
                    let _ = hub.list_project(Some(&json!(target.to_string_lossy())), true);
                    return Ok(json!({"output": out, "path": target.to_string_lossy()}));
                }
                match op.as_str() {
                    "switch" => git_t(&root, &["switch", &refname], 120)?,
                    "branch" => git_t(&root, &["switch", "-c", &refname], 120)?,
                    _ => git_t(&root, &["merge", "--no-edit", &refname], 120)?,
                }
            }
            "worktree-remove" => {
                let target = canon(Path::new(&s("path")));
                let status = git_status(&root)?;
                let known = status["worktrees"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|w| canon(Path::new(&py::str_or_empty(w.get("worktree")))) == target);
                require(known, "Unknown worktree.", 400)?;
                require(target != root, "Cannot remove the current worktree.", 400)?;
                require(confirmed, "Confirm removing the clean worktree.", 400)?;
                self.idle_folder(hub, &target, true)?;
                require(
                    !all_records(false).iter().any(|r| record_cwd(r) == target),
                    "Move active conversations to Trash before removing their worktree.",
                    409,
                )?;
                git(&root, &["worktree", "remove", "--", &target.to_string_lossy()])?
            }
            "stash" => git(&root, &["stash", "push", "-u"])?,
            "stash-pop" => git(&root, &["stash", "pop"])?,
            _ => return Err(WorkbenchError::new("Unknown Git operation.", 400)),
        };
        Ok(json!({"output": out}))
    }
}

fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to).map_err(|e| WorkbenchError::new(e.to_string(), 500))?;
    for e in std::fs::read_dir(from).map_err(|e| WorkbenchError::new(e.to_string(), 500))?.filter_map(|e| e.ok()) {
        let name = e.file_name();
        if name == ".git" {
            continue;
        }
        let ft = e.file_type().map_err(|e| WorkbenchError::new(e.to_string(), 500))?;
        if ft.is_symlink() {
            continue; // never follow links out of the selected tree
        }
        if ft.is_dir() {
            copy_dir(&e.path(), &to.join(&name))?;
        } else {
            std::fs::copy(e.path(), to.join(&name)).map_err(|e| WorkbenchError::new(e.to_string(), 500))?;
        }
    }
    Ok(())
}

fn safe_name(s: &str, n: usize) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || "_.-".contains(c) { c } else { '-' }).take(n).collect()
}

// ---- gitflow: the header's one-click Git action, and worktrees ------------------------------------------------------- //

/// The web page of a GitHub (or GitHub-like) remote, for its compare and pull request pages.
pub fn web_url(remote: &str) -> Option<String> {
    let remote = remote.trim().trim_end_matches('/');
    let strip = |p: &str| p.strip_suffix(".git").unwrap_or(p).to_string();
    if let Some(rest) = remote.strip_prefix("https://").or_else(|| remote.strip_prefix("ssh://")) {
        let rest = rest.split_once('@').map_or(rest, |(_, r)| r);
        let (host, path) = rest.split_once('/')?;
        let host = host.split(':').next()?;
        return (!host.is_empty() && !path.is_empty()).then(|| format!("https://{host}/{}", strip(path)));
    }
    let (_, rest) = remote.split_once('@')?;
    let (host, path) = rest.split_once(':')?;
    (!host.is_empty() && !path.is_empty() && !host.contains('/')).then(|| format!("https://{host}/{}", strip(path)))
}

fn default_branch(root: &Path, remote: &str) -> String {
    if !remote.is_empty() {
        let head = try_git(root, &["symbolic-ref", "--quiet", "--short", &format!("refs/remotes/{remote}/HEAD")]);
        if !head.is_empty() {
            return head.split_once('/').map_or(head.clone(), |(_, b)| b.to_string());
        }
    }
    let branches: Vec<String> =
        try_git(root, &["for-each-ref", "--format=%(refname:short)", "refs/heads"]).lines().map(String::from).collect();
    ["main", "master", "trunk"]
        .iter()
        .find(|b| branches.iter().any(|x| x == *b))
        .map(|b| b.to_string())
        .unwrap_or_default()
}

fn has_gh() -> bool {
    std::process::Command::new("gh")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok()
}

fn pull_request(root: &Path, branch: &str) -> Value {
    if branch.is_empty() || !has_gh() {
        return Value::Null;
    }
    match run(root, &["gh", "pr", "view", branch, "--json", "number,url,state,title"], 8)
        .ok()
        .and_then(|o| serde_json::from_str::<Value>(&o).ok())
    {
        Some(d) if py::truthy(d.get("url")) => {
            json!({"number": d.get("number"), "url": d.get("url"), "state": d.get("state"), "title": d.get("title")})
        }
        _ => Value::Null,
    }
}

fn main_worktree(root: &Path) -> PathBuf {
    let listing = try_git(root, &["worktree", "list", "--porcelain"]);
    let first = listing.lines().next().unwrap_or("");
    first.strip_prefix("worktree ").map_or_else(|| root.to_path_buf(), |p| canon(Path::new(p)))
}

/// What the header and the composer show about the repository `cwd` is in, and the one action offered.
pub fn summary(cwd: &Path, pr: bool) -> Value {
    let Ok(root) = git_root(cwd) else { return json!({"repo": false}) };
    let branch = try_git(&root, &["branch", "--show-current"]);
    let files: Vec<String> = git(&root, &["status", "--porcelain=v1", "--untracked-files=normal"])
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect();
    let remotes: Vec<String> = try_git(&root, &["remote"]).lines().map(String::from).collect();
    let upstream = try_git(&root, &["rev-parse", "--abbrev-ref", "@{upstream}"]);
    let (mut ahead, mut behind) = (0i64, 0i64);
    if !upstream.is_empty() {
        let counts: Vec<i64> = try_git(&root, &["rev-list", "--left-right", "--count", "HEAD...@{upstream}"])
            .split_whitespace()
            .filter_map(|x| x.parse().ok())
            .collect();
        if counts.len() == 2 {
            (ahead, behind) = (counts[0], counts[1]);
        }
    } else if !branch.is_empty() {
        ahead = try_git(&root, &["rev-list", "--count", "HEAD"]).parse().unwrap_or(0);
    }
    let remote = if !upstream.is_empty() {
        upstream.split('/').next().unwrap_or("").to_string()
    } else if remotes.iter().any(|r| r == "origin") {
        "origin".into()
    } else {
        remotes.first().cloned().unwrap_or_default()
    };
    let base = default_branch(&root, &remote);
    let main = main_worktree(&root);
    let changed: Vec<String> = files
        .iter()
        .take(20)
        .map(|l| l.get(3..).unwrap_or("").rsplit(" -> ").next().unwrap_or("").trim_matches('"').to_string())
        .collect();
    let mut out = json!({"repo": true, "root": root.to_string_lossy(), "branch": branch, "changes": files.len(), "upstream": upstream,
        "changed": changed, "ahead": ahead, "behind": behind, "remote": remote, "default": base,
        "web": if remote.is_empty() { None } else { web_url(&try_git(&root, &["remote", "get-url", &remote])) },
        "worktree": main != root, "main": main.to_string_lossy(), "gh": has_gh(),
        "branches": try_git(&root, &["for-each-ref", "--sort=-committerdate", "--format=%(refname:short)", "refs/heads"]).lines().collect::<Vec<_>>(),
        "pr": if pr && !remote.is_empty() && !branch.is_empty() && branch != base { pull_request(&root, &branch) } else { Value::Null }});
    out["quick"] = quick_action(&out);
    out
}

/// The header's one button, after the state of the branch: what most people do next with it.
pub fn quick_action(s: &Value) -> Value {
    let hint = |label: &str, why: &str| json!({"label": label, "action": null, "hint": why});
    if !py::truthy(s.get("repo")) {
        return hint("Commit", "This folder is not a Git repository.");
    }
    let branch = py::str_or_empty(s.get("branch"));
    if branch.is_empty() {
        return hint("Commit", "Switch to a branch first (the repository is on a detached HEAD).");
    }
    let open_pr = s
        .get("pr")
        .and_then(|p| p.get("state"))
        .and_then(Value::as_str)
        .is_some_and(|st| st.eq_ignore_ascii_case("open"));
    let on_default = branch == py::str_or_empty(s.get("default"));
    let n = |k: &str| s.get(k).and_then(py::int_of).unwrap_or(0);
    let remote = py::truthy(s.get("remote"));
    if n("changes") > 0 {
        if !remote || n("behind") > 0 {
            return json!({"label": "Commit", "action": "commit"});
        }
        if open_pr || on_default {
            return json!({"label": "Commit & push", "action": "commit-push"});
        }
        return json!({"label": "Commit, push & PR", "action": "commit-push-pr"});
    }
    if !remote {
        return hint("Commit", "Nothing to commit, and no remote to push to.");
    }
    if n("behind") > 0 && n("ahead") > 0 {
        return hint("Sync", "The branch and its upstream have diverged: pull or rebase in the terminal.");
    }
    if n("behind") > 0 {
        return json!({"label": "Pull", "action": "pull"});
    }
    if n("ahead") > 0 {
        if open_pr || on_default {
            return json!({"label": "Push", "action": "push"});
        }
        return json!({"label": "Push & create PR", "action": "push-pr"});
    }
    if open_pr {
        return json!({"label": "View PR", "action": "view-pr"});
    }
    if !on_default && py::truthy(s.get("upstream")) {
        return json!({"label": "Create PR", "action": "pr"});
    }
    hint("Up to date", "Nothing to commit or push.")
}

pub fn commit_all(root: &Path, message: &str) -> Result<String> {
    require(!message.trim().is_empty(), "Write a commit message.", 400)?;
    git(root, &["add", "--all"])?;
    git_t(root, &["commit", "-m", py::take_chars(message, 10000)], 120)
}

pub fn push(root: &Path) -> Result<String> {
    let branch = try_git(root, &["branch", "--show-current"]);
    require(!branch.is_empty(), "Switch to a branch before pushing.", 400)?;
    if !try_git(root, &["rev-parse", "--abbrev-ref", "@{upstream}"]).is_empty() {
        return git_t(root, &["push"], 120);
    }
    let remotes: Vec<String> = try_git(root, &["remote"]).lines().map(String::from).collect();
    require(!remotes.is_empty(), "Add a remote in the Git panel before pushing.", 400)?;
    let remote = if remotes.iter().any(|r| r == "origin") { "origin".to_string() } else { remotes[0].clone() };
    git_t(root, &["push", "--set-upstream", &remote, &branch], 120)
}

/// A pull request of the current branch into the default one: with the GitHub CLI when there is one, else the compare
/// page in the browser, where the person writes it.
pub fn create_pr(root: &Path, title: &str, body: &str) -> Result<Value> {
    let s = summary(root, false);
    let (branch, base) = (py::str_or_empty(s.get("branch")), py::str_or_empty(s.get("default")));
    require(
        !branch.is_empty() && branch != base,
        &format!(
            "Create a branch for this work first: pull requests go into {}.",
            if base.is_empty() { "the default branch" } else { &base }
        ),
        400,
    )?;
    if !py::truthy(s.get("upstream")) || s.get("ahead").and_then(py::int_of).unwrap_or(0) > 0 {
        push(root)?;
    }
    if py::truthy(s.get("gh")) {
        let mut args: Vec<String> = vec!["gh".into(), "pr".into(), "create".into(), "--head".into(), branch.clone()];
        if !base.is_empty() {
            args.extend(["--base".into(), base.clone()]);
        }
        if title.trim().is_empty() {
            args.push("--fill".into())
        } else {
            args.extend([
                "--title".into(),
                py::take_chars(title, 300).into(),
                "--body".into(),
                py::take_chars(body, 20000).into(),
            ]);
        }
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = run(root, &a, 120)?;
        let url = out.split_whitespace().rev().find(|w| w.starts_with("https://")).unwrap_or("").to_string();
        return Ok(json!({"url": url, "output": out, "created": true}));
    }
    let web = py::str_or_empty(s.get("web"));
    require(
        !web.is_empty(),
        "Install the GitHub CLI (gh), or add a GitHub remote, to open a pull request from here.",
        400,
    )?;
    Ok(
        json!({"url": format!("{web}/compare/{}...{}?expand=1", crate::quote_pub(if base.is_empty() { "main" } else { &base }), crate::quote_pub(&branch)),
              "created": false}),
    )
}

/// A worktree of `project`'s repository on a new `branch` (from `base`, else from what is checked out), in
/// `$EMPTYHAND_HOME/worktrees/<repository>/`: its own files and index, the same history.
pub fn new_worktree(project: &Path, branch: &str, base: &str) -> crate::Result<PathBuf> {
    Ok(new_worktree_inner(project, branch, base)?)
}

fn new_worktree_inner(project: &Path, branch: &str, base: &str) -> Result<PathBuf> {
    let root = git_root(project)?;
    let branch = branch.trim();
    require(!branch.is_empty(), "Name the branch.", 400)?;
    require(!branch.starts_with('-') && branch.chars().count() <= 200, "Invalid branch name.", 400)?;
    git(&root, &["check-ref-format", "--branch", branch])?;
    require(
        !try_git(&root, &["for-each-ref", "--format=%(refname:short)", "refs/heads"]).lines().any(|b| b == branch),
        &format!("A branch named {branch} already exists. Choose another name."),
        409,
    )?;
    if !base.is_empty() {
        require(!base.starts_with('-'), "Invalid base branch.", 400)?;
        git(&root, &["rev-parse", "--verify", "--quiet", &format!("{base}^{{commit}}")])?;
    }
    let repo = root
        .file_name()
        .map(|n| safe_name(&n.to_string_lossy(), usize::MAX))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "repository".into());
    let parent = home().join("worktrees").join(repo);
    std::fs::create_dir_all(&parent).map_err(|e| WorkbenchError::new(e.to_string(), 500))?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
        % (16u128.pow(6));
    let target = parent.join(format!("{}-{stamp:06x}", safe_name(branch, 60)));
    let t = target.to_string_lossy().into_owned();
    let mut args = vec!["worktree", "add", "-b", branch, &t];
    if !base.is_empty() {
        args.push(base);
    }
    git_t(&root, &args, 120)?;
    Ok(canon(&target))
}

/// Merge the branch of a linked worktree into the branch checked out in the repository's main folder.
pub fn merge_back(worktree: &Path) -> Result<Value> {
    let root = git_root(worktree)?;
    let main = main_worktree(&root);
    require(main != root, "This conversation is not in a linked worktree.", 400)?;
    let branch = try_git(&root, &["branch", "--show-current"]);
    require(!branch.is_empty(), "The worktree is not on a branch.", 400)?;
    require(
        git(&root, &["status", "--porcelain=v1", "--untracked-files=no"])?.trim().is_empty(),
        "Commit the worktree's changes first: only commits are merged.",
        409,
    )?;
    let target = try_git(&main, &["branch", "--show-current"]);
    require(!target.is_empty(), "The main folder is not on a branch.", 409)?;
    require(target != branch, "The main folder has this branch checked out already.", 409)?;
    require(
        git(&main, &["status", "--porcelain=v1", "--untracked-files=no"])?.trim().is_empty(),
        &format!(
            "The main folder ({}) has uncommitted changes. Commit or stash them, then merge again.",
            main.display()
        ),
        409,
    )?;
    match git_t(&main, &["merge", "--no-ff", "--no-edit", &branch], 120) {
        Ok(out) => Ok(json!({"output": out, "into": target, "main": main.to_string_lossy(), "branch": branch})),
        Err(e) => {
            let _ = git(&main, &["merge", "--abort"]);
            Err(WorkbenchError::new(
                format!(
                    "The merge into {target} conflicts, so it was undone; nothing changed in {}. Merge in a terminal to resolve it.\n\n{}",
                    main.display(),
                    e.message
                ),
                409,
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    /// F-01 of docs/security: a repository's .git/config names a command for core.fsmonitor; the workbench's git
    /// must not run it. The control (plain git, the same config) shows the planted command does run, so the test can fail.
    #[test]
    fn a_repositorys_fsmonitor_command_never_runs() {
        let root = std::env::temp_dir().join(format!("eh-fsmon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("dir");
        let marker = root.join("ran.txt");
        let ok = Command::new("git").args(["init", "-q"]).current_dir(&root).status().is_ok_and(|s| s.success());
        if !ok {
            eprintln!("no git here: skipped");
            return;
        }
        std::fs::write(root.join("a.txt"), "a\n").expect("file");
        let hook = "echo ran > ran.txt; exit 1";
        let set =
            Command::new("git").args(["config", "core.fsmonitor", hook]).current_dir(&root).status().expect("config");
        assert!(set.success());
        let _ = Command::new("git").args(["status", "--porcelain"]).current_dir(&root).output();
        assert!(marker.exists(), "control: plain git runs the planted fsmonitor command");
        std::fs::remove_file(&marker).expect("rm marker");
        let _ = git(&root, &["status", "--porcelain"]);
        assert!(!marker.exists(), "the workbench's git ran a command named by the repository's own config");
        let _ = std::fs::remove_dir_all(&root);
    }
}
