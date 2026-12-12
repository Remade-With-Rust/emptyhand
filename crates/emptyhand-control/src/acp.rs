//! ACP v1 over newline-delimited JSON-RPC on stdio (`emptyhand acp`), for editors such as Zed: no change to the
//! agent's tools or loop. A port of Freehand's `acp.py` (v0.1.5).

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use emptyhand_api::{Obj, Value, json, py};
use emptyhand_session as session;

use crate::acp_mcp;
use crate::control::{self, Controller};

pub const MAX_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug)]
pub struct RpcError(pub i64, pub String);

fn rpc<T>(code: i64, msg: &str) -> Result<T, RpcError> {
    Err(RpcError(code, msg.to_string()))
}

fn string(obj: &Obj, key: &str) -> Result<String, RpcError> {
    match obj.get(key) {
        Some(Value::String(s)) if !s.is_empty() && !s.contains('\0') => Ok(s.clone()),
        _ => rpc(-32602, &format!("{key} must be a nonempty string.")),
    }
}

/// A prompt's content blocks as (text, images).
pub fn content(blocks: Option<&Value>) -> Result<(String, control::Images), RpcError> {
    use base64::Engine;
    let Some(Value::Array(blocks)) = blocks.filter(|b| b.as_array().is_some_and(|a| !a.is_empty())) else {
        return rpc(-32602, "prompt must be a nonempty list of content blocks.");
    };
    let (mut texts, mut images) = (Vec::new(), Vec::new());
    for block in blocks {
        let Some(block) = block.as_object() else { return rpc(-32602, "Content blocks must be objects.") };
        match block.get("type").and_then(Value::as_str) {
            Some("text") => match block.get("text") {
                Some(Value::String(t)) => texts.push(t.clone()),
                _ => return rpc(-32602, "Text content must be a string."),
            },
            Some("resource_link") => texts.push(format!("{}: {}", string(block, "name")?, string(block, "uri")?)),
            Some(kind @ ("image" | "resource")) => {
                let resource =
                    if kind == "image" { Some(block) } else { block.get("resource").and_then(Value::as_object) };
                let Some(resource) = resource else { return rpc(-32602, "resource must be an object.") };
                let label = if kind == "image" { "image".to_string() } else { string(resource, "uri")? };
                if kind == "resource"
                    && let Some(Value::String(t)) = resource.get("text")
                {
                    texts.push(format!("{label}:\n{t}"));
                    continue;
                }
                let raw = string(resource, if kind == "image" { "data" } else { "blob" })?;
                let Ok(data) = base64::engine::general_purpose::STANDARD.decode(raw.as_bytes()) else {
                    return rpc(-32602, "Invalid base64 content.");
                };
                let mime = resource.get("mimeType").and_then(Value::as_str).unwrap_or("");
                if mime.starts_with("image/") {
                    let ok = control::image_part(&data).is_some_and(|p| {
                        p["image_url"].as_str().is_some_and(|u| u.starts_with(&format!("data:{mime};")))
                    });
                    if !ok {
                        return rpc(-32602, "Unsupported image format or mismatched MIME type.");
                    }
                    images.push((label, data));
                } else if kind == "resource" {
                    match String::from_utf8(data) {
                        Ok(t) => texts.push(format!("{label}:\n{t}")),
                        Err(_) => return rpc(-32602, "Binary resources other than images are not supported."),
                    }
                } else {
                    return rpc(-32602, "Image content requires a supported image MIME type.");
                }
            }
            _ => return rpc(-32602, "Unsupported prompt content type."),
        }
    }
    let text = texts.join("\n\n");
    if images.len() > control::IMAGES_MAX || !(!text.trim().is_empty() || !images.is_empty()) {
        return rpc(-32602, "The prompt is empty or contains too many images (maximum 8).");
    }
    Ok((text, images))
}

type Write_ = Arc<dyn Fn(Value) + Send + Sync>;
type Finish = Arc<dyn Fn(Value, Value) + Send + Sync>;

#[derive(Default)]
struct ConvState {
    active: bool,
    cancelled: bool,
    status: String,
    not_sent: bool,
    tool: Option<String>,
    output: String,
}

pub struct Conversation {
    ctl: Arc<Controller>,
    broker: Mutex<Option<acp_mcp::Broker>>,
    write: Write_,
    state: Arc<Mutex<ConvState>>,
    cancel_lock: Arc<Mutex<()>>,
    listener: u64,
    finished: Mutex<Option<std::thread::JoinHandle<()>>>,
}

fn update(write: &Write_, sid: &str, upd: Value) {
    write(json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": upd}}));
}

fn text_update(write: &Write_, sid: &str, kind: &str, text: &str) {
    if !text.is_empty() {
        update(write, sid, json!({"sessionUpdate": kind, "content": {"type": "text", "text": text}}));
    }
}

fn start_tool(write: &Write_, sid: &str, st: &mut ConvState, event: &Value) {
    let id = uuid::Uuid::new_v4().simple().to_string();
    st.tool = Some(id.clone());
    st.output.clear();
    let args = event.get("args").cloned().filter(Value::is_object).unwrap_or(json!({}));
    let name = event.get("name").and_then(Value::as_str).unwrap_or("tool");
    let title = args
        .get("description")
        .filter(|d| py::truthy(Some(d)))
        .map_or_else(|| name.to_string(), |d| py::str_of(Some(d)));
    update(
        write,
        sid,
        json!({"sessionUpdate": "tool_call", "toolCallId": id, "title": title,
                              "kind": if name == "bash" { "execute" } else { "other" }, "status": "in_progress", "rawInput": args}),
    );
}

fn tool_update(write: &Write_, sid: &str, st: &ConvState, text: &str, status: &str) {
    if let Some(id) = &st.tool {
        update(
            write,
            sid,
            json!({"sessionUpdate": "tool_call_update", "toolCallId": id, "status": status,
                                  "content": [{"type": "content", "content": {"type": "text", "text": text}}]}),
        );
    }
}

impl Conversation {
    fn new(ctl: Arc<Controller>, broker: Option<acp_mcp::Broker>, write: Write_) -> Arc<Self> {
        let state = Arc::new(Mutex::new(ConvState { status: "error".into(), ..Default::default() }));
        let sid = ctl.dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let listener = {
            let (state, write, sid) = (Arc::clone(&state), Arc::clone(&write), sid.clone());
            ctl.listen(Box::new(move |event: &Value| {
                let mut st = state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if !st.active {
                    return;
                }
                let kind = event.get("type").and_then(Value::as_str).unwrap_or("");
                match kind {
                    "text" | "reasoning" => text_update(
                        &write,
                        &sid,
                        if kind == "text" { "agent_message_chunk" } else { "agent_thought_chunk" },
                        &py::str_or_empty(event.get("delta")),
                    ),
                    "retry" | "transport_fallback" => text_update(
                        &write,
                        &sid,
                        "agent_message_chunk",
                        "\n\n[Retrying the model request; partial output may repeat.]\n\n",
                    ),
                    "tool_start" => start_tool(&write, &sid, &mut st, event),
                    "tool_output" if st.tool.is_some() => {
                        let joined = st.output.clone() + &py::str_or_empty(event.get("delta"));
                        st.output = py::take_chars(&joined, control::OUTPUT_MAX).to_string();
                        let out = st.output.clone();
                        tool_update(&write, &sid, &st, &out, "in_progress");
                    }
                    "tool_end" => {
                        tool_update(
                            &write,
                            &sid,
                            &st,
                            &py::str_or_empty(event.get("output")),
                            if py::truthy(event.get("ok")) { "completed" } else { "failed" },
                        );
                        st.tool = None;
                    }
                    "turn_end" => {
                        st.status = py::str_of(event.get("status"));
                        st.not_sent = st.status == "error" && py::truthy(event.get("not_sent"));
                        if !matches!(st.status.as_str(), "replied" | "interrupted" | "error") {
                            text_update(&write, &sid, "agent_message_chunk", &py::str_or_empty(event.get("summary")));
                        }
                    }
                    _ => {}
                }
            }))
        };
        Arc::new(Self {
            ctl,
            broker: Mutex::new(broker),
            write,
            state,
            cancel_lock: Arc::new(Mutex::new(())),
            listener,
            finished: Mutex::new(None),
        })
    }

    fn sid(&self) -> String {
        self.ctl.dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    pub fn active(&self) -> bool {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner).active
    }

    fn prompt(self: &Arc<Self>, rid: Value, blocks: Option<&Value>, finish: Finish) -> Result<(), RpcError> {
        let (text, images) = content(blocks)?;
        {
            let mut st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if st.active {
                return rpc(-32000, "A prompt is already running in this session.");
            }
            let problem = session::credentials_problem(
                &self.ctl.agent.lock().unwrap_or_else(std::sync::PoisonError::into_inner).cfg,
            );
            if problem.is_some() {
                return rpc(-32000, "Authentication required. Run `emptyhand login` in a terminal first.");
            }
            *st = ConvState { active: true, status: "error".into(), ..Default::default() };
        }
        if let Err(e) = self.ctl.send(&text, images, "steer") {
            self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner).active = false;
            return Err(RpcError(
                -32000,
                if e.0.contains("another Emptyhand") { "Session is busy or unavailable.".into() } else { e.0 },
            ));
        }
        let me = Arc::clone(self);
        let handle = std::thread::Builder::new().name("emptyhand-acp-prompt".into()).spawn(move || {
            me.ctl.join();
            let _wait_for_cancel = me.cancel_lock.lock();
            let mut st = me.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if st.tool.is_some() {
                let out = st.output.clone();
                tool_update(&me.write, &me.sid(), &st, &out, "failed");
                st.tool = None;
            }
            let reasons: BTreeMap<&str, &str> = [("replied", "end_turn"), ("done", "end_turn"), ("stopped_refusal", "refusal"),
                ("stopped_max_turns", "max_turn_requests"), ("context_full", "max_tokens")].into_iter().collect();
            let reply = if st.not_sent {
                json!({"error": {"code": -32000, "message": "Session is running in another Emptyhand process; the prompt was not sent."}})
            } else if st.cancelled || st.status == "interrupted" {
                json!({"result": {"stopReason": "cancelled"}})
            } else if let Some(r) = reasons.get(st.status.as_str()) {
                json!({"result": {"stopReason": r}})
            } else {
                json!({"error": {"code": -32603, "message": "The Emptyhand turn failed or reached a usage limit."}})
            };
            st.active = false;
            drop(st);
            finish(rid, reply);
        }).map_err(|e| RpcError(-32603, e.to_string()))?;
        *self.finished.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(handle);
        Ok(())
    }

    pub fn cancel(&self) {
        let _held = self.cancel_lock.lock();
        {
            let mut st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if !st.active {
                return;
            }
            st.cancelled = true;
        }
        self.ctl.interrupt();
        if let Some(b) = self.broker.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref() {
            b.cancel();
        }
    }

    fn replay(&self) {
        use base64::Engine;
        let sid = self.sid();
        let mut st = ConvState::default();
        for event in control::history(&self.ctl.dir) {
            let kind = event.get("type").and_then(Value::as_str).unwrap_or("");
            match kind {
                "user" | "assistant" | "thought" => {
                    let k = match kind {
                        "user" => "user_message_chunk",
                        "assistant" => "agent_message_chunk",
                        _ => "agent_thought_chunk",
                    };
                    text_update(&self.write, &sid, k, &py::str_or_empty(event.get("text")));
                    for name in event.get("pictures").and_then(Value::as_array).into_iter().flatten() {
                        let path = self.ctl.dir.join("images").join(py::str_of(Some(name)));
                        if let Some((data, mime)) = self.ctl.image_file(&path.to_string_lossy()) {
                            update(
                                &self.write,
                                &sid,
                                json!({"sessionUpdate": "user_message_chunk", "content": {"type": "image",
                                "mimeType": mime, "data": base64::engine::general_purpose::STANDARD.encode(&data)}}),
                            );
                        }
                    }
                }
                "tool" => {
                    start_tool(&self.write, &sid, &mut st, &event);
                    tool_update(
                        &self.write,
                        &sid,
                        &st,
                        &py::str_or_empty(event.get("output")),
                        if py::truthy(event.get("ok")) { "completed" } else { "failed" },
                    );
                    st.tool = None;
                }
                _ => {}
            }
        }
    }

    pub fn close(&self) {
        self.cancel();
        self.ctl.closed.store(true, std::sync::atomic::Ordering::SeqCst);
        let h = self.finished.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        if let Some(h) = h {
            let _ = h.join();
        }
        if let Some(b) = self.broker.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
            b.close();
        }
        self.ctl.unlisten(self.listener);
    }
}

pub struct Server {
    write: Write_,
    overrides: Obj,
    initialized: Mutex<bool>,
    sessions: Mutex<BTreeMap<String, Arc<Conversation>>>,
    pending: Arc<Mutex<BTreeSet<String>>>,
    lock: Arc<Mutex<()>>,
}

fn id_key(v: &Value) -> String {
    py::dumps(v, true)
}

impl Server {
    pub fn new(write: Write_, overrides: Obj) -> Arc<Self> {
        Arc::new(Self {
            write,
            overrides,
            initialized: Mutex::new(false),
            sessions: Mutex::new(BTreeMap::new()),
            pending: Arc::new(Mutex::new(BTreeSet::new())),
            lock: Arc::new(Mutex::new(())),
        })
    }

    fn finisher(&self) -> Finish {
        let (write, pending, lock) = (Arc::clone(&self.write), Arc::clone(&self.pending), Arc::clone(&self.lock));
        Arc::new(move |rid: Value, reply: Value| {
            let _g = lock.lock();
            let mut msg = json!({"jsonrpc": "2.0", "id": rid});
            for (k, v) in reply.as_object().into_iter().flatten() {
                msg[k] = v.clone();
            }
            write(msg);
            pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&id_key(&rid));
        })
    }

    pub fn receive(self: &Arc<Self>, raw: &[u8]) {
        let msg: Value = match std::str::from_utf8(raw).ok().and_then(|t| serde_json::from_str(t).ok()) {
            Some(m) => m,
            None => {
                (self.write)(
                    json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "Parse error"}}),
                );
                return;
            }
        };
        let valid_id = |v: &Value| v.is_null() || v.is_string() || v.is_i64() || v.is_u64();
        let ok = msg.is_object()
            && msg.get("jsonrpc") == Some(&json!("2.0"))
            && msg.get("method").is_some_and(Value::is_string)
            && msg.get("id").is_none_or(valid_id);
        if !ok {
            (self.write)(
                json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32600, "message": "Invalid request"}}),
            );
            return;
        }
        let method = py::str_of(msg.get("method"));
        let rid = msg.get("id").cloned().unwrap_or(Value::Null);
        let notification = msg.get("id").is_none();
        if notification && method != "session/cancel" {
            return;
        }
        if !notification {
            let _g = self.lock.lock();
            let mut pending = self.pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if !pending.insert(id_key(&rid)) {
                // never a second response bearing the id of the still-running request
                (self.write)(
                    json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32600, "message": "Duplicate outstanding request id"}}),
                );
                return;
            }
        }
        let result = (|| -> Result<Value, RpcError> {
            let params = match msg.get("params") {
                None => Obj::new(),
                Some(Value::Object(p)) => p.clone(),
                Some(_) => return rpc(-32602, "params must be an object."),
            };
            self.dispatch(&method, &params, rid.clone())
        })();
        if method == "session/prompt" && result.is_ok() {
            return;
        }
        let reply = match result {
            Ok(r) => json!({"result": r}),
            Err(RpcError(code, message)) => json!({"error": {"code": code, "message": message}}),
        };
        if !notification {
            (self.finisher())(rid, reply);
        }
    }

    fn dispatch(self: &Arc<Self>, method: &str, params: &Obj, rid: Value) -> Result<Value, RpcError> {
        if method == "initialize" {
            let mut init = self.initialized.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if *init {
                return rpc(-32600, "Already initialized.");
            }
            let pv = params.get("protocolVersion");
            if !pv.is_some_and(|v| (v.is_i64() || v.is_u64()) && v.as_i64().is_some_and(|n| n >= 1)) {
                return rpc(-32602, "protocolVersion must be a positive integer.");
            }
            if params.get("clientCapabilities").is_some_and(|c| !c.is_object()) {
                return rpc(-32602, "clientCapabilities must be an object.");
            }
            *init = true;
            return Ok(
                json!({"protocolVersion": 1, "agentInfo": {"name": "emptyhand", "version": emptyhand_core::VERSION},
                "agentCapabilities": {"loadSession": true, "promptCapabilities": {"image": true, "embeddedContext": true},
                                      "mcpCapabilities": {"http": true, "sse": false}}, "authMethods": []}),
            );
        }
        if !*self.initialized.lock().unwrap_or_else(std::sync::PoisonError::into_inner) {
            return rpc(-32600, "Initialize the connection first.");
        }
        if method == "session/new" || method == "session/load" {
            return self.open(params, method == "session/load");
        }
        if method != "session/prompt" && method != "session/cancel" {
            return rpc(-32601, "Method not found");
        }
        let sid = string(params, "sessionId")?;
        let conv = self.sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&sid).cloned();
        let Some(conv) = conv else { return rpc(-32602, "Unknown sessionId; create or load the session first.") };
        if method == "session/cancel" {
            conv.cancel();
        } else {
            conv.prompt(rid, params.get("prompt"), self.finisher())?;
        }
        Ok(json!({}))
    }

    fn open(self: &Arc<Self>, params: &Obj, load: bool) -> Result<Value, RpcError> {
        let n = self.sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner).len();
        let known_id = params
            .get("sessionId")
            .and_then(Value::as_str)
            .is_some_and(|s| self.sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner).contains_key(s));
        if n >= 64 && (!load || !known_id) {
            return rpc(-32001, "Too many open sessions; start another ACP connection.");
        }
        let cwd = PathBuf::from(string(params, "cwd")?);
        if !cwd.is_absolute() || !cwd.is_dir() {
            return rpc(-32602, "cwd must be an existing absolute directory.");
        }
        let cwd = resolve(&cwd);
        let invalid = || RpcError(-32602, "Invalid session or MCP configuration.".into());
        let specs = acp_mcp::validate(params.get("mcpServers"), &cwd).map_err(|_| invalid())?;
        let directory = if load {
            let sid = string(params, "sessionId")?;
            let ok = sid.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
                && sid.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c));
            if !ok {
                return rpc(-32602, "Invalid sessionId.");
            }
            let d = session::sessions_dir().join(&sid);
            let is_link = std::fs::symlink_metadata(&d).is_ok_and(|m| m.file_type().is_symlink());
            if is_link || !d.join("config.json").is_file() {
                return rpc(-32602, "Session not found.");
            }
            let config: Value = serde_json::from_slice(&std::fs::read(d.join("config.json")).unwrap_or_default())
                .map_err(|_| invalid())?;
            if resolve(Path::new(&py::str_of(config.get("workdir")))) != cwd {
                return rpc(-32602, "cwd does not match the saved session directory.");
            }
            let old = self.sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&sid).cloned();
            if let Some(old) = old {
                if old.active() {
                    return rpc(-32000, "Cannot load a session while a prompt is running.");
                }
                old.close();
                self.sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&sid);
            }
            d
        } else {
            session::create_with(&cwd, true, &self.overrides, None, true, &[])
                .map_err(|_| RpcError(-32603, "Emptyhand could not complete the request.".into()))?
        };
        let broker = acp_mcp::Broker::open(&directory, &specs).map_err(|_| invalid())?;
        let ctl = Controller::open(&directory, &cwd)
            .map_err(|_| RpcError(-32603, "Emptyhand could not complete the request.".into()))?;
        if ctl.locked_elsewhere() {
            ctl.closed.store(true, std::sync::atomic::Ordering::SeqCst);
            if let Some(b) = broker {
                b.close();
            }
            return rpc(-32000, "Session is running in another Emptyhand process.");
        }
        let known = acp_mcp::servers(&session::load_settings(), &directory).map_err(|_| invalid())?;
        let names: Vec<String> =
            known.iter().filter(|(_, s)| !py::truthy(s.get("_acp_removed"))).map(|(n, _)| n.clone()).collect();
        *ctl.mcp_names.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(names.clone());
        if load && !ctl.fresh() {
            let list = if names.is_empty() {
                "No MCP servers.".to_string()
            } else {
                session::mcp_note(&names, &format!("{} mcp", session::own_command()))
            };
            *ctl.mcp_refresh.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(format!(
                "<context>\nMCP connections have been refreshed for this session. The current server list replaces the earlier list.\n{list}\n</context>"
            ));
        }
        let conv = Conversation::new(Arc::clone(&ctl), broker, Arc::clone(&self.write));
        if load {
            conv.replay();
        }
        let sid = directory.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(sid.clone(), conv);
        Ok(if load { json!({}) } else { json!({"sessionId": sid}) })
    }

    pub fn close(&self) {
        let convs: Vec<Arc<Conversation>> =
            self.sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner).values().cloned().collect();
        for c in &convs {
            c.cancel();
        }
        for c in &convs {
            c.close();
        }
    }
}

fn resolve(p: &Path) -> PathBuf {
    let c = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let s = c.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => c,
    }
}

/// Bounded output: memory stays bounded however slowly the client reads, and a client that leaves one message unread
/// for STALL_S counts as gone.
pub struct StdoutWire {
    tx: SyncSender<Vec<u8>>,
    stopped: Arc<std::sync::atomic::AtomicBool>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

pub const STALL_S: u64 = 5;

impl StdoutWire {
    pub fn start() -> Arc<Self> {
        let (tx, rx): (SyncSender<Vec<u8>>, Receiver<Vec<u8>>) = sync_channel(128);
        let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let st = Arc::clone(&stopped);
        let thread = std::thread::Builder::new()
            .name("emptyhand-acp-stdout".into())
            .spawn(move || {
                // a writer thread per message, so one the client never reads cannot hold up the rest beyond STALL_S
                let mut out = std::io::stdout();
                while let Ok(data) = rx.recv() {
                    let (done_tx, done_rx) = std::sync::mpsc::channel::<bool>();
                    let mut handle = std::io::stdout();
                    std::thread::spawn(move || {
                        let ok = handle.write_all(&data).and_then(|_| handle.flush()).is_ok();
                        let _ = done_tx.send(ok);
                    });
                    match done_rx.recv_timeout(Duration::from_secs(STALL_S)) {
                        Ok(true) => {}
                        _ => {
                            st.store(true, std::sync::atomic::Ordering::SeqCst);
                            break;
                        }
                    }
                }
                let _ = out.flush();
                st.store(true, std::sync::atomic::Ordering::SeqCst);
            })
            .ok();
        Arc::new(Self { tx, stopped, thread: Mutex::new(thread) })
    }

    pub fn send(&self, msg: &Value) {
        if self.stopped.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let data = format!("{}\n", py::dumps(msg, false)).into_bytes();
        let deadline = Instant::now() + Duration::from_secs(STALL_S + 1);
        let mut data = Some(data);
        while let Some(d) = data.take() {
            match self.tx.try_send(d) {
                Ok(()) => return,
                Err(std::sync::mpsc::TrySendError::Full(d)) => {
                    if self.stopped.load(std::sync::atomic::Ordering::SeqCst) || Instant::now() > deadline {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                    data = Some(d);
                }
                Err(_) => return,
            }
        }
    }

    pub fn stopped(&self) -> bool {
        self.stopped.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn finish(&self) {
        let h = self.thread.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        drop(h); // the writer ends with the process; a stalled client must not hold the exit
    }
}

/// `emptyhand acp`: serve ACP on stdin/stdout until the client closes.
pub fn run(overrides: Obj) -> i32 {
    let wire = StdoutWire::start();
    let w = Arc::clone(&wire);
    let server = Server::new(Arc::new(move |m: Value| w.send(&m)), overrides);
    let stdin = std::io::stdin();
    let mut reader = stdin.lock();
    let mut line = Vec::new();
    loop {
        line.clear();
        // at most 16 MiB and its newline: a longer frame is refused as soon as the buffer passes the limit
        let mut limited = Read::take(&mut reader, (MAX_BYTES + 1) as u64);
        match limited.read_until(b'\n', &mut line) {
            Ok(0) => break,
            Ok(_) => {
                let content = line.strip_suffix(b"\n").map_or(line.len(), <[u8]>::len);
                if content > MAX_BYTES {
                    wire.send(&json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32600, "message": "ACP message exceeds 16 MiB."}}));
                    break;
                }
                let raw = line.strip_suffix(b"\n").unwrap_or(&line);
                let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
                if !raw.is_empty() {
                    server.receive(raw);
                }
            }
            Err(_) => break,
        }
        if wire.stopped() {
            break;
        }
    }
    server.close();
    std::thread::sleep(Duration::from_millis(50));
    wire.finish();
    0
}
