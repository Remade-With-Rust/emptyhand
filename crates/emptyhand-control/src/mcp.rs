//! MCP servers, reached from the command line: `emptyhand mcp tools <server>`, `emptyhand mcp call <server> <tool>`.
//! A port of Freehand's `mcp.py` (v0.1.5).
//!
//! The model keeps its one tool, bash. A session whose person has set up MCP servers is told their names and these
//! two commands in its first message; the model lists a server's tools when it wants them and calls one like any
//! other command. Servers are named under "mcp_servers" in `$EMPTYHAND_HOME/config.json`; `${NAME}` in env and headers
//! is taken from the environment. A server with "command" is started for each call (or kept running behind a socket
//! with `"persistent": true`, where the system has Unix sockets); one with "url" is spoken to over the streamable
//! HTTP transport. This client asks for tools and nothing else: a server's own requests are answered "not supported".

use std::collections::VecDeque;
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use emptyhand_api::{Obj, Value, json, py};

pub const PROTOCOL: &str = "2025-06-18";
pub const TIMEOUT_S: f64 = 120.0;
pub const DAEMON_IDLE_S: f64 = 300.0;

#[derive(Debug)]
pub struct McpError(pub String);

impl std::fmt::Display for McpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

pub type Result<T> = std::result::Result<T, McpError>;

fn err<T>(m: impl Into<String>) -> Result<T> {
    Err(McpError(m.into()))
}

/// `${NAME}` from the environment; a name that is not set becomes nothing.
pub fn expand(value: &str) -> String {
    let mut out = String::new();
    let mut rest = value;
    while let Some(i) = rest.find("${") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 2..];
        match after.find('}') {
            Some(j) if is_name(&after[..j]) => {
                out.push_str(&std::env::var(&after[..j]).unwrap_or_default());
                rest = &after[j + 1..];
            }
            _ => {
                out.push_str("${");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn is_name(s: &str) -> bool {
    let mut c = s.chars();
    c.next().is_some_and(|f| f.is_ascii_alphabetic() || f == '_') && c.all(|x| x.is_ascii_alphanumeric() || x == '_')
}

/// The servers set up in the settings: those with a command or a URL.
pub fn servers(settings: &Obj) -> Obj {
    let Some(Value::Object(found)) = settings.get("mcp_servers") else { return Obj::new() };
    found
        .iter()
        .filter(|(_, v)| v.is_object() && (py::truthy(v.get("command")) || py::truthy(v.get("url"))))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

pub fn describe(spec: &Value) -> String {
    if py::truthy(spec.get("url")) {
        return py::str_of(spec.get("url"));
    }
    let mut parts = vec![py::str_of(spec.get("command"))];
    parts.extend(spec.get("args").and_then(Value::as_array).into_iter().flatten().map(|a| py::str_of(Some(a))));
    parts.join(" ")
}

fn timeout_text(t: f64) -> String {
    py::float_repr(t).trim_end_matches(".0").to_string()
}

// ---- transports --------------------------------------------------------------------------------------------------- //

trait Transport: Send {
    fn send(&mut self, message: &Value) -> Result<()>;
    fn receive(&mut self, timeout: f64) -> Result<Obj>;
    fn close(&mut self);
    fn alive(&mut self) -> bool {
        true
    }
    fn set_timeout(&mut self, _t: f64) {}
    fn set_version(&mut self, _v: &str) {}
}

/// A server started as a process: one JSON message per line, in and out.
struct StdioT {
    child: Child,
    stdin: Option<ChildStdin>,
    inbox: Receiver<Option<Obj>>,
    errors: Arc<Mutex<VecDeque<String>>>,
    broken: Arc<Mutex<bool>>,
    ended: bool,
    err_reader: Option<std::thread::JoinHandle<()>>,
}

impl StdioT {
    fn start(spec: &Value) -> Result<Self> {
        let literal = py::truthy(spec.get("_literal"));
        let value = |v: &Value| if literal { py::str_of(Some(v)) } else { expand(&py::str_of(Some(v))) };
        let command = py::str_of(spec.get("command"));
        let args: Vec<String> =
            spec.get("args").and_then(Value::as_array).into_iter().flatten().map(|a| py::str_of(Some(a))).collect();
        let mut cmd = Command::new(&command);
        cmd.args(&args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        for (k, v) in spec.get("env").and_then(Value::as_object).into_iter().flatten() {
            cmd.env(k, value(v));
        }
        if let Some(cwd) = spec.get("cwd").filter(|c| py::truthy(Some(c))) {
            cmd.current_dir(py::str_of(Some(cwd)));
        }
        let argv = std::iter::once(command.clone()).chain(args).collect::<Vec<_>>().join(" ");
        let mut child = cmd.spawn().map_err(|e| McpError(format!("could not start `{argv}` ({})", os_reason(&e))))?;
        let stdout = child.stdout.take().expect("stdout");
        let stderr = child.stderr.take().expect("stderr");
        let (tx, rx) = channel::<Option<Obj>>();
        let errors = Arc::new(Mutex::new(VecDeque::new()));
        let broken = Arc::new(Mutex::new(false));
        let push = |errors: &Arc<Mutex<VecDeque<String>>>, line: String| {
            if let Ok(mut e) = errors.lock() {
                if e.len() >= 40 {
                    e.pop_front();
                }
                e.push_back(line);
            }
        };
        {
            let (errors, broken) = (Arc::clone(&errors), Arc::clone(&broken));
            std::thread::spawn(move || {
                let mut out = BufReader::new(stdout);
                let mut raw = Vec::new();
                loop {
                    raw.clear();
                    match emptyhand_providers::http::read_line_max(
                        &mut out,
                        &mut raw,
                        emptyhand_providers::http::LINE_MAX,
                    ) {
                        Ok((0, _)) | Err(_) => break,
                        Ok((_, true)) => {
                            // a message that never ends: the server is broken, and holding it would take the memory
                            push(
                                &errors,
                                format!(
                                    "the server wrote a line longer than {} MB on stdout",
                                    emptyhand_providers::http::LINE_MAX >> 20
                                ),
                            );
                            break;
                        }
                        Ok(_) => {}
                    }
                    let line = String::from_utf8_lossy(&raw).trim().to_string();
                    if line.is_empty() {
                        continue;
                    }
                    match serde_json::from_str::<Value>(&line) {
                        Ok(Value::Object(m)) => {
                            let _ = tx.send(Some(m));
                        }
                        // a server that prints something else on stdout: not a message
                        _ => push(&errors, line),
                    }
                }
                if let Ok(mut b) = broken.lock() {
                    *b = true;
                }
                let _ = tx.send(None);
            });
        }
        let err_reader = {
            let errors = Arc::clone(&errors);
            std::thread::spawn(move || {
                // the last lines are kept for error messages: each at most 4 KB, the rest of a longer one read and dropped
                let mut err = BufReader::new(stderr);
                let (mut raw, mut rest) = (Vec::new(), Vec::new());
                loop {
                    raw.clear();
                    let Ok((n, mut cut)) = emptyhand_providers::http::read_line_max(&mut err, &mut raw, 4096) else {
                        break;
                    };
                    if n == 0 {
                        break;
                    }
                    while cut {
                        rest.clear();
                        match emptyhand_providers::http::read_line_max(&mut err, &mut rest, 1 << 16) {
                            Ok((m, c)) if m > 0 => cut = c,
                            _ => cut = false,
                        }
                    }
                    push(&errors, String::from_utf8_lossy(&raw).trim_end().to_string());
                }
            })
        };
        let stdin = child.stdin.take();
        Ok(Self { child, stdin, inbox: rx, errors, broken, ended: false, err_reader: Some(err_reader) })
    }

    fn said(&self) -> String {
        let tail = self.errors.lock().map(|e| e.iter().cloned().collect::<Vec<_>>().join("\n")).unwrap_or_default();
        let tail = tail.trim();
        if tail.is_empty() { String::new() } else { format!("; it said:\n{}", py::last_chars(tail, 2000)) }
    }
}

fn os_reason(e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::NotFound => "No such file or directory".into(),
        std::io::ErrorKind::PermissionDenied => "Permission denied".into(),
        _ => e.to_string(),
    }
}

impl Transport for StdioT {
    fn send(&mut self, message: &Value) -> Result<()> {
        let line = format!("{}\n", py::dumps(message, true));
        let ok = self.stdin.as_mut().is_some_and(|s| s.write_all(line.as_bytes()).and_then(|_| s.flush()).is_ok());
        if !ok {
            if let Ok(mut b) = self.broken.lock() {
                *b = true;
            }
            return err(format!("the server stopped{}", self.said()));
        }
        Ok(())
    }

    fn receive(&mut self, timeout: f64) -> Result<Obj> {
        if self.ended {
            return self.ended_error(timeout);
        }
        match self.inbox.recv_timeout(Duration::from_secs_f64(timeout.max(0.001))) {
            Ok(Some(m)) => Ok(m),
            Err(RecvTimeoutError::Timeout) => {
                err(format!("no answer from the server in {} seconds{}", timeout_text(timeout), self.said()))
            }
            Ok(None) | Err(RecvTimeoutError::Disconnected) => {
                self.ended = true;
                self.ended_error(timeout)
            }
        }
    }

    fn close(&mut self) {
        drop(self.stdin.take());
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None)) && !self.broken.lock().map(|b| *b).unwrap_or(true)
    }
}

impl StdioT {
    fn ended_error(&mut self, timeout: f64) -> Result<Obj> {
        let wait = Duration::from_secs_f64(timeout.clamp(0.0, 0.1));
        let start = std::time::Instant::now();
        loop {
            if let Ok(Some(st)) = self.child.try_wait() {
                // what it wrote last to stderr is read by its own thread: let that thread reach the end first
                let read_by = std::time::Instant::now() + Duration::from_millis(500);
                while self.err_reader.as_ref().is_some_and(|t| !t.is_finished()) && std::time::Instant::now() < read_by
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                let code = st.code().map_or_else(|| "None".to_string(), |c| c.to_string());
                return err(format!("the server stopped (exit status {code}){}", self.said()));
            }
            if start.elapsed() >= wait {
                return err(format!("the server closed its output before replying{}", self.said()));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// A server at a URL: each message is a POST; its answer is one JSON message, or an event stream of them.
struct HttpT {
    url: String,
    headers: Vec<(String, String)>,
    session: Option<String>,
    version: Option<String>,
    inbox: VecDeque<Obj>,
    timeout: f64,
}

impl HttpT {
    fn new(spec: &Value) -> Self {
        let literal = py::truthy(spec.get("_literal"));
        let headers = spec
            .get("headers")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .map(|(k, v)| (k.clone(), if literal { py::str_of(Some(v)) } else { expand(&py::str_of(Some(v))) }))
            .collect();
        Self {
            url: py::str_of(spec.get("url")),
            headers,
            session: None,
            version: None,
            inbox: VecDeque::new(),
            timeout: TIMEOUT_S,
        }
    }

    fn take(&mut self, text: &str) {
        match serde_json::from_str::<Value>(text) {
            Ok(Value::Array(a)) => self.inbox.extend(a.into_iter().filter_map(|m| m.as_object().cloned())),
            Ok(Value::Object(m)) => self.inbox.push_back(m),
            _ => {}
        }
    }
}

impl Transport for HttpT {
    fn send(&mut self, message: &Value) -> Result<()> {
        let mut headers = vec![
            ("Content-Type".to_string(), "application/json".to_string()),
            ("Accept".to_string(), "application/json, text/event-stream".to_string()),
            ("User-Agent".to_string(), format!("emptyhand/{}", emptyhand_core::VERSION)),
        ];
        headers.extend(self.headers.iter().cloned());
        if let Some(s) = &self.session {
            headers.push(("Mcp-Session-Id".into(), s.clone()));
        }
        if let Some(v) = &self.version {
            headers.push(("MCP-Protocol-Version".into(), v.clone()));
        }
        let body = py::dumps(message, true).into_bytes();
        let cancel = emptyhand_api::Cancel::default();
        let mut resp =
            emptyhand_providers::http::post(&self.url, &headers, &body, Duration::from_secs_f64(self.timeout), &cancel)
                .map_err(|e| McpError(format!("could not reach {} ({})", self.url, e.message)))?;
        if resp.status >= 400 {
            let raw = resp.read_all().unwrap_or_default();
            let mut detail: String =
                String::from_utf8_lossy(&raw).chars().take(500).collect::<String>().trim().to_string();
            if detail.is_empty()
                && let Some(how) = resp.header("WWW-Authenticate").filter(|h| !h.trim().is_empty())
            {
                // An empty 401 still says what credential it wants; pass that on to the model.
                detail = format!("WWW-Authenticate: {}", how.chars().take(300).collect::<String>().trim());
            }
            return err(format!(
                "the server answered HTTP {}{}",
                resp.status,
                if detail.is_empty() { String::new() } else { format!(": {detail}") }
            ));
        }
        if let Some(s) = resp.header("Mcp-Session-Id").filter(|s| !s.is_empty()) {
            self.session = Some(s.to_string());
        }
        let kind = resp.header("Content-Type").unwrap_or("").split(';').next().unwrap_or("").trim().to_string();
        if kind == "text/event-stream" {
            let wanted = if message.get("method").is_some() { message.get("id").cloned() } else { None };
            let mut data: Vec<String> = Vec::new();
            let mut line = Vec::new();
            loop {
                line.clear();
                let (n, cut) = emptyhand_providers::http::read_line_max(
                    &mut resp.body,
                    &mut line,
                    emptyhand_providers::http::LINE_MAX,
                )
                .unwrap_or((0, false));
                if cut || data.iter().map(String::len).sum::<usize>() > emptyhand_providers::http::LINE_MAX {
                    return err(format!(
                        "the server sent an event larger than {} MB",
                        emptyhand_providers::http::LINE_MAX >> 20
                    ));
                }
                if n == 0 {
                    break;
                }
                let text = String::from_utf8_lossy(&line).trim_end_matches(['\r', '\n']).to_string();
                if let Some(d) = text.strip_prefix("data:") {
                    data.push(d.trim_start().to_string());
                } else if text.is_empty() && !data.is_empty() {
                    let joined = data.join("\n");
                    self.take(&joined);
                    data.clear();
                    if let Some(w) = &wanted
                        && self.inbox.iter().any(|m| {
                            m.get("id") == Some(w)
                                && m.get("method").is_none()
                                && (m.contains_key("result") || m.contains_key("error"))
                        })
                    {
                        break;
                    }
                }
            }
            if !data.is_empty() {
                let joined = data.join("\n");
                self.take(&joined);
            }
        } else {
            let raw = resp.read_all().unwrap_or_default();
            let text = String::from_utf8_lossy(&raw).into_owned();
            if !text.trim().is_empty() {
                self.take(&text);
            }
        }
        Ok(())
    }

    fn receive(&mut self, _timeout: f64) -> Result<Obj> {
        match self.inbox.pop_front() {
            Some(m) => Ok(m),
            None => err("the server's answer did not hold the reply that was asked for"),
        }
    }

    fn close(&mut self) {}

    fn set_timeout(&mut self, t: f64) {
        self.timeout = t;
    }

    fn set_version(&mut self, v: &str) {
        self.version = Some(v.to_string());
    }
}

// ---- client ------------------------------------------------------------------------------------------------------- //

pub struct Client {
    pub name: String,
    pub timeout: f64,
    n: i64,
    transport: Box<dyn Transport>,
    http: bool,
}

impl Client {
    /// Connect and initialize.
    pub fn open(name: &str, spec: &Value, timeout: f64) -> Result<Self> {
        let http = py::truthy(spec.get("url"));
        let mut transport: Box<dyn Transport> =
            if http { Box::new(HttpT::new(spec)) } else { Box::new(StdioT::start(spec)?) };
        transport.set_timeout(timeout);
        let mut c = Self { name: name.to_string(), timeout, n: 0, transport, http };
        let hello = (|| -> Result<()> {
            let hello = c.request(
                "initialize",
                Some(json!({"protocolVersion": PROTOCOL, "capabilities": {},
                "clientInfo": {"name": "emptyhand", "version": emptyhand_core::VERSION}})),
            )?;
            if c.http {
                let v = hello
                    .get("protocolVersion")
                    .filter(|v| py::truthy(Some(v)))
                    .map_or_else(|| PROTOCOL.to_string(), |v| py::str_of(Some(v)));
                c.transport.set_version(&v);
            }
            c.transport.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
        })();
        if let Err(e) = hello {
            c.transport.close();
            return Err(e);
        }
        Ok(c)
    }

    /// An HTTP client without the initialize handshake (upstream's test constructs one so).
    #[doc(hidden)]
    pub fn open_http_without_handshake(name: &str, spec: &Value, timeout: f64) -> Self {
        let mut t = HttpT::new(spec);
        t.timeout = timeout;
        Self { name: name.to_string(), timeout, n: 0, transport: Box::new(t), http: true }
    }

    pub fn request(&mut self, method: &str, params: Option<Value>) -> Result<Obj> {
        self.n += 1;
        let wanted = self.n;
        let mut msg = json!({"jsonrpc": "2.0", "id": wanted, "method": method});
        if let Some(p) = params.filter(|p| py::truthy(Some(p))) {
            msg["params"] = p;
        }
        self.transport.send(&msg)?;
        loop {
            let m = self.transport.receive(self.timeout)?;
            if let Some(method) = m.get("method") {
                // the server's own request or notification, not our answer
                if let Some(id) = m.get("id") {
                    let reply = if method == "ping" {
                        json!({"jsonrpc": "2.0", "id": id, "result": {}})
                    } else {
                        json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "not supported by this client"}})
                    };
                    self.transport.send(&reply)?;
                }
                continue;
            }
            if m.get("id") != Some(&json!(wanted)) {
                continue;
            }
            if let Some(e) = m.get("error").filter(|e| py::truthy(Some(e))) {
                let text = if e.is_object() { py::str_of(e.get("message")) } else { py::str_of(Some(e)) };
                return err(text);
            }
            return Ok(m.get("result").and_then(Value::as_object).cloned().unwrap_or_default());
        }
    }

    pub fn tools(&mut self) -> Result<Vec<Value>> {
        let mut found = Vec::new();
        let mut cursor: Option<Value> = None;
        let mut cursors: Vec<String> = Vec::new();
        for _ in 0..50 {
            let page = self.request("tools/list", cursor.as_ref().map(|c| json!({"cursor": c})))?;
            found.extend(
                page.get("tools")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter(|t| t.is_object() && py::truthy(t.get("name")))
                    .cloned(),
            );
            cursor = page.get("nextCursor").filter(|c| py::truthy(Some(c))).cloned();
            match &cursor {
                None => return Ok(found),
                Some(Value::String(c)) if !cursors.contains(c) => cursors.push(c.clone()),
                Some(_) => return err("the server returned an invalid or repeated tools/list cursor"),
            }
        }
        err("the server's tool list exceeded 50 pages; the list is incomplete")
    }

    pub fn call(&mut self, tool: &str, arguments: &Value) -> Result<Obj> {
        self.request("tools/call", Some(json!({"name": tool, "arguments": arguments})))
    }

    pub fn alive(&mut self) -> bool {
        self.transport.alive()
    }

    pub fn set_timeout(&mut self, t: f64) {
        self.timeout = t;
        self.transport.set_timeout(t);
    }
}

#[doc(hidden)]
/// A client whose every request is answered from `pages` (tests of the pagination rules).
pub fn client_with_pages(pages: Vec<Obj>) -> Client {
    struct Pages(std::collections::VecDeque<Obj>, Option<Value>);
    impl Transport for Pages {
        fn send(&mut self, message: &Value) -> Result<()> {
            self.1 = message.get("id").cloned();
            Ok(())
        }
        fn receive(&mut self, _t: f64) -> Result<Obj> {
            let page = self.0.pop_front().ok_or_else(|| McpError("no more pages".into()))?;
            let mut m = Obj::new();
            m.insert("id".into(), self.1.clone().unwrap_or(Value::Null));
            m.insert("result".into(), Value::Object(page));
            Ok(m)
        }
        fn close(&mut self) {}
    }
    Client { name: "pages".into(), timeout: 1.0, n: 0, transport: Box::new(Pages(pages.into(), None)), http: false }
}

/// A transport alone, for tests of how a server's stdout is read.
#[doc(hidden)]
pub struct StdioProbe(StdioT);

impl StdioProbe {
    pub fn start(spec: &Value) -> Result<Self> {
        StdioT::start(spec).map(Self)
    }
    pub fn receive(&mut self, timeout: f64) -> Result<Obj> {
        self.0.receive(timeout)
    }
    pub fn running(&mut self) -> bool {
        matches!(self.0.child.try_wait(), Ok(None))
    }
    pub fn kill(&mut self) {
        let _ = self.0.child.kill();
        let _ = self.0.child.wait();
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.transport.close();
    }
}

/// What the `mcp` command talks to: a fresh client, or a persistent server's daemon.
pub enum Connection {
    Fresh(Client),
    /// A server an ACP client supplied, through the session's broker.
    Remote(crate::acp_mcp::Remote),
    #[cfg(unix)]
    Persistent(persistent::PersistentClient),
}

impl Connection {
    pub fn tools(&mut self) -> Result<Vec<Value>> {
        match self {
            Connection::Fresh(c) => c.tools(),
            Connection::Remote(r) => r.tools(),
            #[cfg(unix)]
            Connection::Persistent(p) => p.tools(),
        }
    }

    pub fn call(&mut self, tool: &str, arguments: &Value) -> Result<Obj> {
        match self {
            Connection::Fresh(c) => c.call(tool, arguments),
            Connection::Remote(r) => r.call(tool, arguments),
            #[cfg(unix)]
            Connection::Persistent(p) => p.call(tool, arguments),
        }
    }
}

/// A persistent stdio server on a system with Unix sockets, else a fresh client per call.
pub fn open_client(name: &str, spec: &Value, timeout: f64) -> Result<Connection> {
    if spec.get("_acp_socket").is_some() {
        return Ok(Connection::Remote(crate::acp_mcp::Remote::new(name, spec, timeout)));
    }
    #[cfg(unix)]
    if py::truthy(spec.get("persistent")) && !py::truthy(spec.get("url")) {
        return persistent::PersistentClient::open(name, spec, timeout).map(Connection::Persistent);
    }
    Client::open(name, spec, timeout).map(Connection::Fresh)
}

/// A tool's result as text: its text parts, and for anything else (an image, a resource) where it was saved or
/// what it is.
pub fn result_text(result: &Obj, save_dir: Option<&Path>) -> String {
    use base64::Engine;
    let mut out: Vec<String> = Vec::new();
    for part in result.get("content").and_then(Value::as_array).into_iter().flatten() {
        if !part.is_object() {
            continue;
        }
        match part.get("type").and_then(Value::as_str) {
            Some("text") => out.push(py::str_of(part.get("text").or(Some(&json!(""))))),
            Some(kind @ ("image" | "audio")) if py::truthy(part.get("data")) => {
                let mime = part
                    .get("mimeType")
                    .filter(|m| py::truthy(Some(m)))
                    .map_or_else(|| "application/octet-stream".into(), |m| py::str_of(Some(m)));
                let subtype = mime.split_once('/').map_or(mime.as_str(), |(_, s)| s);
                let raw_ext =
                    subtype.split('+').next().unwrap_or("").split(';').next().unwrap_or("").trim().to_lowercase();
                let ext = if !raw_ext.is_empty()
                    && raw_ext.len() <= 10
                    && raw_ext.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
                {
                    raw_ext
                } else {
                    "bin".into()
                };
                let folder = save_dir.map(Path::to_path_buf).unwrap_or_else(|| {
                    let d = std::env::temp_dir().join(format!("emptyhand-mcp-{}", uuid::Uuid::new_v4().simple()));
                    let _ = std::fs::create_dir_all(&d);
                    d
                });
                let path = folder.join(format!("{kind}-{}.{ext}", out.len() + 1));
                match base64::engine::general_purpose::STANDARD
                    .decode(py::str_of(part.get("data")).as_bytes())
                    .map_err(|e| e.to_string())
                    .and_then(|b| std::fs::write(&path, b).map_err(|e| e.to_string()))
                {
                    Ok(()) => out.push(format!("[{kind} ({mime}) saved to {}]", path.display())),
                    Err(e) => out.push(format!("[{kind} ({mime}) could not be saved: {e}]")),
                }
            }
            Some("resource") if part.get("resource").is_some_and(Value::is_object) => {
                let res = &part["resource"];
                out.push(match res.get("text") {
                    Some(t) if !t.is_null() => py::str_of(Some(t)),
                    _ => format!("[resource {}]", py::str_of(res.get("uri"))),
                });
            }
            Some("resource_link") => out.push(format!("[resource {}]", py::str_of(part.get("uri")))),
            _ => out.push(py::dumps(part, false)),
        }
    }
    if out.is_empty() && result.get("structuredContent").is_some_and(|v| !v.is_null()) {
        out.push(indent1(&result["structuredContent"]));
    }
    out.join("\n")
}

/// `json.dumps(value, ensure_ascii=False, indent=1)`.
pub fn indent1(v: &Value) -> String {
    let mut raw = Vec::new();
    let fmt = serde_json::ser::PrettyFormatter::with_indent(b" ");
    let mut ser = serde_json::Serializer::with_formatter(&mut raw, fmt);
    let _ = serde::Serialize::serialize(v, &mut ser);
    String::from_utf8(raw).unwrap_or_default()
}

/// What a session's first message says about the servers (`emptyhand_session::mcp_note`).
pub fn note(names: &[String], command: &str) -> String {
    emptyhand_session::mcp_note(names, command)
}

/// The socket a persistent server's daemon listens on (changes when its command, args, cwd or env change).
pub fn socket_path(name: &str, spec: &Value) -> PathBuf {
    use sha2::{Digest, Sha256};
    let mut env: Vec<(String, String)> = spec
        .get("env")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(k, v)| (k.clone(), expand(&py::str_of(Some(v)))))
        .collect();
    env.sort();
    let env_obj: Obj = env.into_iter().map(|(k, v)| (k, json!(v))).collect();
    let mut sig = Obj::new();
    sig.insert("args".into(), spec.get("args").cloned().unwrap_or(json!([])));
    sig.insert("command".into(), spec.get("command").cloned().unwrap_or(Value::Null));
    sig.insert("cwd".into(), spec.get("cwd").cloned().unwrap_or(Value::Null));
    sig.insert("env".into(), Value::Object(env_obj));
    let digest = Sha256::digest(py::dumps(&Value::Object(sig), true).as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    let root = emptyhand_core::home::home().join("mcp");
    let _ = std::fs::create_dir_all(&root);
    let short: String =
        name.chars().map(|c| if c.is_ascii_alphanumeric() || "_.-".contains(c) { c } else { '_' }).take(20).collect();
    let path = root.join(format!("{short}-{}.sock", &hex[..12]));
    if path.as_os_str().len() > 96 {
        #[cfg(unix)]
        let uid = unsafe_free_uid();
        #[cfg(not(unix))]
        let uid = 0;
        return std::env::temp_dir().join(format!("eh-mcp-{uid}-{}.sock", &hex[..12]));
    }
    path
}

#[cfg(unix)]
fn unsafe_free_uid() -> u32 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(emptyhand_core::home::home()).map(|m| m.uid()).unwrap_or(0)
}

#[cfg(unix)]
pub mod persistent {
    //! One stdio server kept alive behind a 0600 Unix domain socket until idle (`"persistent": true`).
    use super::*;
    use std::io::BufRead as _;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::os::unix::net::{UnixListener, UnixStream};

    fn socket_id(path: &Path) -> Option<(u64, u64)> {
        std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
    }

    /// Match device and inode so a dying daemon or racing client never removes a fresh daemon's socket.
    pub fn unlink_socket(path: &Path, ident: Option<(u64, u64)>) {
        if ident.is_some() && socket_id(path) == ident {
            let _ = std::fs::remove_file(path);
        }
    }

    pub fn sock_call(path: &Path, payload: &Value, timeout: f64) -> Result<Obj> {
        use std::io::Read;
        if !(timeout > 0.0 && timeout.is_finite()) {
            return err("timeout must be a positive finite number");
        }
        let mut s = UnixStream::connect(path)
            .map_err(|e| McpError(format!("the persistent MCP proxy could not be reached ({})", os_reason(&e))))?;
        let t = Some(Duration::from_secs_f64(timeout));
        let _ = s.set_read_timeout(t);
        let _ = s.set_write_timeout(t);
        let body = format!("{}\n", py::dumps(payload, false));
        let io = |e: std::io::Error| {
            if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) {
                McpError(format!("no answer from the server in {} seconds", timeout_text(timeout)))
            } else {
                McpError(format!("the persistent MCP proxy could not be reached ({})", os_reason(&e)))
            }
        };
        s.write_all(body.as_bytes()).map_err(io)?;
        let _ = s.shutdown(std::net::Shutdown::Write);
        let mut buf = Vec::new();
        s.read_to_end(&mut buf).map_err(io)?;
        let raw = String::from_utf8_lossy(&buf).trim().to_string();
        if raw.is_empty() {
            return err("the persistent MCP proxy closed without answering");
        }
        let Ok(Value::Object(data)) = serde_json::from_str::<Value>(&raw) else {
            return err("the persistent MCP proxy returned an invalid reply");
        };
        if let Some(e) = data.get("error").filter(|e| py::truthy(Some(e))) {
            return err(py::str_of(Some(e)));
        }
        Ok(data)
    }

    /// Keep one stdio server alive behind the socket until idle for `idle_s` seconds.
    pub fn serve_daemon(name: &str, spec: &Value, idle_s: f64) -> i32 {
        let path = socket_path(name, spec);
        let _ = std::fs::remove_file(&path);
        let Ok(listener) = UnixListener::bind(&path) else { return 1 };
        let ident = socket_id(&path);
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        let _ = listener.set_nonblocking(true);
        let release = || unlink_socket(&path, ident);
        let mut spec = spec.clone();
        spec["persistent"] = json!(false);
        let Ok(mut client) = Client::open(name, &spec, TIMEOUT_S) else {
            release();
            return 0;
        };
        let mut last = std::time::Instant::now();
        while last.elapsed().as_secs_f64() < idle_s && client.alive() {
            let conn = match listener.accept() {
                Ok((c, _)) => c,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                Err(_) => continue,
            };
            let mut conn = conn;
            let _ = conn.set_nonblocking(false);
            let _ = conn.set_read_timeout(Some(Duration::from_secs_f64(TIMEOUT_S)));
            let mut line = String::new();
            let _ = BufReader::new(&conn).read_line(&mut line);
            let req: Value =
                serde_json::from_str(if line.trim().is_empty() { "{}" } else { line.trim() }).unwrap_or(json!({}));
            let t = req
                .get("timeout")
                .filter(|t| t.is_number())
                .and_then(Value::as_f64)
                .filter(|t| *t > 0.0 && t.is_finite())
                .unwrap_or(TIMEOUT_S);
            client.set_timeout(t);
            let reply = match req.get("op").and_then(Value::as_str) {
                Some("ping") => {
                    if client.alive() {
                        json!({"ok": true})
                    } else {
                        json!({"error": "the server stopped"})
                    }
                }
                Some("tools") => client.tools().map(|t| json!({"tools": t})).unwrap_or_else(|e| json!({"error": e.0})),
                Some("call") => client
                    .call(&py::str_or_empty(req.get("tool")), &req.get("arguments").cloned().unwrap_or(json!({})))
                    .map(|r| json!({"result": r}))
                    .unwrap_or_else(|e| json!({"error": e.0})),
                Some("stop") => {
                    release();
                    let _ = conn.write_all(b"{\"ok\":true}\n");
                    break;
                }
                op => {
                    json!({"error": format!("unknown op {}", op.map_or_else(|| "None".to_string(), |o| format!("'{o}'")))})
                }
            };
            let dead = !client.alive();
            if dead {
                release(); // the next call starts a fresh daemon right away
            }
            let _ = conn.write_all(format!("{}\n", py::dumps(&reply, false)).as_bytes());
            if dead {
                break;
            }
            last = std::time::Instant::now();
        }
        release();
        0
    }

    pub struct PersistentClient {
        sock: PathBuf,
        timeout: f64,
    }

    impl PersistentClient {
        pub fn open(name: &str, spec: &Value, timeout: f64) -> Result<Self> {
            let sock = socket_path(name, spec);
            if sock.exists() {
                let ident = socket_id(&sock);
                if sock_call(&sock, &json!({"op": "ping"}), 2.0).is_ok() {
                    return Ok(Self { sock, timeout });
                }
                unlink_socket(&sock, ident);
            }
            let exe = std::env::current_exe().map_err(|e| McpError(e.to_string()))?;
            let _ = Command::new(exe)
                .args(["mcp", "_daemon", name])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
            let deadline = std::time::Instant::now() + Duration::from_secs_f64(timeout.min(15.0));
            while std::time::Instant::now() < deadline {
                if sock.exists() && sock_call(&sock, &json!({"op": "ping"}), 2.0).is_ok() {
                    return Ok(Self { sock, timeout });
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            err("the persistent server did not start in time")
        }

        pub fn tools(&mut self) -> Result<Vec<Value>> {
            Ok(sock_call(&self.sock, &json!({"op": "tools", "timeout": self.timeout}), self.timeout)?
                .get("tools")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default())
        }

        pub fn call(&mut self, tool: &str, arguments: &Value) -> Result<Obj> {
            Ok(sock_call(
                &self.sock,
                &json!({"op": "call", "tool": tool, "arguments": arguments, "timeout": self.timeout}),
                self.timeout,
            )?
            .get("result")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default())
        }
    }
}
