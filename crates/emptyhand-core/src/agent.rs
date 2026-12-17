//! The loop: one ReAct loop; the model decides everything else, including what stays in its context.
//!
//! A port of Freehand's `runtime/agent.py` (v0.1.5), kept close to its structure so the two can be read side by side.
//! A run lives in a session directory:
//!
//! ```text
//! prompt.md         system prompt; loaded once at startup
//! config.json       runtime settings; loaded once at startup
//! task.md           the task statement (first user message)
//! transcript.json   the input items sent to the model, rewritten after every turn; an edited file replaces the
//!                   in-memory transcript before the next call (reverted, with the error shown, if the API rejects it)
//! log/              journal.jsonl (every call/tool/note), harness.log, outputs/ (full tool outputs), result.md
//! .state/           meta.json (counters, hashes), transcript.last_good.json, last_error.txt, session.lock
//! ```
//!
//! The call trace is kept outside this tree (`calltrace::trace_dir`), where the model does not look for the context it
//! removed.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use emptyhand_api::py::{self, truthy};
use std::sync::{Arc, Mutex};

use emptyhand_api::{Cancel, NetKind, Obj, Provider, Request, SendError, SteerFn, Value, Wire, json, pyjson, re};

use crate::calltrace::{Trace, sha_hex, trace_dir};
use crate::compaction;
use crate::errors::{self, ModelError, USAGE_LIMIT_CODE, error_detail, image_input_error, non_retryable, overflow_err};
use crate::home::shown;
use crate::images::{estimate_tokens, viewed_images};
use crate::pricing::{self, LONG_CONTEXT_ABOVE};
use crate::progress::Reminder;
use crate::{bash, shellenv, text};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const RETRY_DELAY_S: f64 = 0.2;
const CONNECTION_RETRY_DELAY_S: f64 = 5.0;
const LOCAL_REFUSED_TRIES: u32 = 3;

pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

fn round_to(x: f64, places: i32) -> f64 {
    let s = format!("{:.*}", places as usize, x);
    s.parse().unwrap_or(x)
}

fn obj(v: Value) -> Obj {
    match v {
        Value::Object(o) => o,
        _ => Obj::new(),
    }
}

/// `json.dumps(data, indent=1, ensure_ascii=False) + "\n"`.
pub fn json_bytes(data: &Value) -> std::io::Result<Vec<u8>> {
    let mut raw = Vec::new();
    let fmt = serde_json::ser::PrettyFormatter::with_indent(b" ");
    let mut ser = serde_json::Serializer::with_formatter(&mut raw, fmt);
    serde::Serialize::serialize(data, &mut ser).map_err(std::io::Error::other)?;
    raw.push(b'\n');
    Ok(raw)
}

/// `json_bytes(data)`, written through a temp file and renamed.
pub fn write_json(path: &Path, data: &Value) -> std::io::Result<Vec<u8>> {
    let raw = json_bytes(data)?;
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = PathBuf::from(tmp);
    crate::faults::point(&format!("{name}: before its temporary file"));
    if crate::faults::hit(&format!("{name}: temporary file half written")) {
        let _ = fs::write(&tmp, &raw[..raw.len() / 2]);
        crate::faults::die("torn temporary file");
    }
    fs::write(&tmp, &raw)?;
    crate::faults::point(&format!("{name}: written, not yet renamed"));
    fs::rename(&tmp, path)?;
    crate::faults::point(&format!("{name}: renamed"));
    Ok(raw)
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

/// Why a turn stopped early: the person cancelled it.
#[derive(Debug)]
pub struct Cancelled;

/// How a model call failed for good.
#[derive(Debug)]
pub enum CallErr {
    Model(ModelError),
    Cancelled,
}

impl From<Cancelled> for CallErr {
    fn from(_: Cancelled) -> Self {
        CallErr::Cancelled
    }
}

/// What `_send_request` raises: the provider's own error (decided on by `call_model`), or one it already gave up on.
enum Fail {
    Send(SendError),
    Model(ModelError),
}

/// An observer of what the agent does: a display, or `-p --json`. `kind` names the event.
pub type Observer = Box<dyn FnMut(&str, &Obj) + Send>;

/// A hook run before each command; Some(reason) blocks it.
pub type PreBashHook = Box<dyn FnMut(&str) -> Option<String> + Send>;
/// A hook run after each command: (command, exit code, seconds).
pub type PostBashHook = Box<dyn FnMut(&str, i32, f64) + Send>;

/// The parts of the agent a provider calls back into while a request runs.
pub struct Io {
    pub trace: Trace,
    /// None for an in-memory session: log lines go to the observer only.
    log_dir: Option<PathBuf>,
    pub log_to_stderr: bool,
    pub observer: Option<Observer>,
    pub cancel: Cancel,
    req: Option<u64>,
    summary: String,
    pending_summaries: Vec<String>,
    compacting: bool,
    response_started: bool,
    no_stream_options: bool,
    turn: i64,
    user_agent: String,
    /// Set by an interface someone types into: a call may then go over the steerable WebSocket mode.
    pub steerable: bool,
    /// The service refused the WebSocket mode: HTTP for the rest of the session.
    pub ws_off: bool,
    last_transport: String,
    /// What sends a message into the running call (shared with the inbox handle).
    steer: Arc<Mutex<Option<SteerFn>>>,
}

impl Io {
    pub fn log(&mut self, msg: &str) {
        if self.log_dir.is_none() && !self.log_to_stderr {
            return self.observe("log", obj(json!({"message": msg}))); // no line to stamp: the clock's zone is not read
        }
        let stamp = jiff::ZonedDateTime::now().strftime("%H:%M:%S").to_string();
        let line = format!("{stamp} {msg}");
        if let Some(dir) = &self.log_dir
            && let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(dir.join("harness.log"))
        {
            let _ = writeln!(f, "{line}");
        }
        if self.log_to_stderr {
            eprintln!("{line}");
        }
        self.observe("log", obj(json!({"message": msg})));
    }

    pub fn observe(&mut self, kind: &str, data: Obj) {
        if let Some(o) = self.observer.as_mut() {
            // a display problem must never stop the agent
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| o(kind, &data)));
        }
    }

    fn outcome(&mut self, ok: bool, fields: Obj) {
        if let Some(n) = self.req {
            self.trace.response(n, ok, fields);
        }
    }
}

impl Wire for Io {
    fn sending(&mut self, body: &Value, key: &str, cache_points: Option<&[usize]>) {
        self.req = Some(self.trace.request(body, key, self.turn, cache_points));
    }

    fn on_stream(&mut self, kind: &str, data: &Value) -> Result<(), SendError> {
        if self.cancel.is_set() {
            return Err(SendError::Cancelled);
        }
        if self.compacting {
            return Ok(());
        }
        if kind == "response.reasoning_summary_text.delta" {
            self.summary.push_str(&py::str_or_empty(data.get("delta")));
        } else if kind == "response.reasoning_summary_part.done" && !self.summary.is_empty() {
            let text = std::mem::take(&mut self.summary);
            self.trace.note(self.req, "summary", obj(json!({"text": text})));
            self.pending_summaries.push(py::take_chars(&text, 20000).to_string());
        }
        self.observe("stream", obj(json!({"event": kind, "data": data})));
        Ok(())
    }

    fn started(&mut self) {
        self.response_started = true;
    }

    fn cancel(&self) -> &Cancel {
        &self.cancel
    }

    fn user_agent(&self) -> &str {
        &self.user_agent
    }

    fn no_stream_options(&self) -> bool {
        self.no_stream_options
    }

    fn steerable(&self) -> bool {
        self.steerable && !self.ws_off
    }

    fn set_steer(&mut self, steer: Option<SteerFn>) {
        if let Ok(mut s) = self.steer.lock() {
            *s = steer;
        }
    }

    fn fallback_http(&mut self, detail: &str) {
        self.ws_off = true;
        let message = "Falling back from WebSockets to HTTPS transport.";
        self.log(&format!("{message} {detail}"));
        self.observe("transport_fallback", obj(json!({"message": message, "detail": py::take_chars(detail, 2000)})));
    }

    fn set_transport(&mut self, transport: &str) {
        self.last_transport = transport.to_string();
    }

    fn set_no_stream_options(&mut self) {
        self.no_stream_options = true;
    }
}

/// The request a compaction summary is sent as: its own config, items, prompt and tools.
struct Summary {
    cfg: Obj,
    items: Vec<Value>,
    request_ends: std::cell::RefCell<Vec<usize>>,
}

pub struct Agent {
    /// The session directory; empty for an in-memory session.
    pub h: PathBuf,
    /// Whether the session lives in files (`new`) or only in memory (`in_memory`).
    files: bool,
    log_dir: PathBuf,
    state_dir: PathBuf,
    out_dir: PathBuf,
    pub cfg: Obj,
    pub prompt: String,
    pub items: Vec<Value>,
    transcript_sha: String,
    saved_len: usize,
    saved_bytes: usize,
    edited_pending: bool,
    context_est: Option<i64>,
    pub notes: Vec<String>,
    pub state_loaded: bool,
    pub meta: Obj,
    pub provider: Box<dyn Provider>,
    pub io: Io,
    t0: f64,
    retry_waited: f64,
    summary_request: Option<Summary>,
    pub user: String,
    pub login_hint: String,
    pub pre_bash_hook: Option<PreBashHook>,
    pub post_bash_hook: Option<PostBashHook>,
    /// Told about every transcript, meta and journal write (the encrypted store); None keeps files only.
    pub record: Option<std::sync::Mutex<Box<dyn crate::record::Record>>>,
    /// Message counts of the last requests (Claude cache breakpoints).
    request_ends: std::cell::RefCell<Vec<usize>>,
    inbox: Queue,
    /// Told the config and meta whenever the meta is saved: an interface reads usage while a turn holds the agent.
    pub meta_tap: Option<MetaTap>,
    /// Set by an interface that takes a checkpoint of the files while the model is first called: commands wait for it.
    pub tools_gate: Option<Arc<Gate>>,
    /// Tools offered beside bash (or instead of it, in a `tools_only` session): MCP servers' tools as the model's own.
    pub tool_host: Option<Box<dyn ToolHost>>,
    /// Tools the model server reported as not held to their schemas (`mylodon serve`), each said once.
    loose_tools_said: std::collections::BTreeSet<String>,
}

/// Tools the model calls by name, served from outside the core (the MCP servers a session was set up with).
pub trait ToolHost: Send {
    /// The tools, as `{"type": "function", "name", "description", "parameters"}` like the bash spec.
    fn specs(&self) -> Vec<Value>;
    /// Run the tool `name` with `args`: its result, or None when this host has no such tool.
    fn call(&mut self, name: &str, args: &Value) -> Option<ToolReply>;
}

/// What a host's tool returned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolReply {
    /// A result for the model, which gets another call.
    Text(String),
    /// A result that ends the run: `run_turn` returns (`FINISHED_BY_TOOL`, this text) without calling the model again.
    /// The reply's remaining tool calls are not run; each is paired with a result saying so.
    Final(String),
}

impl From<String> for ToolReply {
    fn from(text: String) -> Self {
        ToolReply::Text(text)
    }
}

impl From<&str> for ToolReply {
    fn from(text: &str) -> Self {
        ToolReply::Text(text.into())
    }
}

/// The status `run_turn` returns when a tool ended the run (`ToolReply::Final`).
pub const FINISHED_BY_TOOL: &str = "finished_by_tool";

/// Opened once, from any thread; waited on with a timeout (a command waits for the files' checkpoint).
#[derive(Default)]
pub struct Gate {
    open: Mutex<bool>,
    cv: std::sync::Condvar,
}

impl Gate {
    pub fn open(&self) {
        *self.open.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        self.cv.notify_all();
    }

    /// Whether it is open, waiting up to `timeout` for it.
    pub fn wait(&self, timeout: std::time::Duration) -> bool {
        let g = self.open.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (g, _) =
            self.cv.wait_timeout_while(g, timeout, |open| !*open).unwrap_or_else(std::sync::PoisonError::into_inner);
        *g
    }
}

/// Told (config, meta) on every meta save.
pub type MetaTap = Box<dyn Fn(&Obj, &Obj) + Send>;

/// Messages waiting for the next call, each with its image parts.
type Queue = Arc<Mutex<Vec<(String, Vec<Value>)>>>;

/// Messages the person sends while the model works, from any thread: kept for the next call, or sent into the
/// running one when it is steerable (text only, and never ahead of an image still waiting).
#[derive(Clone)]
pub struct Inbox {
    items: Queue,
    steer: Arc<Mutex<Option<SteerFn>>>,
}

impl Inbox {
    /// Take queued messages with their image parts, in delivery order (all when `limit` is None).
    pub fn take_pending(&self, limit: Option<usize>) -> Vec<(String, Vec<Value>)> {
        let Ok(mut items) = self.items.lock() else { return Vec::new() };
        let n = limit.map_or(items.len(), |l| l.min(items.len()));
        items.drain(..n).collect()
    }

    /// Take back the latest matching message, unless the live transport may already have it.
    pub fn unqueue(&self, text: &str) -> bool {
        let steering = self.steer.lock().is_ok_and(|s| s.is_some());
        let Ok(mut items) = self.items.lock() else { return false };
        if let Some(i) = items.iter().rposition(|(q, _)| q == text) {
            if steering && items[i].1.is_empty() {
                return false;
            }
            items.remove(i);
            return true;
        }
        false
    }

    pub fn queue_message(&self, text: &str, images: Vec<Value>) {
        let steer = {
            let Ok(mut items) = self.items.lock() else { return };
            items.push((text.to_string(), images));
            let waiting_image = items.iter().any(|(_, parts)| !parts.is_empty());
            if waiting_image { None } else { self.steer.lock().ok().and_then(|s| s.clone()) }
        };
        if let Some(steer) = steer {
            steer(text);
        }
    }
}

impl Agent {
    pub fn new(root: &Path) -> Self {
        let log_dir = root.join("log");
        let state_dir = root.join(".state");
        let out_dir = log_dir.join("outputs");
        for d in [&log_dir, &state_dir, &out_dir] {
            let _ = fs::create_dir_all(d);
        }
        let mut agent = Self::build(emptyhand_providers::get(None).expect("the Responses provider is built in"));
        agent.io.trace = Trace::new(&trace_dir(root));
        agent.io.log_dir = Some(log_dir.clone());
        agent.io.log_to_stderr = true;
        agent.user = crate::home::user_name();
        agent.files = true;
        agent.h = root.to_path_buf();
        (agent.log_dir, agent.state_dir, agent.out_dir) = (log_dir, state_dir, out_dir);
        agent
    }

    /// A session held only in memory, for a program that embeds the agent: `provider` calls the model, `cfg` is laid
    /// over the default config, and `prompt` is the system prompt as it is sent.
    ///
    /// Nothing is read from or written to disk (no transcript, journal, call trace, tool output or log), and no
    /// environment variable is read: the provider holds its own credentials, and `send` gets no token. There is no
    /// shell: the session is tools-only whatever `cfg` says, so its tools are `tool_host`'s. `items`, `meta`, the
    /// observer and the record work as usual. Put the question in with `submit`, or push to `items` and call
    /// `run_turn`; the loading, locking and API-switching methods do nothing here or say they cannot.
    pub fn in_memory(provider: Box<dyn Provider>, cfg: Obj, prompt: impl Into<String>) -> Result<Self, String> {
        compaction::validate(cfg.get("compaction"))?;
        let mut agent = Self::build(provider);
        agent.cfg.extend(cfg);
        agent.prompt = prompt.into();
        agent.state_loaded = true;
        Ok(agent)
    }

    /// An agent with no directory yet, which reads and writes nothing.
    fn build(provider: Box<dyn Provider>) -> Self {
        let t0 = now();
        let meta = obj(json!({
            "turn": 0, "t0": t0, "status": "running", "finish_summary": null, "model_calls": 0,
            "input_tokens": 0, "cached_tokens": 0, "cache_write_tokens": 0, "output_tokens": 0, "reasoning_tokens": 0,
            "cost_usd": 0.0,
            "last_context_tokens": 0, "model_latency_s": 0.0, "throttle_waits": 0, "throttle_wait_s": 0.0,
            "tool_calls": 0, "bash_calls": 0, "patches": 0, "images": 0,
            "restarts": 0, "crashes": 0, "transcript_edits": 0, "config_reloads": 0, "prompt_reloads": 0,
            "src_hash": "", "transcript_sha": "", "version": VERSION, "cost_known": true,
            "session_id": uuid::Uuid::new_v4().simple().to_string(), "auth": null,
        }));
        Self {
            h: PathBuf::new(),
            files: false,
            io: Io {
                trace: Trace::off(),
                log_dir: None,
                log_to_stderr: false,
                observer: None,
                cancel: Cancel::new(),
                req: None,
                summary: String::new(),
                pending_summaries: Vec::new(),
                compacting: false,
                response_started: false,
                no_stream_options: false,
                turn: 0,
                user_agent: format!("emptyhand/{VERSION}"),
                steerable: false,
                ws_off: false,
                last_transport: String::new(),
                steer: Arc::new(Mutex::new(None)),
            },
            log_dir: PathBuf::new(),
            state_dir: PathBuf::new(),
            out_dir: PathBuf::new(),
            cfg: text::default_config(),
            prompt: String::new(),
            items: Vec::new(),
            transcript_sha: String::new(),
            saved_len: 0,
            saved_bytes: 0,
            edited_pending: false,
            context_est: None,
            notes: Vec::new(),
            state_loaded: false,
            meta,
            provider,
            t0,
            retry_waited: 0.0,
            summary_request: None,
            user: String::new(),
            login_hint: "`emptyhand login`".into(),
            pre_bash_hook: None,
            post_bash_hook: None,
            record: None,
            request_ends: std::cell::RefCell::new(Vec::new()),
            inbox: Arc::new(Mutex::new(Vec::new())),
            meta_tap: None,
            tools_gate: None,
            tool_host: None,
            loose_tools_said: std::collections::BTreeSet::new(),
        }
    }

    /// Tell the person, once a tool, when the model server says it could not hold a tool's calls to its schema
    /// (`mylodon serve`'s `tools_loose`): a hybrid or tools-only session's guarantee does not cover that tool.
    fn say_loose_tools(&mut self, resp: &Obj) {
        let loose = resp.get("mylodon").and_then(|m| m.get("tools_loose")).and_then(Value::as_array).cloned();
        for t in loose.unwrap_or_default() {
            let name = py::str_of(t.get("name"));
            if self.loose_tools_said.insert(name.clone()) {
                let why = py::str_or_empty(t.get("why"));
                let msg = format!("the model server does not hold {name}'s calls to its schema ({why})");
                self.log(&msg);
                self.journal("server_warning", json!({"tool": name, "why": why}));
            }
        }
    }

    /// A tools-only session: no bash, only the tool host's tools (config `tools_only`, and every in-memory session).
    pub fn tools_only(&self) -> bool {
        !self.files || truthy(self.cfg.get("tools_only"))
    }

    /// A hybrid session: bash, and beside it the tool host's tools as the model's own (config `mcp_native`), so every
    /// MCP call is made against its schema while bash stays for everything else.
    pub fn mcp_native(&self) -> bool {
        truthy(self.cfg.get("mcp_native"))
    }

    pub fn tools(&self) -> Vec<Value> {
        let host = || self.tool_host.as_ref().map(|h| h.specs()).unwrap_or_default();
        if self.tools_only() {
            return host();
        }
        let mut tools = text::tool_specs(&self.user);
        if self.mcp_native() {
            tools.extend(host());
        }
        tools
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    fn turn(&self) -> i64 {
        self.meta.get("turn").and_then(Value::as_i64).unwrap_or(0)
    }

    fn int(&self, key: &str) -> i64 {
        self.meta.get(key).and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))).unwrap_or(0)
    }

    fn add_int(&mut self, key: &str, n: i64) {
        let v = self.int(key) + n;
        self.meta.insert(key.into(), json!(v));
    }

    fn float(&self, key: &str) -> f64 {
        self.meta.get(key).and_then(Value::as_f64).unwrap_or(0.0)
    }

    pub fn log(&mut self, msg: &str) {
        self.io.log(msg);
    }

    fn observe(&mut self, kind: &str, data: Value) {
        self.io.observe(kind, obj(data));
    }

    pub fn cancel_handle(&self) -> Cancel {
        self.io.cancel.clone()
    }

    fn check_cancel(&self) -> Result<(), Cancelled> {
        if self.io.cancel.is_set() { Err(Cancelled) } else { Ok(()) }
    }

    fn sleep(&self, seconds: f64) -> Result<(), Cancelled> {
        if self.io.cancel.sleep(seconds) { Err(Cancelled) } else { Ok(()) }
    }

    /// Keep a message for the next call (interactive).
    /// A handle another thread can queue messages through while a turn runs.
    pub fn inbox_handle(&self) -> Inbox {
        Inbox { items: Arc::clone(&self.inbox), steer: Arc::clone(&self.io.steer) }
    }

    /// Messages the running response took in mid-turn: out of the inbox, into the journal where they went in.
    pub fn steered(&mut self, texts: &[String]) {
        if let Ok(mut items) = self.inbox.lock() {
            for t in texts {
                if let Some(i) = items.iter().position(|(q, parts)| q == t && parts.is_empty()) {
                    items.remove(i);
                }
            }
        }
        for t in texts {
            self.journal("user", json!({"text": t, "queued": true, "steered": true}));
            self.observe("delivered", json!({"text": t, "steered": true}));
        }
    }

    pub fn queue_message(&mut self, text: &str, images: Vec<Value>) {
        self.inbox_handle().queue_message(text, images);
    }

    pub fn journal(&self, kind: &str, fields: Value) {
        let mut rec = Obj::new();
        rec.insert("ts".into(), json!(round_to(now(), 3)));
        rec.insert("turn".into(), json!(self.turn()));
        rec.insert("kind".into(), json!(kind));
        if let Value::Object(f) = fields {
            rec.extend(f);
        }
        if self.files
            && let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(self.log_dir.join("journal.jsonl"))
        {
            let line = py::dumps(&Value::Object(rec.clone()), false);
            if crate::faults::hit(&format!("journal {kind}: torn line")) {
                let _ = f.write_all(&line.as_bytes()[..line.len() / 2]);
                crate::faults::die("torn journal line");
            }
            let _ = writeln!(f, "{line}");
            crate::faults::point(&format!("journal {kind}: appended"));
        }
        self.recorded(|r| r.journal(&rec));
    }

    /// Tell the record (when there is one), and log what it could not keep.
    fn recorded(&self, f: impl FnOnce(&mut dyn crate::record::Record)) {
        let Some(m) = self.record.as_ref() else { return };
        let Ok(mut r) = m.lock() else { return };
        f(r.as_mut());
        if let Some(e) = r.take_error()
            && self.files
            && let Ok(mut log) = fs::OpenOptions::new().create(true).append(true).open(self.log_dir.join("harness.log"))
        {
            let _ = writeln!(log, "record: {e}");
        }
    }

    // ---- files ---------------------------------------------------------------------------------------------------- //

    pub fn load_config(&mut self) {
        if !self.files {
            return;
        }
        let p = self.h.join("config.json");
        let raw = match fs::read(&p) {
            Ok(r) => r,
            Err(_) => write_json(&p, &Value::Object(text::default_config())).unwrap_or_default(),
        };
        let parsed = String::from_utf8(raw).map_err(|e| e.to_string()).and_then(|t| pyjson::loads(&t)).and_then(|v| {
            let Value::Object(data) = v else { return Err("config.json must be a JSON object".to_string()) };
            compaction::validate(data.get("compaction"))?;
            if data.get("progress_updates").is_some_and(|p| !p.is_boolean()) {
                return Err("progress_updates must be true or false".into());
            }
            Ok(data)
        });
        match parsed {
            Ok(data) => {
                let mut cfg = text::default_config();
                cfg.extend(data);
                self.cfg = cfg;
            }
            Err(e) => self
                .notes
                .push(format!("[harness] config.json is not valid JSON ({e}); the previous settings stay in effect.")),
        }
    }

    pub fn load_prompt(&mut self) {
        if !self.files {
            return;
        }
        let p = self.h.join("prompt.md");
        let raw = fs::read_to_string(&p).unwrap_or_else(|_| {
            let _ = fs::write(&p, "You are a coding agent.\n");
            "You are a coding agent.\n".into()
        });
        self.prompt = raw
            .replace("{transcript_path}", &shown(&self.h.join("transcript.json")))
            .replace("{image_part}", self.provider.image_part());
        if self.cfg.get("progress_updates") == Some(&Value::Bool(true)) {
            self.prompt.push_str(text::PROGRESS_PROMPT);
        }
    }

    /// A harness note to the model, where the API takes one.
    pub fn append_note(&mut self, text: &str) {
        let model = py::str_or_empty(self.cfg.get("model"));
        self.provider.add_note(&mut self.items, text, &model);
    }

    pub fn flush_notes(&mut self) {
        if !self.notes.is_empty() {
            let joined = self.notes.join("\n");
            self.notes.clear();
            self.append_note(&joined);
        }
    }

    /// Give tool calls left without a result (a crash mid-turn) an error result, so the next request is valid.
    pub fn repair_tool_pairs(&mut self) -> usize {
        let added = self.provider.pair_calls(&mut self.items, text::NO_RESULT);
        if added > 0 {
            self.notes.push(format!(
                "[harness] {added} tool call(s) had no result because the agent process stopped \
                                     before they returned; each got an error result. Re-run them if still needed."
            ));
            self.journal("tool_result_repair", json!({"added": added}));
            self.save_transcript(true);
            self.save_meta();
        }
        added
    }

    /// A response a safety classifier stopped ends the turn: none of it is kept or run.
    fn handle_refusal(&mut self, resp: &Obj) -> Option<String> {
        let mut details = resp.get("refusal").filter(|d| !d.is_null()).cloned();
        let output = resp.get("output");
        if details.is_none()
            && let Some(Value::Array(items)) = output
        {
            let refused = items.iter().any(|item| {
                item.get("type").and_then(Value::as_str) == Some("message")
                    && item
                        .get("content")
                        .and_then(Value::as_array)
                        .is_some_and(|c| c.iter().any(|p| p.get("type").and_then(Value::as_str) == Some("refusal")))
            });
            if refused {
                details = Some(json!({"type": "refusal"}));
            }
        }
        let details = details?;
        let category = details.get("category").filter(|c| truthy(Some(c))).map(|c| py::str_of(Some(c)));
        let discarded = match output {
            Some(Value::Array(a)) => a.len(),
            Some(Value::Object(o)) => o.len(),
            Some(Value::String(s)) => s.chars().count(),
            _ => 0,
        };
        self.journal("refusal", json!({"details": details, "discarded_blocks": discarded}));
        self.io.trace.note(self.io.req, "refusal", obj(json!({"category": category, "discarded_blocks": discarded})));
        let model = py::str_of(self.cfg.get("model"));
        self.log(&format!("classifier refusal [{}] on {model}: stopped", category.as_deref().unwrap_or("unknown")));
        Some(format!(
            "the model's safety classifier declined this turn{}; nothing from that response was kept or run",
            category.map(|c| format!(" ({c})")).unwrap_or_default()
        ))
    }

    pub fn save_transcript(&mut self, good: bool) {
        self.meta.insert("transcript_edit_pending".into(), json!(self.edited_pending));
        if !self.files {
            self.saved_len = self.items.len();
            self.recorded(|r| r.transcript(&self.items));
            return;
        }
        let raw = write_json(&self.h.join("transcript.json"), &json!({"items": self.items})).unwrap_or_default();
        self.saved_bytes = raw.len();
        self.transcript_sha = sha_hex(&raw);
        self.saved_len = self.items.len();
        self.meta.insert("transcript_sha".into(), json!(self.transcript_sha));
        // An edited transcript becomes "last good" only once the API has accepted it; a crashed turn never does.
        if good && !self.edited_pending {
            let _ = fs::copy(self.h.join("transcript.json"), self.state_dir.join("transcript.last_good.json"));
            crate::faults::point("last good transcript copied");
        }
        self.recorded(|r| r.transcript(&self.items));
    }

    /// Adopt an edited transcript.json. Items appended since the file was written (this turn's model output and tool
    /// results, when the edit happened mid-turn through bash) are kept after the edited items.
    pub fn load_transcript_if_edited(&mut self, when: &str) {
        if !self.files {
            return;
        }
        let Ok(raw) = fs::read(self.h.join("transcript.json")) else { return };
        let digest = sha_hex(&raw);
        if digest == self.transcript_sha {
            return;
        }
        let tail: Vec<Value> = self.items[self.saved_len.min(self.items.len())..].to_vec();
        let loaded = String::from_utf8(raw.clone())
            .map_err(|e| e.to_string())
            .and_then(|t| pyjson::loads(&t))
            .and_then(|data| {
                let items = match data {
                    Value::Object(mut o) => o.shift_remove("items").ok_or_else(|| "'items'".to_string())?,
                    other => other,
                };
                match items {
                    Value::Array(a) if a.iter().all(Value::is_object) => Ok(a),
                    _ => Err("expected {\"items\": [ {...}, ... ]}".to_string()),
                }
            });
        let new = match loaded {
            Ok(n) => n,
            Err(e) => {
                self.notes.push(format!("[harness] transcript.json was edited but could not be loaded ({e}); the previous transcript is used."));
                self.transcript_sha = digest;
                return;
            }
        };
        let before = self.saved_len.min(self.items.len());
        let old: Vec<Value> = self.items[..before].to_vec();
        let turn = self.turn();
        self.io.trace.edit(turn, when, &old, &new);
        let (n_new, n_tail) = (new.len(), tail.len());
        self.items = new.clone();
        self.items.extend(tail);
        self.transcript_sha = digest;
        self.edited_pending = true;
        self.add_int("transcript_edits", 1);
        let kept = if n_tail > 0 {
            format!("; the {n_tail} items of the current turn were appended after them")
        } else {
            String::new()
        };
        self.notes.push(format!("[harness] loaded your edited transcript.json ({before} -> {n_new} items{kept})."));
        let t0 = self.context_est.filter(|t| *t != 0).unwrap_or_else(|| self.int("last_context_tokens"));
        let (t1, i0, i1) = estimate_tokens(t0, &old, &new);
        self.context_est = t1;
        let viewed = if when != "between turns" { viewed_images(&old, &new) } else { None };
        let fields = json!({"when": when, "items_before": before, "items_after": n_new, "tail": n_tail,
                            "bytes_before": self.saved_bytes, "bytes_after": raw.len(),
                            "tokens_before": if t0 != 0 { json!(t0) } else { Value::Null }, "tokens_after_est": t1,
                            "images_before": i0, "images_after": i1, "viewed": viewed});
        self.journal("transcript_edit", fields);
        self.observe(
            "transcript_edit",
            json!({"when": when, "before": before, "after": n_new,
            "bytes_before": self.saved_bytes, "bytes_after": raw.len(),
            "tokens_before": if t0 != 0 { json!(t0) } else { Value::Null }, "tokens_after_est": t1,
            "images_before": i0, "images_after": i1, "viewed": viewed}),
        );
    }

    /// Between turns: take up what another process did with this session since this one last saved it.
    pub fn sync(&mut self) -> bool {
        if !self.files {
            return false;
        }
        let theirs = read_json(&self.state_dir.join("meta.json"))
            .and_then(|d| d.get("transcript_sha").and_then(Value::as_str).map(str::to_string));
        let Some(theirs) = theirs.filter(|t| !t.is_empty() && *t != self.transcript_sha) else { return false };
        match fs::read(self.h.join("transcript.json")) {
            Ok(raw) if sha_hex(&raw) == theirs => {}
            _ => return false,
        }
        self.load_state();
        self.context_est = None;
        true
    }

    pub fn save_meta(&mut self) {
        let elapsed = round_to(now() - self.float("t0"), 1);
        self.meta.insert("elapsed_s".into(), json!(elapsed));
        if self.files {
            let _ = write_json(&self.state_dir.join("meta.json"), &Value::Object(self.meta.clone()));
        }
        self.recorded(|r| r.meta(&self.meta));
        if let Some(tap) = &self.meta_tap {
            tap(&self.cfg, &self.meta);
        }
    }

    /// Interactive, between turns: something the person shares without asking for a turn (e.g. `!command`).
    pub fn add_user_context(&mut self, text: &str) {
        self.load_transcript_if_edited("between turns");
        self.items.push(self.provider.user(vec![json!({"type": "input_text", "text": text})]));
        self.journal("user", json!({"text": text, "context_only": true}));
        self.save_transcript(true);
    }

    /// Interactive, between turns: move the session to another API (a /model pick of a model another API serves,
    /// e.g. Claude after GPT through one gateway). The transcript is converted to that API's format, earlier
    /// reasoning left out (it only verifies for the model that wrote it), and the model is told.
    pub fn switch_api(&mut self, model: &str, provider: &str, settings: &Obj) -> Result<(), String> {
        if !self.files {
            return Err("an in-memory session keeps the provider it was made with".into());
        }
        self.load_transcript_if_edited("between turns");
        let old = self.provider.name().to_string();
        let items = emptyhand_providers::convert::convert(&self.items, &old, provider)
            .ok_or_else(|| format!("a session cannot move from {old} to {provider}; start a new one with /new"))?;
        let (before, previous) = (self.items.len(), py::str_of(self.cfg.get("model")));
        self.provider = emptyhand_providers::get(Some(provider))?;
        self.items = items;
        self.cfg.insert("model".into(), json!(model));
        self.cfg.insert("provider".into(), json!(provider));
        for (k, v) in settings {
            self.cfg.insert(k.clone(), v.clone());
        }
        self.load_prompt();
        self.request_ends.borrow_mut().clear();
        self.edited_pending = false;
        if before > 0 {
            self.notes.push(format!(
                "[harness] the person switched the model from {previous} to {model}. {} was converted to the {} \
                                     API format; earlier reasoning could not be carried over.",
                shown(&self.h.join("transcript.json")),
                emptyhand_providers::format_name(provider)
            ));
            self.journal(
                "api_switch",
                json!({"model": model, "before": old, "after": provider, "items_before": before,
                                              "items_after": self.items.len()}),
            );
            self.save_transcript(true);
            self.save_meta();
        }
        Ok(())
    }

    /// Resume after a restart. Returns whether a previous state existed.
    pub fn load_state(&mut self) -> bool {
        if !self.files {
            return false;
        }
        let Some(Value::Object(meta)) = read_json(&self.state_dir.join("meta.json")).filter(|m| truthy(Some(m))) else {
            return false;
        };
        self.meta.extend(meta);
        self.t0 = self.float("t0");
        self.edited_pending = truthy(self.meta.get("transcript_edit_pending"));
        let p = self.h.join("transcript.json");
        if let Ok(raw) = fs::read(&p) {
            let items = serde_json::from_slice::<Value>(&raw).ok().and_then(|d| d.get("items").cloned()).and_then(
                |i| match i {
                    Value::Array(a) => Some(a),
                    _ => None,
                },
            );
            match items {
                Some(a) => {
                    self.items = a;
                    self.transcript_sha = sha_hex(&raw);
                }
                None => {
                    self.items = read_json(&self.state_dir.join("transcript.last_good.json"))
                        .and_then(|d| d.get("items").and_then(Value::as_array).cloned())
                        .unwrap_or_default();
                    self.transcript_sha = String::new();
                }
            }
            self.saved_len = self.items.len();
        }
        true
    }

    // ---- model ---------------------------------------------------------------------------------------------------- //

    /// The secret for the next call and which credential it is: "api_key" or "none". (ChatGPT, Google and Copilot
    /// sign-ins are not part of Emptyhand: `SignIn` is a stub, plan §9.)
    fn credentials(&self) -> (Option<String>, &'static str) {
        if !self.files {
            return (None, "none"); // an embedding program's provider holds its own
        }
        let mode = if truthy(self.cfg.get("auth")) { py::str_of(self.cfg.get("auth")) } else { "auto".into() };
        if mode == "google" {
            // Upstream signs in through google-auth; Emptyhand takes an access token the person already has
            // (`gcloud auth print-access-token`), since sign-ins are stubbed (plan §9).
            return (std::env::var("GOOGLE_OAUTH_ACCESS_TOKEN").ok().filter(|t| !t.is_empty()), "google");
        }
        if mode == "auto" || mode == "api_key" {
            let env = if truthy(self.cfg.get("api_key_env")) {
                py::str_of(self.cfg.get("api_key_env"))
            } else {
                self.provider.api_key_env().to_string()
            };
            if let Some(k) = emptyhand_providers::api_key(Some(&env)) {
                return (Some(k), "api_key");
            }
        }
        (None, "none")
    }

    fn retry_limit(&self, key: &str) -> u32 {
        let default = text::default_config().get(key).and_then(py::int_of).unwrap_or(0);
        let value = match self.cfg.get(key) {
            None | Some(Value::Null) => default,
            Some(v) => py::int_of(v).unwrap_or(default),
        };
        value.clamp(0, 100) as u32
    }

    #[allow(clippy::too_many_arguments)]
    fn backoff(
        &mut self,
        wait: f64,
        reason: &str,
        attempt: u32,
        status: Option<u16>,
        detail: &str,
        layer: &str,
        max_retries: Option<u32>,
    ) -> Result<bool, Cancelled> {
        if let Some(budget) = self.cfg.get("retry_budget_s").filter(|b| !b.is_null()).and_then(py::float_of)
            && self.retry_waited + wait > budget
        {
            return Ok(false);
        }
        self.log(&format!(
            "model call failed ({reason}); retrying in {}s ({layer} retry {})",
            py::float_repr(wait).trim_end_matches(".0"),
            attempt + 1
        ));
        self.observe(
            "retry",
            json!({"reason": reason, "status": status, "wait_s": wait, "attempt": attempt + 1,
            "detail": py::take_chars(detail, 2000), "layer": layer, "max_retries": max_retries,
            "retry_at": now() + wait, "waiting_for_network": layer == "connection"}),
        );
        self.sleep(wait)?;
        self.retry_waited += wait;
        if status.is_some_and(|s| s == 429 || s >= 500) {
            self.add_int("throttle_waits", 1);
            let w = self.float("throttle_wait_s") + wait;
            self.meta.insert("throttle_wait_s".into(), json!(w));
        }
        Ok(true)
    }

    fn send_once(&mut self, token: Option<&str>, kind: &str) -> Result<Obj, SendError> {
        let t1 = Instant::now();
        self.io.req = None;
        self.io.summary.clear();
        self.io.pending_summaries.clear();
        self.io.response_started = false;
        self.io.turn = self.turn();
        let tools_main = self.tools();
        let (cfg, items, prompt, tools, request_ends): (&Obj, &[Value], &str, Vec<Value>, _) =
            match &self.summary_request {
                Some(s) => (&s.cfg, &s.items, text::COMPACTION_SYSTEM, Vec::new(), &s.request_ends),
                None => (&self.cfg, &self.items, &self.prompt, tools_main, &self.request_ends),
            };
        let session_id = py::str_or_empty(self.meta.get("session_id"));
        let req = Request { cfg, prompt, items, tools: &tools, session_id: &session_id, request_ends };
        let result = self.provider.send(&req, &mut self.io, token, kind);
        let latency = round_to(t1.elapsed().as_secs_f64(), 3);
        match result {
            Err(e) => {
                let (etype, status, code, error) = match &e {
                    SendError::Http { status, body, .. } => ("HTTPStatusError", Some(*status), None, body.clone()),
                    SendError::StreamFailure { code, body, .. } => ("StreamFailure", None, code.clone(), body.clone()),
                    SendError::StreamInterrupted(m) => ("StreamInterrupted", None, None, m.clone()),
                    SendError::Net(n) => ("URLError", None, None, n.message.clone()),
                    SendError::BadJson(m) => ("JSONDecodeError", None, None, m.clone()),
                    SendError::Cancelled => ("Cancelled", None, None, String::new()),
                };
                self.io.outcome(
                    false,
                    obj(json!({"latency_s": latency, "error_type": etype, "status": status,
                                                  "code": code, "error": error})),
                );
                Err(e)
            }
            Ok(mut out) => {
                out.insert("_latency_s".into(), json!(t1.elapsed().as_secs_f64()));
                let mut fields = obj(json!({"latency_s": latency, "status": out.get("status"),
                                            "output": out.get("output"), "usage": out.get("usage")}));
                for k in ["incomplete_details", "refusal", "stop_reason"] {
                    if truthy(out.get(k)) {
                        fields.insert(k.into(), out[k].clone());
                    }
                }
                self.io.outcome(true, fields);
                for summary in std::mem::take(&mut self.io.pending_summaries) {
                    self.journal("reasoning", json!({"text": summary}));
                }
                Ok(out)
            }
        }
    }

    fn send_request(&mut self, token: Option<&str>, kind: &str) -> Result<Obj, Fail> {
        let limit = self.retry_limit("request_max_retries");
        let mut attempt = 0;
        loop {
            if self.check_cancel().is_err() {
                return Err(Fail::Send(SendError::Cancelled));
            }
            match self.send_once(token, kind) {
                Ok(out) => return Ok(out),
                Err(SendError::Http { status, body, retry_after }) => {
                    let err = ModelError::new(status, body.clone());
                    // Some servers report an overflow as a 5xx; resending cannot make it fit.
                    if status < 500 || non_retryable(err.code.as_deref()) || overflow_err(&err) || attempt == limit {
                        return Err(Fail::Send(SendError::Http { status, body, retry_after }));
                    }
                    let wait = retry_after.unwrap_or_else(|| retry_delay(attempt));
                    match self.backoff(
                        wait,
                        &format!("HTTP {status}"),
                        attempt,
                        Some(status),
                        &error_detail(&body),
                        "request",
                        Some(limit),
                    ) {
                        Err(Cancelled) => return Err(Fail::Send(SendError::Cancelled)),
                        Ok(false) => return Err(Fail::Model(self.gave_up_model(&err))),
                        Ok(true) => {}
                    }
                }
                Err(SendError::Net(n)) => {
                    if self.check_cancel().is_err() {
                        return Err(Fail::Send(SendError::Cancelled));
                    }
                    if n.kind == NetKind::CertVerify {
                        return Err(Fail::Model(ModelError::new(0, errors::net_problem(&n))));
                    }
                    if self.io.response_started {
                        return Err(Fail::Send(SendError::StreamInterrupted(errors::net_problem(&n))));
                    }
                    let local = errors::refused_here(&n, self.cfg.get("api_base"));
                    if local && attempt >= LOCAL_REFUSED_TRIES - 1 {
                        return Err(Fail::Model(self.gave_up_local()));
                    }
                    if attempt == limit {
                        return Err(Fail::Send(SendError::Net(n)));
                    }
                    let reason = errors::net_problem(&n);
                    match self.backoff(
                        retry_delay(attempt),
                        &reason,
                        attempt,
                        None,
                        "",
                        "request",
                        Some(if local { limit.min(2) } else { limit }),
                    ) {
                        Err(Cancelled) => return Err(Fail::Send(SendError::Cancelled)),
                        Ok(false) => return Err(Fail::Model(self.gave_up_text(&reason))),
                        Ok(true) => {}
                    }
                }
                Err(other) => return Err(Fail::Send(other)),
            }
            attempt += 1;
        }
    }

    fn gave_up_model(&mut self, last: &ModelError) -> ModelError {
        let mut err = ModelError::new(last.status, last.body.clone());
        err.retried_s = self.retry_waited;
        self.log(&format!("model call failed after retrying for {:.0}s: {err}", self.retry_waited));
        err
    }

    fn gave_up_text(&mut self, problem: &str) -> ModelError {
        let mut err = ModelError::new(0, problem.to_string());
        err.retried_s = self.retry_waited;
        self.log(&format!("model call failed after retrying for {:.0}s: {err}", self.retry_waited));
        err
    }

    fn gave_up_local(&mut self) -> ModelError {
        let base = py::str_or_empty(self.cfg.get("api_base"));
        let where_ = emptyhand_providers::http::Url::parse(&base)
            .map(|u| if u.port == (if u.https { 443 } else { 80 }) { u.host } else { format!("{}:{}", u.host, u.port) })
            .unwrap_or(base);
        self.gave_up_text(&format!("nothing is listening at {where_} (the connection was refused). That address is on this \
            machine: start the server there (llama.cpp's llama-server, Ollama, vLLM, LM Studio, or a gateway such as \
            LiteLLM), or point api_base at the right port. Not retried for longer, because waiting does not start a server"))
    }

    /// A failed model call in words the person can act on.
    pub fn failure_text(&self, e: &ModelError) -> String {
        let base = py::str_or_empty(self.cfg.get("api_base"));
        let host =
            emptyhand_providers::http::Url::parse(&base).map(|u| u.host).unwrap_or_else(|_| "the service".into());
        let detail = if e.status != 0 { error_detail(&e.body) } else { e.body.clone() };
        let detail = if detail.ends_with(['.', '!', '?']) || re!(r"https?://\S+$").is_match(&detail) {
            detail
        } else {
            format!("{detail}.")
        };
        let env = if truthy(self.cfg.get("api_key_env")) {
            py::str_of(self.cfg.get("api_key_env"))
        } else {
            self.provider.api_key_env().into()
        };
        let retried =
            if e.retried_s != 0.0 { format!(", still after retrying for {:.0}s", e.retried_s) } else { String::new() };
        let model = py::str_of(self.cfg.get("model"));
        match e.status {
            0 => format!("No answer from {host}{retried}: {detail}"),
            401 => format!(
                "{host} did not accept the API key (HTTP 401): {detail} Check the key in ${env}, or save a new one with {}.",
                self.login_hint
            ),
            402 => format!("{host} says the account has no credit or quota left (HTTP 402): {detail}"),
            s if e.code.as_deref() == Some("insufficient_quota") => {
                format!("{host} says the account has no credit or quota left (HTTP {s}): {detail}")
            }
            403 => format!("{host} refused the request (HTTP 403): {detail}"),
            404 => format!(
                "{host} does not know the model {model} or the address (HTTP 404): {detail} Pick another model with /model, or check api_base."
            ),
            413 => format!("The request is too large for {host} (HTTP 413): {detail}"),
            429 => format!("{host} is limiting requests from this account (HTTP 429){retried}: {detail}"),
            s if s >= 500 => format!("{host} is failing (HTTP {s}){retried}: {detail}"),
            200 => format!("{host} sent a reply that could not be read{retried}: {detail}"),
            s => format!("{host} answered HTTP {s}: {detail}"),
        }
    }

    pub fn call_model(&mut self) -> Result<Obj, CallErr> {
        let mut unreadable = 0;
        let mut retries: u32 = 0;
        let mut connection_retries: u32 = 0;
        let limit = self.retry_limit("stream_max_retries");
        self.retry_waited = 0.0;
        let mut last: Option<ModelError>;
        let mut last_problem: Option<String>;
        loop {
            self.check_cancel()?;
            let (token, kind) = self.credentials();
            self.meta.insert("auth".into(), json!(kind));
            let (retry_after, status, reason, detail): (Option<f64>, Option<u16>, String, String);
            match self.send_request(token.as_deref(), kind) {
                Ok(out) => return Ok(out),
                Err(Fail::Model(e)) => {
                    self.check_cancel()?;
                    return Err(CallErr::Model(e));
                }
                Err(Fail::Send(SendError::Cancelled)) => return Err(CallErr::Cancelled),
                Err(Fail::Send(SendError::BadJson(msg))) => {
                    self.check_cancel()?;
                    unreadable += 1;
                    let e =
                        ModelError::new(200, format!("the API returned a response that could not be parsed ({msg})"));
                    if unreadable > 1 {
                        return Err(CallErr::Model(e));
                    }
                    last = Some(e);
                    last_problem = None;
                    (retry_after, status, reason, detail) =
                        (None, Some(200), "the response could not be read".into(), String::new());
                }
                Err(Fail::Send(SendError::Http { status: st, body, retry_after: ra })) => {
                    self.check_cancel()?;
                    let e = ModelError::new(st, body.clone());
                    if non_retryable(e.code.as_deref()) {
                        return Err(CallErr::Model(e));
                    }
                    // HTTP 5xx has already used its request retries. Only server advice permits another batch.
                    if !(st == 408 || st == 409 || e.rate_limited() || ((st == 429 || st >= 500) && ra.is_some())) {
                        let g = self.gave_up_model(&e);
                        return Err(CallErr::Model(g));
                    }
                    last = Some(e);
                    last_problem = None;
                    (retry_after, status, reason, detail) = (ra, Some(st), format!("HTTP {st}"), error_detail(&body));
                }
                Err(Fail::Send(SendError::StreamFailure { code, body, retry_after: ra })) => {
                    self.check_cancel()?;
                    let e = ModelError::new(
                        if code.as_deref() == Some(USAGE_LIMIT_CODE) { 429 } else { 200 },
                        body.clone(),
                    );
                    if non_retryable(code.as_deref())
                        || image_input_error(&body)
                        || overflow_err(&e)
                        || (self.edited_pending && e.rejects_transcript_edit())
                    {
                        return Err(CallErr::Model(e));
                    }
                    if matches!(code.as_deref(), Some("server_overloaded" | "policy_capacity_unavailable"))
                        && ra.is_none()
                    {
                        return Err(CallErr::Model(e));
                    }
                    let st = e.status;
                    last = Some(e);
                    last_problem = None;
                    (retry_after, status, reason, detail) = (
                        ra,
                        Some(st),
                        format!("the stream failed ({})", code.as_deref().unwrap_or("None")),
                        error_detail(&body),
                    );
                }
                Err(Fail::Send(SendError::StreamInterrupted(m))) => {
                    self.check_cancel()?;
                    let r = "the connection was cut before the reply was finished".to_string();
                    last = None;
                    last_problem = Some(r.clone());
                    (retry_after, status, reason, detail) = (None, None, r, m);
                }
                Err(Fail::Send(SendError::Net(n))) => {
                    self.check_cancel()?;
                    let r = errors::net_problem(&n);
                    last = None;
                    last_problem = Some(r.clone());
                    if errors::refused_here(&n, self.cfg.get("api_base")) {
                        return Err(CallErr::Model(self.gave_up_local()));
                    }
                    // Timeouts have a bounded stream budget; a lost network can recover without a new user turn.
                    let unbounded = self.cfg.get("unbounded_connection_retries").is_none_or(|v| truthy(Some(v)));
                    if n.connection_failure() && unbounded {
                        let wait = (CONNECTION_RETRY_DELAY_S * 2f64.powi(connection_retries.min(4) as i32)).min(60.0);
                        if !self.backoff(wait, &r, connection_retries, None, &r, "connection", None)? {
                            break;
                        }
                        connection_retries += 1;
                        continue;
                    }
                    (retry_after, status, reason, detail) = (None, None, r, String::new());
                }
            }
            self.check_cancel()?;
            if retries >= limit {
                if self.io.last_transport == "websocket" && !self.io.ws_off {
                    if let Some(ra) = retry_after
                        && !self.backoff(ra, &reason, retries, status, &detail, "stream", Some(limit))?
                    {
                        break;
                    }
                    let d = if detail.is_empty() { reason.clone() } else { detail.clone() };
                    self.io.fallback_http(&d);
                    retries = 0;
                    continue;
                }
                break;
            }
            let delay = if status == Some(429) { busy_delay } else { retry_delay };
            let wait = retry_after.unwrap_or_else(|| delay(retries));
            if !self.backoff(wait, &reason, retries, status, &detail, "stream", Some(limit))? {
                break;
            }
            retries += 1;
        }
        Err(CallErr::Model(match (last, last_problem) {
            (_, Some(p)) => self.gave_up_text(&p),
            (Some(e), None) => self.gave_up_model(&e),
            (None, None) => self.gave_up_text("no answer"),
        }))
    }

    pub fn account(&mut self, resp: &Obj) {
        let u = resp.get("usage").filter(|u| truthy(Some(u))).cloned().unwrap_or(json!({}));
        let int = |v: Option<&Value>| v.filter(|x| truthy(Some(x))).and_then(py::int_of).unwrap_or(0);
        let inp = int(u.get("input_tokens"));
        let cached = int(u.get("input_tokens_details").and_then(|d| d.get("cached_tokens")));
        let written = int(u.get("input_tokens_details").and_then(|d| d.get("cache_write_tokens")));
        let out = int(u.get("output_tokens"));
        let reasoning = int(u.get("output_tokens_details").and_then(|d| d.get("reasoning_tokens")));
        let priced = py::str_of(self.cfg.get("model"));
        let pr = if self.files { pricing::pricing_for(&self.cfg) } else { pricing::known_pricing(&self.cfg) };
        let reported = u.get("cost_usd").filter(|c| c.is_number()).and_then(Value::as_f64);
        let (cost, has_cost) = if let Some(pr) = pr {
            let long_above =
                pr.get("long_above").filter(|v| truthy(Some(v))).and_then(py::int_of).unwrap_or(LONG_CONTEXT_ABOVE);
            let rate = match pr.get("long") {
                Some(Value::Object(l)) if !l.is_empty() && inp > long_above => l.clone(),
                _ => pr.clone(),
            };
            let r = |k: &str| rate.get(k).and_then(py::float_of).unwrap_or(0.0);
            let plain = (inp - cached - written).max(0) as f64;
            let write_rate = rate.get("cache_write").and_then(py::float_of).unwrap_or_else(|| r("input"));
            (
                plain * r("input")
                    + cached as f64 * r("cached_input")
                    + written as f64 * write_rate
                    + out as f64 * r("output"),
                true,
            )
        } else if let Some(c) = reported {
            (c, true)
        } else {
            self.meta.insert("cost_known".into(), json!(false));
            (0.0, false)
        };
        self.add_int("model_calls", 1);
        self.add_int("input_tokens", inp);
        self.add_int("cached_tokens", cached);
        self.add_int("cache_write_tokens", written);
        self.add_int("output_tokens", out);
        self.add_int("reasoning_tokens", reasoning);
        let total = round_to(self.float("cost_usd") + cost, 6);
        self.meta.insert("cost_usd".into(), json!(total));
        self.meta.insert("last_context_tokens".into(), json!(inp));
        self.context_est = None;
        let latency = resp.get("_latency_s").and_then(Value::as_f64).unwrap_or(0.0);
        let lat_total = round_to(self.float("model_latency_s") + latency, 1);
        self.meta.insert("model_latency_s".into(), json!(lat_total));
        let mut fields = obj(json!({"request": self.io.req, "model": resp.get("model"), "request_model": priced}));
        if self.io.compacting {
            fields.insert("purpose".into(), json!("compaction"));
        }
        fields.extend(obj(json!({"status": resp.get("status"), "input_tokens": inp, "cached_tokens": cached,
            "cache_write_tokens": written, "output_tokens": out, "reasoning_tokens": reasoning,
            "cost_usd": if has_cost { json!(round_to(cost, 6)) } else { Value::Null },
            "latency_s": round_to(latency, 1), "incomplete": resp.get("incomplete_details")})));
        self.journal("model_call", Value::Object(fields));
    }

    fn compaction_event(&mut self, kind: &str, fields: Value) {
        self.journal(kind, fields.clone());
        self.observe(kind, fields);
    }

    fn request_fp(&self) -> String {
        compaction::request_fingerprint(&self.cfg, self.provider.name(), &self.prompt, &self.tools())
    }

    /// After the session moved (an import): the prompt names the transcript's path, so the last request's usage
    /// baseline is keyed to the old place. Key it to this one, so the next estimate starts from that usage as it
    /// would have where the session was.
    pub fn rekey_usage_baseline(&mut self) {
        let fp = self.request_fp();
        if let Some(Value::Object(b)) = self.meta.get_mut("compaction_usage") {
            b.insert("request".into(), json!(fp));
        }
    }

    fn context_tokens(&self) -> i64 {
        compaction::context_tokens(&self.meta, &self.items, &self.prompt, &self.tools(), self.request_fp())
    }

    pub fn compact_context(&mut self, force: bool) -> Result<bool, Cancelled> {
        let opts = compaction::settings(&self.cfg);
        let enabled = opts.get("enabled") == Some(&Value::Bool(true));
        let before = self.context_tokens();
        // Off, compaction is still a last resort at the window's edge.
        let mut resolved = opts.clone();
        if !enabled {
            resolved.insert("threshold_tokens".into(), Value::Null);
        }
        let limit = compaction::threshold(&self.cfg, &resolved);
        if !force && limit.is_none_or(|l| before <= l) {
            return Ok(false);
        }
        let keep = opts.get("keep_recent_tokens").and_then(Value::as_i64).unwrap_or(20000);
        let Some(prepared) = compaction::prepare(&self.items, keep) else { return Ok(false) };
        self.check_cancel()?;
        let original = self.items.clone();
        let original_cfg = self.cfg.clone();
        let (last_context, context_est) =
            (self.meta.get("last_context_tokens").cloned().unwrap_or(json!(0)), self.context_est);
        let original_sha = self.transcript_sha.clone();
        let reason = if force {
            "overflow"
        } else if enabled {
            "threshold"
        } else {
            "fallback"
        };
        self.observe("compaction_start", json!({"tokens_before": before, "reason": reason}));
        self.io.compacting = true;
        let result = self.summarize(&prepared, &original_cfg, &last_context, context_est);
        self.io.compacting = false;
        self.summary_request = None;
        self.meta.insert("last_context_tokens".into(), last_context);
        self.context_est = context_est;
        self.save_meta();
        let summary = match result {
            Err(CallErr::Cancelled) => return Err(Cancelled),
            Err(CallErr::Model(e)) => {
                let error = self.failure_text(&e);
                self.compaction_event("compaction_failed", json!({"error": error}));
                return Ok(false);
            }
            Ok(Err(msg)) => {
                self.compaction_event("compaction_failed", json!({"error": msg}));
                return Ok(false);
            }
            Ok(Ok(s)) => s,
        };
        self.check_cancel()?;
        let mut replacement = vec![self.provider.user(vec![json!({"type": "input_text",
            "text": format!("{}{summary}{}", text::COMPACTION_PREFIX, text::COMPACTION_SUFFIX)})])];
        replacement.extend(prepared.kept.iter().cloned());
        if summary.is_empty() || compaction::estimate_items(&replacement) >= compaction::estimate_items(&original) {
            self.compaction_event("compaction_failed", json!({"error": "the summary would not reduce the context"}));
            return Ok(false);
        }
        // A concurrent transcript edit must win over the summary of the old version.
        self.load_transcript_if_edited("before the call");
        if self.transcript_sha != original_sha {
            self.compaction_event(
                "compaction_failed",
                json!({"error": "the transcript changed while summarizing; kept the edit"}),
            );
            return Ok(false);
        }
        let archive = self.out_dir.join(format!(
            "compaction-{:04}-{}.json",
            self.turn(),
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        ));
        if self.files {
            let _ = write_json(&archive, &json!({"items": original}));
        }
        let archived = if self.files { json!(shown(&archive)) } else { Value::Null };
        let turn = self.turn();
        self.io.trace.edit(turn, "compaction", &original, &replacement);
        let (old_n, new_n) = (original.len(), replacement.len());
        self.items = replacement;
        self.request_ends.borrow_mut().clear();
        self.meta.shift_remove("compaction_usage");
        self.context_est = Some(self.context_tokens());
        self.edited_pending = true;
        self.save_transcript(true);
        self.save_meta();
        self.compaction_event(
            "compaction",
            json!({"tokens_before": before, "estimated_tokens_after": self.context_est,
            "old_items": old_n, "new_items": new_n, "archive": archived, "reason": reason, "fallback": !enabled}),
        );
        Ok(true)
    }

    /// The summary of what is cut, from one or two summary requests; Ok(Err) when it could not be made.
    fn summarize(
        &mut self,
        prepared: &compaction::Prepared,
        original_cfg: &Obj,
        last_context: &Value,
        context_est: Option<i64>,
    ) -> Result<Result<String, String>, CallErr> {
        let mut parts = Vec::new();
        let mut tasks = vec![(&prepared.history, prepared.previous.as_str(), false)];
        if !prepared.prefix.is_empty() {
            tasks.push((&prepared.prefix, "", true));
        }
        for (messages, previous, split) in tasks {
            if messages.is_empty() && previous.is_empty() {
                continue;
            }
            let content = compaction::prompt(messages, self.provider.format(), previous, split);
            let items = vec![self.provider.user(vec![json!({"type": "input_text", "text": content})])];
            let mut cap =
                original_cfg.get("max_output_tokens").filter(|v| truthy(Some(v))).and_then(py::int_of).unwrap_or(16384);
            if let Some(window) = original_cfg.get("context_window").filter(|w| truthy(Some(w))).and_then(py::int_of) {
                cap = cap.min(
                    window
                        - compaction::estimate_items(&items)
                        - compaction::estimate(&json!(text::COMPACTION_SYSTEM))
                        - 1024,
                );
            }
            if cap < 256 {
                return Ok(Err("not enough context space to generate a summary".into()));
            }
            let mut extra = original_cfg.get("request_extra").and_then(Value::as_object).cloned().unwrap_or_default();
            for key in [
                "tools",
                "tool_choice",
                "parallel_tool_calls",
                "messages",
                "input",
                "system",
                "instructions",
                "max_tokens",
                "max_completion_tokens",
                "max_output_tokens",
                "response_format",
                "text",
            ] {
                extra.shift_remove(key);
            }
            let mut cfg = original_cfg.clone();
            cfg.insert("max_output_tokens".into(), json!(cap));
            cfg.insert("mid_turn_steering".into(), json!("off"));
            cfg.insert("parallel_tool_calls".into(), json!(true));
            cfg.insert("request_extra".into(), Value::Object(extra));
            self.summary_request = Some(Summary { cfg, items, request_ends: std::cell::RefCell::new(Vec::new()) });
            let resp = self.call_model()?;
            self.account(&resp);
            self.meta.insert("last_context_tokens".into(), last_context.clone());
            self.context_est = context_est;
            let (_, calls, reply) = self.provider.digest(&resp, false);
            let refused_part = resp.get("output").and_then(Value::as_array).is_some_and(|out| {
                out.iter().any(|item| {
                    item.get("content")
                        .and_then(Value::as_array)
                        .is_some_and(|c| c.iter().any(|p| p.get("type").and_then(Value::as_str) == Some("refusal")))
                })
            });
            if resp.get("status").and_then(Value::as_str) != Some("completed")
                || !calls.is_empty()
                || reply.trim().is_empty()
                || truthy(resp.get("refusal"))
                || resp.get("stop_reason").and_then(Value::as_str) == Some("refusal")
                || refused_part
            {
                return Ok(Err("the summary was empty, incomplete, refused, or contained tool calls".into()));
            }
            parts.push(format!("{}{}", if split { "## Current Task (Early Messages)\n" } else { "" }, reply.trim()));
        }
        Ok(Ok(parts.join("\n\n")))
    }

    // ---- tools ---------------------------------------------------------------------------------------------------- //

    pub fn out_path(&self, k: usize) -> PathBuf {
        self.out_dir.join(format!("t{:03}_c{k}.txt", self.turn()))
    }

    fn tool_bash(&mut self, args: &Obj, k: usize) -> Result<String, Cancelled> {
        // no command before the files' checkpoint it could be undone to (taken while the model is first called)
        if let Some(gate) = self.tools_gate.clone() {
            while !gate.wait(std::time::Duration::from_millis(200)) {
                self.check_cancel()?;
            }
        }
        let cmd = py::str_or_empty(args.get("command"));
        let raw_timeout = match args.get("timeout_s") {
            Some(v) if !v.is_null() => v.clone(),
            _ => {
                if truthy(self.cfg.get("bash_timeout_s")) {
                    self.cfg["bash_timeout_s"].clone()
                } else {
                    json!(120)
                }
            }
        };
        let Some(t) = py::float_of(&raw_timeout).filter(|f| f.is_finite()) else {
            return Ok(format!(
                "bash: timeout_s must be a number of seconds, got {}; the command was not run",
                py::take_chars(&py::dumps(&raw_timeout, true), 200)
            ));
        };
        let timeout = t.trunc() as i64;
        if !(1..=86400).contains(&timeout) {
            return Ok(format!(
                "bash: timeout_s must be between 1 and 86400 seconds, got {timeout}; the command was not run"
            ));
        }
        let cwd = PathBuf::from(if truthy(self.cfg.get("workdir")) {
            py::str_of(self.cfg.get("workdir"))
        } else {
            "/app".into()
        });
        let _ = fs::create_dir_all(&cwd);
        let outfile = self.out_path(k);
        let mut env: BTreeMap<String, String> =
            std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))).collect();
        env = shellenv::filter_env(env, self.cfg.get("shell_environment_policy"));
        env.insert("EMPTYHAND_SESSION".into(), shown(&self.h));
        if cfg!(windows) {
            // Git Bash's login profile changes to $HOME unless told the caller chose the directory.
            env.entry("CHERE_INVOKING".into()).or_insert_with(|| "1".into());
        }
        if let Some(hook) = self.pre_bash_hook.as_mut()
            && let Some(blocked) = hook(&cmd)
        {
            return Ok(format!("bash: blocked by hook: {blocked}"));
        }
        let Some(shell) = bash::find_shell() else {
            return Ok(
                "bash: no bash was found on this machine (install Git for Windows, or set EMPTYHAND_BASH to a bash); \
                       the command was not run"
                    .into(),
            );
        };
        let ran = bash::run(&shell, &cmd, &cwd, &env, &outfile, Duration::from_secs(timeout as u64), &self.io.cancel);
        self.check_cancel()?; // cancel() killed it: the turn ends, the output is not shown to the model
        let ran = match ran {
            Ok(r) => r,
            Err(e) => return Ok(format!("bash: the tool call failed (OSError: {e})")),
        };
        if let Some(hook) = self.post_bash_hook.as_mut() {
            hook(&cmd, ran.code, ran.seconds);
        }
        let raw = read_output(&outfile);
        let text = String::from_utf8_lossy(&raw).into_owned();
        let prefix = format!("$ {cmd}\n");
        let text = text.strip_prefix(&prefix).map(str::to_string).unwrap_or(text);
        self.add_int("bash_calls", 1);
        self.journal(
            "tool_result",
            json!({"tool": "bash", "exit_code": ran.code, "killed": ran.killed,
            "duration_s": round_to(ran.seconds, 1), "chars": text.chars().count(), "output": shown(&outfile)}),
        );
        let limit =
            self.cfg.get("tool_output_max_chars").filter(|v| truthy(Some(v))).and_then(py::int_of).unwrap_or(40000);
        let shown_text = truncate_middle(&text, limit, Some(&shown(&outfile)));
        let tail = if ran.killed {
            format!("[killed after {timeout}s timeout]")
        } else {
            format!("[exit {}, {:.1}s]", ran.code, ran.seconds)
        };
        Ok(if shown_text.trim().is_empty() { tail } else { format!("{}\n{tail}", shown_text.trim_end_matches('\n')) })
    }

    // ---- loop ----------------------------------------------------------------------------------------------------- //

    pub fn status_line(&self) -> String {
        let cost = if self.meta.get("cost_known").is_none_or(|c| truthy(Some(c))) {
            format!(" | ${:.2}", self.float("cost_usd"))
        } else {
            String::new()
        };
        let window = if truthy(self.cfg.get("context_window")) {
            format!(" / {}", py::commas(py::int_of(&self.cfg["context_window"]).unwrap_or(0)))
        } else {
            String::new()
        };
        format!(
            "[harness] turn {} | context {}{window} tokens | total in {} (cached {}) out {}{cost} | {:.1} min elapsed",
            self.turn(),
            py::commas(self.int("last_context_tokens")),
            py::commas(self.int("input_tokens")),
            py::commas(self.int("cached_tokens")),
            py::commas(self.int("output_tokens")),
            (now() - self.float("t0")) / 60.0
        )
    }

    pub fn finish(&mut self, status: &str, summary: &str) {
        self.meta.insert("status".into(), json!(status));
        self.meta.insert("finish_summary".into(), json!(summary));
        if self.files {
            let _ = fs::write(self.log_dir.join("result.md"), format!("# {status}\n\n{summary}\n"));
            crate::faults::point("result.md written");
        }
        self.journal("finish", json!({"status": status, "summary": py::take_chars(summary, 2000)}));
        self.save_transcript(true);
        self.save_meta();
        let cost = if self.meta.get("cost_known").is_none_or(|c| truthy(Some(c))) {
            format!("${:.2}", self.float("cost_usd"))
        } else {
            "cost unknown".into()
        };
        let turn = self.turn();
        self.log(&format!("finished: {status} after {turn} turns, {cost}"));
    }

    /// Load state, config and prompt. Returns whether an earlier run of this session was resumed.
    pub fn start(&mut self) -> Result<bool, String> {
        if !self.files {
            return Ok(false);
        }
        let resumed = self.load_state();
        self.state_loaded = true;
        self.load_config();
        let name = self.cfg.get("provider").filter(|p| truthy(Some(p))).map(|p| py::str_of(Some(p)));
        self.provider = emptyhand_providers::get(name.as_deref())?;
        self.load_prompt();
        self.meta.insert("src_hash".into(), json!(format!("emptyhand-{VERSION}")));
        if resumed {
            self.repair_tool_pairs();
        }
        Ok(resumed)
    }

    /// An advisory lock per session directory so two processes cannot run one session at once.
    pub fn lock(&self) -> Result<fs::File, String> {
        if !self.files {
            return Err("an in-memory session has no directory to lock".into());
        }
        let _ = fs::create_dir_all(&self.state_dir);
        let f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .read(true)
            .open(self.state_dir.join("session.lock"))
            .map_err(|e| e.to_string())?;
        match f.try_lock() {
            Ok(()) => Ok(f),
            Err(_) => Err(format!(
                "session {} is already running in another Emptyhand process",
                self.h.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
            )),
        }
    }

    /// Headless: work on task.md until the model replies without a tool call or a stop condition is reached.
    /// The exit code: 1 for an error or a usage limit, 130 when interrupted, else 0.
    pub fn run(&mut self) -> i32 {
        let resumed = match self.start() {
            Ok(r) => r,
            Err(e) => {
                self.finish("error", &e);
                return 1;
            }
        };
        if !resumed && self.files {
            let task = fs::read_to_string(self.h.join("task.md")).unwrap_or_else(|_| "No task given.".into());
            self.items = vec![self.provider.user(vec![json!({"type": "input_text", "text": task})])];
            self.save_transcript(true);
            let msg = format!(
                "start: model={} effort={} api={}",
                py::str_of(self.cfg.get("model")),
                py::str_of(self.cfg.get("reasoning_effort")),
                py::str_of(self.cfg.get("api_base"))
            );
            self.log(&msg);
        } else {
            let msg = format!("resumed at turn {} ({} items)", self.turn(), self.items.len());
            self.log(&msg);
        }
        match self.run_turn(false) {
            Ok((status, summary)) => {
                self.finish(&status, &summary);
                if status == "error" || status == "stopped_usage_limit" { 1 } else { 0 }
            }
            Err(Cancelled) => {
                self.interrupted();
                self.finish("interrupted", "interrupted by the user");
                130
            }
        }
    }

    /// The next message of an earlier session (`-c -p TASK`): one turn, which leaves the session idle.
    pub fn submit(&mut self, text: &str, images: Vec<Value>) -> Result<(String, String), Cancelled> {
        self.check_cancel()?;
        self.sync();
        self.load_transcript_if_edited("between turns");
        self.flush_notes();
        let mut parts = vec![json!({"type": "input_text", "text": text})];
        parts.extend(images.iter().cloned());
        self.items.push(self.provider.user(parts));
        self.journal("user", json!({"text": text, "images": images.len()}));
        self.meta.insert("status".into(), json!("running"));
        self.save_transcript(true);
        let (status, summary) = self.run_turn(true)?;
        let done = status == "replied" || status == "done" || status == FINISHED_BY_TOOL;
        self.meta.insert("status".into(), json!(if done { "idle".to_string() } else { status.clone() }));
        self.meta.insert("finish_summary".into(), if done { Value::Null } else { json!(summary) });
        if status == "error" {
            self.journal("turn_end", json!({"status": status, "summary": summary}));
        }
        self.save_meta();
        Ok((status, summary))
    }

    /// The person stopped the turn. Close tool calls left without a result so the transcript stays valid.
    pub fn interrupted(&mut self) {
        for call_id in self.provider.open_calls(&self.items) {
            let r = self.provider.tool_result(&call_id, "[interrupted by the user before this finished]");
            self.items.push(r);
        }
        self.notes.push("[harness] the user interrupted your previous turn.".into());
        self.journal("interrupt", json!({}));
        self.meta.insert("status".into(), json!("idle"));
        self.io.cancel.reset();
        self.save_transcript(true);
        self.save_meta();
    }

    fn context_full(&self) -> (String, String) {
        let window = if truthy(self.cfg.get("context_window")) {
            format!(" of {}", py::commas(py::int_of(&self.cfg["context_window"]).unwrap_or(0)))
        } else {
            String::new()
        };
        (
            "context_full".into(),
            format!(
                "the context no longer fits the model's window{window} tokens (last request: {} tokens before this turn)",
                py::commas(self.int("last_context_tokens"))
            ),
        )
    }

    /// Call the model and run its tools until the turn ends; returns (status, summary).
    pub fn run_turn(&mut self, interactive: bool) -> Result<(String, String), Cancelled> {
        let start_turn = self.turn();
        let mut empty_replies = 0;
        let mut progress = (self.cfg.get("progress_updates") == Some(&Value::Bool(true))).then(Reminder::default);
        let mut overflow_compacted = false;
        let max_turns =
            self.cfg.get("max_turns").filter(|v| truthy(Some(v))).and_then(py::int_of).unwrap_or(1_000_000_000);
        loop {
            if self.turn() - start_turn >= max_turns {
                return Ok((
                    "stopped_max_turns".into(),
                    format!("max_turns={} reached", py::str_of(self.cfg.get("max_turns"))),
                ));
            }
            if let Some(max) = self.cfg.get("max_cost_usd").filter(|v| truthy(Some(v))).and_then(py::float_of)
                && self.float("cost_usd") >= max
            {
                return Ok((
                    "stopped_max_cost".into(),
                    format!("max_cost_usd={} reached", py::str_of(self.cfg.get("max_cost_usd"))),
                ));
            }
            self.check_cancel()?;
            self.load_transcript_if_edited("before the call");
            self.flush_notes();
            let pending = self.inbox.lock().map(|mut i| std::mem::take(&mut *i)).unwrap_or_default();
            for (text, images) in pending {
                let mut parts = vec![json!({"type": "input_text", "text": text})];
                parts.extend(images.iter().cloned());
                self.items.push(self.provider.user(parts));
                self.journal("user", json!({"text": text, "queued": true, "images": images.len()}));
                self.observe("delivered", json!({"text": text, "images": images}));
            }
            self.add_int("turn", 1);
            if !overflow_compacted {
                self.compact_context(false)?;
            }
            if let Some(max) = self.cfg.get("max_cost_usd").filter(|v| truthy(Some(v))).and_then(py::float_of)
                && self.float("cost_usd") >= max
            {
                return Ok((
                    "stopped_max_cost".into(),
                    format!("max_cost_usd={} reached", py::str_of(self.cfg.get("max_cost_usd"))),
                ));
            }
            if let Some(p) = progress.as_mut()
                && let Some(note) = p.note()
            {
                let sent = p.sent;
                self.append_note(note);
                self.journal("progress_reminder", json!({"count": sent}));
                self.save_transcript(true);
            }
            let turn = self.turn();
            self.observe("model_call", json!({"turn": turn}));
            let enabled = compaction::settings(&self.cfg).get("enabled") == Some(&Value::Bool(true));
            let checkpoint = enabled.then(|| compaction::usage_checkpoint(&self.items, self.request_fp()));
            let resp = match self.call_model() {
                Ok(r) => r,
                Err(CallErr::Cancelled) => return Err(Cancelled),
                Err(CallErr::Model(e)) => {
                    // An effort validation error cannot be repaired by rewriting the conversation or dropping thinking.
                    if e.status == 400 && re!(r"\beffort\b|\breasoning_effort\b", true).is_match(&e.body) {
                        return Ok(("error".into(), self.failure_text(&e)));
                    }
                    if overflow_err(&e) {
                        if !overflow_compacted && self.compact_context(true)? {
                            overflow_compacted = true;
                            continue;
                        }
                        return Ok(self.context_full());
                    }
                    let last_good = self.state_dir.join("transcript.last_good.json");
                    if self.files && self.edited_pending && e.rejects_transcript_edit() && last_good.is_file() {
                        self.items = read_json(&last_good)
                            .and_then(|d| d.get("items").and_then(Value::as_array).cloned())
                            .unwrap_or_default();
                        let reason = if e.status == 400 || e.status == 422 {
                            format!("HTTP {}", e.status)
                        } else {
                            "stream validation".into()
                        };
                        self.append_note(&format!(
                            "[harness] the API rejected your edited transcript ({reason}); the last accepted \
                                                   transcript was restored. Error: {}",
                            py::take_chars(&e.body, 1500)
                        ));
                        self.journal("transcript_revert", json!({"error": py::take_chars(&e.body, 1500)}));
                        self.edited_pending = false;
                        self.save_transcript(true);
                        self.save_meta();
                        continue;
                    }
                    if e.status == 400 && errors::unpaired(&e.body) && self.repair_tool_pairs() > 0 {
                        continue;
                    }
                    let image_rejected = ((e.status == 400 || e.status == 422)
                        && re!(r"image|vision|multimodal", true).is_match(&e.body))
                        || (e.status == 200 && image_input_error(&e.body));
                    if image_rejected && self.provider.strip_images(&mut self.items) > 0 {
                        if e.status == 400 || e.status == 422 {
                            self.append_note(&format!("[harness] the API rejected an attached image (HTTP {}), so every image \
                                attached so far was removed from your transcript. Inspect such files with bash before viewing \
                                them. Error: {}", e.status, py::take_chars(&e.body, 1000)));
                        }
                        self.journal("image_strip", json!({"error": py::take_chars(&e.body, 1000)}));
                        self.save_transcript(true);
                        self.save_meta();
                        continue;
                    }
                    if e.status == 400
                        && re!(r"reasoning|encrypted|thinking|signature|thought", true).is_match(&e.body)
                        && self.provider.strip_reasoning(&mut self.items) > 0
                    {
                        // Encrypted reasoning only verifies for the model that produced it, e.g. after a model switch.
                        self.append_note(&format!(
                            "[harness] the API rejected earlier reasoning items (HTTP 400), so they were \
                                                   removed from your transcript. Error: {}",
                            py::take_chars(&e.body, 1000)
                        ));
                        self.journal("reasoning_strip", json!({"error": py::take_chars(&e.body, 1000)}));
                        self.save_transcript(true);
                        self.save_meta();
                        continue;
                    }
                    if e.code.as_deref() == Some(USAGE_LIMIT_CODE) {
                        return Ok((
                            "stopped_usage_limit".into(),
                            format!("Usage limit reached on your ChatGPT plan. Manage usage: {}", errors::USAGE_URL),
                        ));
                    }
                    if e.code.as_deref() == Some("context_length_exceeded")
                        || re!(r"context (length|window)|maximum context|prompt is too long|input token count.*exceeds|exceeded the model's context size", true).is_match(&e.body) {
                        return Ok(self.context_full());
                    }
                    return Ok(("error".into(), self.failure_text(&e)));
                }
            };
            self.edited_pending = false; // the API accepted what we sent
            // A steered chain over the WebSocket: its earlier responses are counted first, as upstream counts them
            // while the chain runs, then what the person steered in goes into the journal where it went in.
            for earlier in resp.get("_earlier").and_then(Value::as_array).cloned().unwrap_or_default() {
                if let Value::Object(e) = earlier {
                    self.account(&e);
                }
            }
            let steered: Vec<String> = resp
                .get("_steered")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(|t| py::str_of(Some(t))).collect())
                .unwrap_or_default();
            if !steered.is_empty() {
                self.steered(&steered);
            }
            self.account(&resp);
            overflow_compacted = false;
            if let Some(mut cp) = checkpoint {
                cp.insert("tokens".into(), json!(self.int("last_context_tokens")));
                self.meta.insert("compaction_usage".into(), Value::Object(cp));
            }
            if let Some(refused) = self.handle_refusal(&resp) {
                self.save_transcript(true);
                self.save_meta();
                return Ok(("stopped_refusal".into(), refused));
            }
            let keep = self.cfg.get("keep_reasoning_items").is_none_or(|v| truthy(Some(v)));
            let (new_items, calls, reply) = self.provider.digest(&resp, keep);
            let incomplete = resp.get("status").and_then(Value::as_str) == Some("incomplete");
            if calls.is_empty() && reply.trim().is_empty() && !incomplete {
                // A completed request can still contain no answer: retry without adding empty assistant turns.
                empty_replies += 1;
                self.items
                    .extend(new_items.into_iter().filter(|i| i.get("role").and_then(Value::as_str) == Some("user")));
                self.save_transcript(true);
                self.save_meta();
                if empty_replies >= 3 {
                    return Ok((
                        "error".into(),
                        "the model returned no assistant text or tool calls in 3 consecutive responses; \
                                                no final answer was received"
                            .into(),
                    ));
                }
                self.log(&format!(
                    "model returned no assistant text or tool calls; retrying in {}s ({empty_replies}/2)",
                    py::float_repr(RETRY_DELAY_S)
                ));
                self.observe(
                    "retry",
                    json!({"reason": "the model sent an empty reply", "status": null, "wait_s": RETRY_DELAY_S,
                    "attempt": empty_replies, "max_retries": 2, "layer": "empty"}),
                );
                self.sleep(RETRY_DELAY_S)?;
                continue;
            }
            empty_replies = 0;
            if let Some(p) = progress.as_mut() {
                p.observe(&reply);
            }
            self.items.extend(new_items);
            self.say_loose_tools(&resp);
            if incomplete {
                let details = resp.get("incomplete_details").cloned().unwrap_or(Value::Null);
                self.notes.push(format!("[harness] the model response was cut off: {}", py::dumps(&details, true)));
            }
            if !reply.is_empty() {
                self.journal("assistant", json!({"text": reply}));
            }
            let n_calls = calls.len();
            let mut ended: Option<(String, String)> = None; // the tool that ended the run, and its result
            for (k, call) in calls.into_iter().enumerate() {
                let k = k + 1;
                if let Some((by, _)) = &ended {
                    let skipped = format!("[not run: {by} ended the run before this call]");
                    let tr = self.provider.tool_result(&call.call_id, &skipped);
                    self.items.push(tr);
                    self.journal("tool_skipped", json!({"tool": call.name, "ended_by": by}));
                    continue;
                }
                self.check_cancel()?;
                let name = call.name.clone();
                let name_s = py::str_of(Some(&name));
                let raw = if call.arguments.is_empty() { "{}".to_string() } else { call.arguments.clone() };
                let (args, mut result) = match pyjson::loads(&raw) {
                    Err(e) => {
                        (Value::Object(Obj::new()), Some(format!("{name_s}: arguments are not valid JSON ({e})")))
                    }
                    Ok(a) => {
                        let r = call.invalid.clone().or_else(|| invalid_arguments(&name_s, &a));
                        (a, r)
                    }
                };
                self.add_int("tool_calls", 1);
                self.journal("tool_call", json!({"tool": name, "args": py::dumps(&args, false)}));
                let only = self.tools_only();
                let output = (name_s == "bash" && !only && result.is_none()).then(|| shown(&self.out_path(k)));
                self.observe("tool_start", json!({"name": name, "args": args, "output": output}));
                if result.is_none() {
                    result = Some(if name_s == "bash" && !only {
                        let a = args.as_object().cloned().unwrap_or_default();
                        self.tool_bash(&a, k)?
                    } else if let Some(r) = self.tool_host.as_mut().and_then(|h| h.call(&name_s, &args)) {
                        match r {
                            ToolReply::Text(t) => t,
                            ToolReply::Final(t) => {
                                ended = Some((name_s.clone(), t.clone()));
                                t
                            }
                        }
                    } else if only {
                        let names: Vec<String> = self.tools().iter().map(|t| py::str_of(t.get("name"))).collect();
                        format!("unknown tool {name_s}: this session has no shell; its tools are {}", names.join(", "))
                    } else {
                        format!("unknown tool {name_s}")
                    });
                }
                let result = result.unwrap_or_default();
                let tr = self.provider.tool_result(&call.call_id, &result);
                self.items.push(tr);
                self.observe("tool_end", json!({"name": name, "args": args, "result": result}));
            }
            self.load_transcript_if_edited("mid-turn"); // edited through bash during this turn: keep the edit
            self.flush_notes(); // so transcript.json is exactly what the next call sends
            if ended.is_none() && self.cfg.get("status_line").is_none_or(|v| truthy(Some(v))) {
                let line = self.status_line();
                self.append_note(&line);
            }
            self.save_transcript(true);
            self.save_meta();
            let line = self.status_line();
            let msg = format!("{} | {n_calls} tool calls | {} items", &line[10..], self.items.len());
            self.log(&msg);
            if let Some((_, result)) = ended {
                return Ok((FINISHED_BY_TOOL.into(), result));
            }
            // A reply cut off by the output limit is not the model's decision to stop: it gets another call.
            if n_calls == 0 && !incomplete {
                return Ok((if interactive { "replied" } else { "done" }.into(), reply));
            }
        }
    }
}

/// The wait after a rate limit that names no time: 4, 8, 16, 32, then 60 seconds. The default five retries last about
/// two minutes; a service that is busy, or counts by the minute, outlasts the few seconds of `retry_delay`.
fn busy_delay(attempt: u32) -> f64 {
    (4.0 * 2f64.powi(attempt.min(4) as i32)).min(60.0) * (0.9 + fastrand::f64() * 0.2)
}

fn retry_delay(attempt: u32) -> f64 {
    RETRY_DELAY_S * 2f64.powi(attempt.min(32) as i32) * (0.9 + fastrand::f64() * 0.2)
}

/// Why a tool call cannot run as given, or None. Streamed tool inputs can arrive truncated or mistyped.
pub fn invalid_arguments(name: &str, args: &Value) -> Option<String> {
    let Some(map) = args.as_object() else {
        return Some(format!("{name}: arguments must be a JSON object; nothing was run"));
    };
    if name == "bash" && !map.get("command").is_some_and(Value::is_string) {
        return Some(format!(
            "{name}: missing or invalid argument(s) command; nothing was run. Received: {}",
            py::take_chars(&py::dumps(args, true), 500)
        ));
    }
    if name == "bash"
        && let Some(t) = map.get("timeout_s").filter(|t| !t.is_null())
    {
        let ok = t.is_number()
            || t.is_boolean()
            || t.as_str().is_some_and(|s| !s.trim().is_empty() && s.trim().chars().all(|c| c.is_numeric()));
        if !ok {
            return Some("bash: timeout_s must be a number of seconds; nothing was run".into());
        }
    }
    None
}

/// Keep the head and tail of a long output, with a marker saying how much went and where the whole is.
pub fn truncate_middle(text: &str, limit: i64, full_path: Option<&str>) -> String {
    let n = text.chars().count() as i64;
    if limit <= 0 || n <= limit {
        return text.to_string();
    }
    let head = limit / 2;
    let tail = limit - head;
    let removed = n - head - tail;
    let where_ = full_path.map(|p| format!("; full output: {p}")).unwrap_or_default();
    format!(
        "{}\n…[{removed} chars truncated{where_}]…\n{}",
        py::take_chars(text, head as usize),
        py::last_chars(text, tail as usize)
    )
}

/// A command's output file, or its first and last 2 MB when it is larger than 4 MB.
fn read_output(path: &Path) -> Vec<u8> {
    let Ok(mut f) = fs::File::open(path) else { return Vec::new() };
    let size = f.metadata().map(|m| m.len()).unwrap_or(0);
    let mut raw = Vec::new();
    if size <= 4_000_000 {
        let _ = f.read_to_end(&mut raw);
        return raw;
    }
    let mut head = vec![0u8; 2_000_000];
    let _ = f.read_exact(&mut head);
    raw.extend(head);
    raw.extend(format!("\n…[{} bytes omitted here; full output: {}]…\n", size - 4_000_000, shown(path)).as_bytes());
    let _ = f.seek(SeekFrom::Start(size - 2_000_000));
    let _ = f.read_to_end(&mut raw);
    raw
}

#[cfg(test)]
mod loose_tool_tests {
    use super::*;

    #[test]
    fn a_tool_the_server_cannot_hold_is_reported_once() {
        let d = std::env::temp_dir().join(format!("eh-loose-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let mut a = Agent::new(&d);
        a.io.log_to_stderr = false;
        let resp = obj(
            json!({"mylodon": {"tools_held": ["notes__add"], "tools_loose": [{"name": "odd", "why": "only local $refs"}]}}),
        );
        a.say_loose_tools(&resp);
        a.say_loose_tools(&resp);
        let journal = fs::read_to_string(d.join("log").join("journal.jsonl")).unwrap_or_default();
        assert_eq!(journal.matches("\"server_warning\"").count(), 1, "{journal}");
        assert!(journal.contains("only local $refs"), "{journal}");
        let _ = fs::remove_dir_all(&d);
    }
}
