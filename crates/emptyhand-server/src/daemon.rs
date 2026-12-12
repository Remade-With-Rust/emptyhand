//! The browser interface's server kept running in the background, for the desktop app. A port of Freehand's
//! `daemon.py` (v0.1.5).
//!
//! Quitting the app (or closing its window) leaves the server, and every turn running in it, going; opening the app
//! again finds the server through `$EMPTYHAND_HOME/web.json` and shows the same page. The server ends by itself once
//! nothing has run in it and no page has been open for `IDLE_S`. A server of an older build is replaced when it is
//! idle, and kept (and used) while it is working, so an update never cuts a running turn.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use emptyhand_api::{Value, json, py};

/// A server with nothing running and no page open this long ends (`EMPTYHAND_WEB_IDLE_S`: for tests).
pub fn idle_s() -> f64 {
    std::env::var("EMPTYHAND_WEB_IDLE_S").ok().and_then(|v| v.parse().ok()).unwrap_or(600.0)
}

pub const START_TIMEOUT: Duration = Duration::from_secs(45);

pub fn state_path() -> PathBuf {
    emptyhand_core::home::home().join("web.json")
}

/// What this installation's code is: changes with the binary, unlike the version number.
pub fn build_id() -> String {
    if let Ok(b) = std::env::var("EMPTYHAND_WEB_BUILD")
        && !b.is_empty()
    {
        return b; // for tests: two builds without two installations
    }
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    if let Ok(exe) = std::env::current_exe()
        && let Ok(bytes) = std::fs::read(exe)
    {
        h.update(&bytes);
    }
    h.update(crate::VERSION.as_bytes());
    h.finalize().iter().take(8).map(|b| format!("{b:02x}")).collect()
}

pub fn read_state() -> Option<Value> {
    let v: Value = serde_json::from_slice(&std::fs::read(state_path()).ok()?).ok()?;
    (py::truthy(v.get("url")) && py::truthy(v.get("token"))).then_some(v)
}

/// The most of an answer read from a background server.
const ANSWER_MAX: u64 = 1 << 20;

fn call(state: &Value, path: &str, body: Option<&Value>, timeout: Duration) -> Result<(u16, Value), String> {
    send(state, path, body, timeout, true)
}

/// A request to the server `state` names; the token goes only when `token` (F-11: not before the server proved it
/// holds it).
fn send(
    state: &Value,
    path: &str,
    body: Option<&Value>,
    timeout: Duration,
    token: bool,
) -> Result<(u16, Value), String> {
    let url = py::str_or_empty(state.get("url"));
    let base = url.split("/?").next().unwrap_or(&url).trim_start_matches("http://").to_string();
    let addr: std::net::SocketAddr = base.parse().map_err(|e| format!("{e}"))?;
    let mut s = std::net::TcpStream::connect_timeout(&addr, timeout).map_err(|e| e.to_string())?;
    let _ = s.set_read_timeout(Some(timeout));
    let payload = body.map(|b| py::dumps(b, false)).unwrap_or_default();
    let auth = if token {
        format!("Authorization: Bearer {}\r\n", py::str_or_empty(state.get("token")))
    } else {
        String::new()
    };
    let req = format!(
        "{} {path} HTTP/1.1\r\nHost: {base}\r\n{auth}Content-Type: application/json\r\n\
                       Content-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        if body.is_some() { "POST" } else { "GET" },
        payload.len()
    );
    use std::io::{Read, Write};
    s.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    let _ = s.take(ANSWER_MAX).read_to_end(&mut raw); // F-11: whatever listens there cannot fill memory
    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text.split_once("\r\n\r\n").ok_or("no answer")?;
    let status = head.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
    Ok((status, serde_json::from_str(body).unwrap_or(json!({}))))
}

/// Whether the server at `state`'s address holds `state`'s token, asked without sending it (F-11). The background
/// server ends when idle and another user could then listen on its port and answer as it; the token is sent, and the
/// page opened, only where this passes.
pub fn proven(state: &Value) -> bool {
    let nonce = crate::token_urlsafe(18);
    let Ok((200, v)) = send(state, &format!("/api/prove?nonce={nonce}"), None, Duration::from_secs(3), false) else {
        return false;
    };
    crate::same(&py::str_or_empty(v.get("proof")), &crate::proof(&py::str_or_empty(state.get("token")), &nonce))
}

/// The running server's answer (its build, whether it works), or None when nothing answers there or it is not the
/// server `state` was written by.
pub fn ping(state: &Value) -> Option<Value> {
    if !proven(state) {
        return None;
    }
    match call(state, "/api/ping", None, Duration::from_secs(3)) {
        Ok((200, v)) => Some(v),
        _ => None,
    }
}

/// The address of a background server of this build, started when there is none. {"url", "version", "reused",
/// "stale"}: stale when an older build is kept because something is running in it.
pub fn ensure(cwd: &Path) -> Result<Value, String> {
    let build = build_id();
    if let Some(state) = read_state()
        && let Some(answer) = ping(&state)
    {
        if py::str_or_empty(answer.get("build")) == build {
            return Ok(json!({"url": state["url"], "version": crate::VERSION, "reused": true, "stale": false}));
        }
        if py::truthy(answer.get("busy")) {
            return Ok(json!({"url": state["url"], "version": answer.get("version"), "reused": true, "stale": true}));
        }
        // idle and out of date: replaced
        if let Ok((409, _)) = call(&state, "/api/shutdown", Some(&json!({})), Duration::from_secs(3)) {
            // A task started after the ping: keep tracking this server rather than starting a second one.
            return Ok(json!({"url": state["url"], "version": answer.get("version"), "reused": true, "stale": true}));
        }
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end && ping(&state).is_some() {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    let home = emptyhand_core::home::home();
    std::fs::create_dir_all(&home).map_err(|e| e.to_string())?;
    let log_path = home.join("web.log");
    if std::fs::metadata(&log_path).is_ok_and(|m| m.len() > 5_000_000) {
        let _ = std::fs::rename(&log_path, home.join("web.log.1"));
    }
    let log = std::fs::OpenOptions::new().create(true).append(true).open(&log_path).map_err(|e| e.to_string())?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut cmd = std::process::Command::new(exe);
    cmd.args(["web", "--daemon"])
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log);
    detach(&mut cmd); // its own process group: it outlives the app
    cmd.spawn().map_err(|e| e.to_string())?;
    let end = Instant::now() + START_TIMEOUT;
    while Instant::now() < end {
        if let Some(state) = read_state()
            && py::str_or_empty(state.get("build")) == build
            && ping(&state).is_some()
        {
            return Ok(json!({"url": state["url"], "version": crate::VERSION, "reused": false, "stale": false}));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let tail: Vec<String> =
        std::fs::read_to_string(&log_path).unwrap_or_default().trim().lines().rev().take(5).map(String::from).collect();
    let detail = if tail.is_empty() {
        String::new()
    } else {
        format!(": {}", tail.into_iter().rev().collect::<Vec<_>>().join(" | "))
    };
    Err(format!("the background server did not start; see {}{detail}", log_path.display()))
}

#[cfg(windows)]
fn detach(cmd: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // A console of its own that nobody sees. Not DETACHED_PROCESS: without any console, every console program the
    // server runs (git for the page, bash for commands) is given a new, visible console window of its own.
    cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
}

#[cfg(unix)]
fn detach(cmd: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    cmd.process_group(0);
}

#[cfg(not(any(unix, windows)))]
fn detach(_: &mut std::process::Command) {}

/// Run as the background server: say where in web.json (readable by this account only), end when idle.
pub fn serve(cwd: &Path) -> i32 {
    let (hub, server) = match crate::serve(cwd, 0) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("Could not listen on 127.0.0.1 ({e}).");
            return 1;
        }
    };
    let build = build_id();
    *hub.build.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = build.clone();
    let state = json!({"url": crate::address(&hub), "token": hub.token, "pid": std::process::id(), "build": build,
                       "version": crate::VERSION, "started": emptyhand_core::agent::now()});
    let path = state_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
        restrict_dir(dir);
    }
    if write_private(&path, &state).is_err() {
        eprintln!("Could not write {}.", path.display());
        return 1;
    }
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    {
        let tx = tx.clone();
        *hub.on_shutdown.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Box::new(move || {
            let _ = tx.send(());
        }));
    }
    {
        let hub = Arc::clone(&hub);
        std::thread::spawn(move || {
            let every = Duration::from_secs_f64((idle_s() / 4.0).clamp(0.05, 30.0));
            loop {
                std::thread::sleep(every);
                if hub.idle_for() >= idle_s() {
                    let _ = tx.send(());
                    return;
                }
            }
        });
    }
    let _ = rx.recv();
    server.shutdown();
    finish(&hub);
    if read_state().is_some_and(|s| s.get("pid").and_then(Value::as_u64) == Some(std::process::id() as u64)) {
        let _ = std::fs::remove_file(&path);
    }
    0
}

/// Stop what is running so every transcript is left closed.
pub fn finish(hub: &crate::Hub) {
    let controllers: Vec<_> =
        hub.controllers.lock().unwrap_or_else(std::sync::PoisonError::into_inner).values().cloned().collect();
    for c in &controllers {
        c.interrupt();
    }
    for c in &controllers {
        c.join();
    }
    hub.close();
}

/// `write_json`'s bytes, through a temporary file that is the owner's alone from the moment it exists (F-10: the
/// file holds the token, and a file made under the umask and narrowed after the rename was readable meanwhile).
pub fn write_private(path: &Path, data: &Value) -> std::io::Result<()> {
    use std::io::Write;
    let raw = emptyhand_core::agent::json_bytes(data)?;
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let _ = std::fs::remove_file(&tmp); // a file left there keeps its mode; start a new one
    let mut open = std::fs::OpenOptions::new();
    open.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.mode(0o600);
    }
    let mut f = open.open(&tmp)?;
    f.write_all(&raw)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path)
}

/// Emptyhand's home: the owner's alone (it holds the server's state and the sessions).
#[cfg(unix)]
fn restrict_dir(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn restrict_dir(_: &Path) {}
