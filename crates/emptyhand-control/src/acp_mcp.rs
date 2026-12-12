//! Private, lifetime-bound MCP connections supplied by an ACP client. A port of Freehand's `acp_mcp.py` (v0.1.5).
//!
//! Only names and a socket address are persisted. Connection details travel over private pipes, never argv or config.
//! The broker needs Unix domain sockets, as upstream's does: on other systems a session with client-supplied servers is
//! refused as an invalid configuration (sessions without them work everywhere).

use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;

use emptyhand_api::{Obj, Value, json, py};
use emptyhand_session as session;

pub const MARKER: &str = ".state/acp-mcp.json";

fn valid_name(n: &str) -> bool {
    let mut c = n.chars();
    n.len() <= 128
        && c.next().is_some_and(|f| f.is_ascii_alphanumeric())
        && c.all(|x| x.is_ascii_alphanumeric() || "_.-".contains(x))
}

fn token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "!#$%&'*+.^_`|~-".contains(c)
}

/// The client's `mcpServers`, checked: (name -> spec). Err with upstream's message on anything malformed.
pub fn validate(raw: Option<&Value>, cwd: &Path) -> Result<Obj, String> {
    let Some(Value::Array(raw)) = raw else { return Err("mcpServers must be a list of at most 64 servers.".into()) };
    if raw.len() > 64 {
        return Err("mcpServers must be a list of at most 64 servers.".into());
    }
    let global = crate::mcp::servers(&session::load_settings());
    let mut out = Obj::new();
    for item in raw {
        let Some(item) = item.as_object() else { return Err("Each MCP server must be an object.".into()) };
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .filter(|n| valid_name(n))
            .ok_or("MCP names must use letters, digits, underscore, dot or hyphen.")?;
        if out.contains_key(name) || global.contains_key(name) {
            return Err("MCP server names must be unique and must not shadow global servers.".into());
        }
        let kind = item.get("type").and_then(Value::as_str).unwrap_or("stdio");
        let field = if kind == "http" { "headers" } else { "env" };
        let Some(Value::Array(pairs)) = item.get(field) else {
            return Err("MCP env/headers must be lists of name/value pairs.".into());
        };
        let mut values = Obj::new();
        for pair in pairs {
            let (Some(n), Some(v)) =
                (pair.get("name").and_then(Value::as_str), pair.get("value").and_then(Value::as_str))
            else {
                return Err("Invalid MCP env/header pair.".into());
            };
            if n.is_empty() || values.contains_key(n) || n.contains('\0') || v.contains('\0') {
                return Err("Invalid MCP env/header pair.".into());
            }
            if kind == "http" && (!n.chars().all(token_char) || v.contains(['\r', '\n'])) {
                return Err("Invalid MCP HTTP header.".into());
            }
            values.insert(n.into(), json!(v));
        }
        let mut spec = match kind {
            "http" => {
                let url = item.get("url").and_then(Value::as_str).ok_or("MCP HTTP servers require a URL.")?;
                if !valid_url(url) {
                    return Err("MCP URLs must use HTTP(S), without userinfo or fragments.".into());
                }
                json!({"url": url, "headers": values})
            }
            "stdio" => {
                let command = item.get("command").and_then(Value::as_str);
                let args = item.get("args").and_then(Value::as_array);
                let ok = command.is_some_and(|c| !c.is_empty() && !c.contains('\0'))
                    && args.is_some_and(|a| a.iter().all(|x| x.as_str().is_some_and(|s| !s.contains('\0'))))
                    && !values.keys().any(|k| k.contains('='));
                if !ok {
                    return Err("MCP stdio servers require command, args and env.".into());
                }
                json!({"command": command, "args": args, "env": values, "cwd": emptyhand_core::home::shown(cwd)})
            }
            _ => return Err("Only MCP stdio and Streamable HTTP are supported, not legacy SSE.".into()),
        };
        spec["_literal"] = json!(true);
        out.insert(name.into(), spec);
    }
    Ok(out)
}

fn valid_url(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else { return false };
    if scheme != "http" && scheme != "https" || url.contains('#') {
        return false;
    }
    let authority = rest.split(['/', '?']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let host_port = authority;
    let (host, port) = if let Some(v6) = host_port.strip_prefix('[') {
        let (h, after) = match v6.split_once(']') {
            Some(x) => x,
            None => return false,
        };
        (h, after.strip_prefix(':'))
    } else {
        match host_port.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (host_port, None),
        }
    };
    !host.is_empty() && port.is_none_or(|p| p.parse::<u32>().is_ok_and(|n| n != 0 && n <= 65535))
}

fn metadata(directory: &Path) -> Result<Obj, String> {
    match std::fs::read(directory.join("session.json")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Obj::new()),
        Err(e) => Err(e.to_string()),
        Ok(r) => serde_json::from_slice::<Value>(&r)
            .ok()
            .and_then(|v| v.as_object().cloned())
            .ok_or_else(|| "bad session.json".into()),
    }
}

const UNREADABLE: &str = "The session MCP binding is unreadable; reconnect the ACP client.";

/// The session's client-server binding: {"socket", "names", "removed"}; None when it never had one.
pub fn binding(directory: &Path, reconnect: bool) -> Result<Option<Obj>, String> {
    let info = metadata(directory).map_err(|_| UNREADABLE.to_string())?;
    let historic: Vec<Value> = info.get("acp_mcp_names").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut data = match std::fs::read(directory.join(MARKER)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if !info.contains_key("acp_mcp_names") {
                return Ok(None);
            }
            if !reconnect {
                return Err(UNREADABLE.into());
            }
            json!({"names": [], "removed": historic, "socket": ""}).as_object().cloned().expect("object")
        }
        Err(_) => return Err(UNREADABLE.into()),
        Ok(r) => serde_json::from_slice::<Value>(&r).ok().and_then(|v| v.as_object().cloned()).ok_or(UNREADABLE)?,
    };
    let (Some(Value::Array(names)), Some(Value::String(_))) = (data.get("names").cloned(), data.get("socket")) else {
        return Err(UNREADABLE.into());
    };
    let removed: Vec<Value> = data.get("removed").and_then(Value::as_array).cloned().unwrap_or_default();
    let all: Vec<&Value> = names.iter().chain(removed.iter()).chain(historic.iter()).collect();
    if all.iter().any(|n| !n.as_str().is_some_and(valid_name)) {
        return Err(UNREADABLE.into());
    }
    let current: Vec<&str> = names.iter().filter_map(Value::as_str).collect();
    let mut gone: Vec<String> =
        all.iter().filter_map(|n| n.as_str()).filter(|n| !current.contains(n)).map(str::to_string).collect();
    gone.sort();
    gone.dedup();
    data.insert("removed".into(), json!(gone));
    Ok(Some(data))
}

/// The settings' servers plus the session's client-supplied ones (removed ones kept as tombstones, so they never
/// silently become global servers of the same name on a later load).
pub fn servers(settings: &Obj, directory: &Path) -> Result<Obj, String> {
    let mut known = crate::mcp::servers(settings);
    if let Some(bound) = binding(directory, false)? {
        let names: Vec<String> =
            bound["names"].as_array().into_iter().flatten().filter_map(|n| n.as_str().map(str::to_string)).collect();
        let removed: Vec<String> =
            bound["removed"].as_array().into_iter().flatten().filter_map(|n| n.as_str().map(str::to_string)).collect();
        for n in names.iter().chain(removed.iter()) {
            known.insert(n.clone(), json!({"_acp_socket": bound["socket"], "_acp_removed": !names.contains(n)}));
        }
    }
    Ok(known)
}

/// A client-supplied server, reached through the session's broker.
pub struct Remote {
    name: String,
    spec: Value,
    timeout: f64,
}

impl Remote {
    pub fn new(name: &str, spec: &Value, timeout: f64) -> Self {
        Self { name: name.into(), spec: spec.clone(), timeout }
    }

    fn request(&self, method: &str, extra: Value) -> Result<Value, crate::mcp::McpError> {
        if py::truthy(self.spec.get("_acp_removed")) {
            return Err(crate::mcp::McpError("This MCP server is no longer supplied by the ACP client.".into()));
        }
        let fail =
            || crate::mcp::McpError("Session MCP request failed or disconnected; reconnect the ACP client.".into());
        #[cfg(unix)]
        {
            let mut payload = json!({"name": self.name, "method": method, "timeout": self.timeout});
            for (k, v) in extra.as_object().into_iter().flatten() {
                payload[k] = v.clone();
            }
            let path = PathBuf::from(py::str_of(self.spec.get("_acp_socket")));
            crate::mcp::persistent::sock_call(&path, &payload, self.timeout + 2.0)
                .ok()
                .and_then(|r| r.get("result").cloned())
                .ok_or_else(fail)
        }
        #[cfg(not(unix))]
        {
            let _ = (method, extra, &self.name, self.timeout);
            Err(fail())
        }
    }

    pub fn tools(&self) -> Result<Vec<Value>, crate::mcp::McpError> {
        Ok(self.request("tools", json!({}))?.as_array().cloned().unwrap_or_default())
    }

    pub fn call(&self, tool: &str, arguments: &Value) -> Result<Obj, crate::mcp::McpError> {
        Ok(self
            .request("call", json!({"tool": tool, "arguments": arguments}))?
            .as_object()
            .cloned()
            .unwrap_or_default())
    }
}

/// The broker for a session's client-supplied servers; None when the client supplied none.
pub struct Broker {
    #[cfg(unix)]
    inner: unix::Inner,
}

impl Broker {
    pub fn open(directory: &Path, specs: &Obj) -> Result<Option<Self>, String> {
        #[cfg(unix)]
        let opened = unix::Inner::open(directory, specs).map(|inner| Some(Self { inner }));
        #[cfg(not(unix))]
        let opened = {
            let _ = directory;
            if specs.is_empty() { Ok(None) } else { Err("client-supplied MCP servers need Unix domain sockets".into()) }
        };
        opened
    }

    pub fn cancel(&self) {
        #[cfg(unix)]
        self.inner.cancel();
    }

    pub fn close(self) {
        #[cfg(unix)]
        self.inner.close();
    }
}

/// `emptyhand mcp __acp_worker`: one client-supplied server, spoken to for the broker over stdin/stdout.
pub fn worker() -> i32 {
    use std::io::{BufRead, Write};
    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines();
    let Some(Ok(hello)) = lines.next() else { return 1 };
    let Ok(hello) = serde_json::from_str::<Value>(&hello) else { return 1 };
    let Ok(mut client) = crate::mcp::Client::open(
        &py::str_of(hello.get("name")),
        hello.get("spec").unwrap_or(&json!({})),
        crate::mcp::TIMEOUT_S,
    ) else {
        return 1;
    };
    for line in lines {
        let Ok(line) = line else { break };
        let reply = serde_json::from_str::<Value>(&line)
            .ok()
            .and_then(|msg| {
                if msg.get("method") == Some(&json!("tools")) {
                    client.tools().ok().map(|t| json!({"result": t}))
                } else {
                    client
                        .call(&py::str_of(msg.get("tool")), msg.get("arguments").unwrap_or(&json!({})))
                        .ok()
                        .map(|r| json!({"result": r}))
                }
            })
            .unwrap_or_else(|| json!({"error": "Session MCP request failed."}));
        let mut out = std::io::stdout();
        if writeln!(out, "{}", py::dumps(&reply, true)).and_then(|_| out.flush()).is_err() {
            break;
        }
    }
    0
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    struct Slot {
        name: String,
        spec: Value,
        busy: Mutex<()>,
        proc: Mutex<Option<(Child, std::sync::mpsc::Receiver<String>)>>,
        active: AtomicBool,
    }

    impl Slot {
        fn stop(&self) {
            if let Some((mut child, _)) = self.proc.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
                // the whole group, so a server's own descendants go too
                let _ = Command::new("kill").args(["-9", &format!("-{}", child.id())]).status();
                let _ = child.kill();
                let _ = child.wait();
            }
        }

        fn request(&self, msg: &Value, allowed: &dyn Fn() -> bool) -> Result<Value, String> {
            let Ok(_held) = self.busy.try_lock() else { return Err("This session MCP server is busy.".into()) };
            let r = (|| -> Result<Value, String> {
                if !allowed() {
                    return Err("Session MCP request cancelled.".into());
                }
                self.active.store(true, Ordering::SeqCst);
                let mut guard = self.proc.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if guard.is_none() {
                    use std::os::unix::process::CommandExt;
                    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
                    let mut child = Command::new(exe)
                        .args(["mcp", "__acp_worker"])
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null())
                        .process_group(0)
                        .spawn()
                        .map_err(|e| e.to_string())?;
                    let hello = format!("{}\n", py::dumps(&json!({"name": self.name, "spec": self.spec}), true));
                    child.stdin.as_mut().ok_or("no stdin")?.write_all(hello.as_bytes()).map_err(|e| e.to_string())?;
                    let out = child.stdout.take().ok_or("no stdout")?;
                    let (tx, rx) = std::sync::mpsc::sync_channel::<String>(1);
                    std::thread::spawn(move || {
                        for line in BufReader::new(out).lines() {
                            let Ok(l) = line else { break };
                            if tx.send(l).is_err() {
                                break;
                            }
                        }
                    });
                    *guard = Some((child, rx));
                }
                let (child, rx) = guard.as_mut().expect("started");
                let line = format!("{}\n", py::dumps(msg, true));
                child.stdin.as_mut().ok_or("no stdin")?.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
                let t = msg.get("timeout").and_then(Value::as_f64).unwrap_or(120.0).clamp(0.1, 120.0);
                let raw = rx.recv_timeout(Duration::from_secs_f64(t)).map_err(|e| e.to_string())?;
                let result: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
                if result.get("error").is_some() {
                    return Err("Session MCP request failed.".into());
                }
                Ok(result.get("result").cloned().unwrap_or(Value::Null))
            })();
            if r.is_err() {
                self.stop();
            }
            self.active.store(false, Ordering::SeqCst);
            r
        }
    }

    pub struct Inner {
        root: PathBuf,
        closed: Arc<AtomicBool>,
        epoch: Arc<AtomicU64>,
        slots: Arc<Vec<Arc<Slot>>>,
        thread: Mutex<Option<std::thread::JoinHandle<()>>>,
        _lease: std::fs::File,
    }

    impl Inner {
        pub fn open(directory: &Path, specs: &Obj) -> Result<Self, String> {
            let state = directory.join(".state");
            let _ = std::fs::create_dir_all(&state);
            let lease = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .read(true)
                .open(state.join("acp.lock"))
                .map_err(|e| e.to_string())?;
            if lease.try_lock().is_err() {
                return Err("This session is already connected to another ACP client.".into());
            }
            let old = binding(directory, true)?.unwrap_or_default();
            // in /tmp, as upstream: under macOS's long $TMPDIR the socket's path passes the 104 bytes a socket may have
            let short: String = uuid::Uuid::new_v4().simple().to_string().chars().take(12).collect();
            let root = PathBuf::from("/tmp").join(format!("emptyhand-acp-{short}"));
            std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
            let path = root.join("mcp.sock");
            let listener = UnixListener::bind(&path).map_err(|e| e.to_string())?;
            let _ = listener.set_nonblocking(true);
            let mut previous: Vec<String> = old
                .get("names")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .chain(old.get("removed").and_then(Value::as_array).into_iter().flatten())
                .filter_map(|n| n.as_str().map(str::to_string))
                .collect();
            previous.sort();
            previous.dedup();
            let removed: Vec<String> = previous.into_iter().filter(|n| !specs.contains_key(n)).collect();
            // names outside transient state too: losing the socket marker must not enable a global fallback
            let mut info = metadata(directory)?;
            let mut all: Vec<String> = removed.iter().cloned().chain(specs.keys().cloned()).collect();
            all.sort();
            all.dedup();
            info.insert("acp_mcp_names".into(), json!(all));
            emptyhand_core::write_json(&directory.join("session.json"), &Value::Object(info))
                .map_err(|e| e.to_string())?;
            emptyhand_core::write_json(
                &directory.join(MARKER),
                &json!({"socket": emptyhand_core::home::shown(&path),
                "names": specs.keys().collect::<Vec<_>>(), "removed": removed}),
            )
            .map_err(|e| e.to_string())?;
            let slots: Arc<Vec<Arc<Slot>>> = Arc::new(
                specs
                    .iter()
                    .map(|(n, s)| {
                        Arc::new(Slot {
                            name: n.clone(),
                            spec: s.clone(),
                            busy: Mutex::new(()),
                            proc: Mutex::new(None),
                            active: AtomicBool::new(false),
                        })
                    })
                    .collect(),
            );
            let (closed, epoch) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)));
            let thread = {
                let (closed, epoch, slots) = (Arc::clone(&closed), Arc::clone(&epoch), Arc::clone(&slots));
                std::thread::spawn(move || {
                    while !closed.load(Ordering::SeqCst) {
                        let conn = match listener.accept() {
                            Ok((c, _)) => c,
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                std::thread::sleep(Duration::from_millis(50));
                                continue;
                            }
                            Err(_) => break,
                        };
                        let (closed, epoch, slots) = (Arc::clone(&closed), Arc::clone(&epoch), Arc::clone(&slots));
                        let at = epoch.load(Ordering::SeqCst);
                        std::thread::spawn(move || {
                            let mut conn = conn;
                            let _ = conn.set_nonblocking(false);
                            let _ = conn.set_read_timeout(Some(Duration::from_secs(5)));
                            let mut line = String::new();
                            let _ = BufReader::new(&conn).read_line(&mut line);
                            let answer = (|| -> Option<Value> {
                                let msg: Value = serde_json::from_str(line.trim()).ok()?;
                                if closed.load(Ordering::SeqCst) {
                                    return None;
                                }
                                let slot = slots.iter().find(|s| s.name == py::str_of(msg.get("name")))?;
                                let allowed = || !closed.load(Ordering::SeqCst) && epoch.load(Ordering::SeqCst) == at;
                                slot.request(&msg, &allowed).ok().map(|r| json!({"result": r}))
                            })()
                            .unwrap_or_else(|| json!({"error": "Session MCP request failed."}));
                            // servers can put authorization headers or URLs in their errors: never echoed
                            let _ = conn.write_all(format!("{}\n", py::dumps(&answer, true)).as_bytes());
                        });
                    }
                })
            };
            Ok(Self { root, closed, epoch, slots, thread: Mutex::new(Some(thread)), _lease: lease })
        }

        pub fn cancel(&self) {
            self.epoch.fetch_add(1, Ordering::SeqCst);
            for s in self.slots.iter() {
                if s.active.load(Ordering::SeqCst) {
                    s.stop();
                }
            }
        }

        pub fn close(&self) {
            self.closed.store(true, Ordering::SeqCst);
            for s in self.slots.iter() {
                s.stop();
            }
            if let Some(t) = self.thread.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
                let _ = t.join();
            }
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}
