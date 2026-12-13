//! A session driven by a program instead of the terminal interface: turns on a worker thread, events to listeners
//! (numbered, the recent ones kept for a page that reconnects), messages queued or steered in while one runs, the
//! files' checkpoint taken while the model is first called, and what the person does around a turn: `!command`,
//! undo, rewind, branch, the model and effort. A port of Freehand's `control.py` (v0.1.5): what the web server, the
//! ACP server and the desktop app share.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;

use emptyhand_api::{Cancel, Obj, Value, json, py};
use emptyhand_core::agent::{Gate, Inbox, now};
use emptyhand_core::{Agent, Cancelled};
use emptyhand_session as session;
use emptyhand_session::export;
use emptyhand_session::snapshots::Snapshots;

use crate::uitext;

/// Characters of a command's output sent to an interface; the whole is in the session.
pub const OUTPUT_MAX: usize = 20000;
pub const TAIL_EVERY_MS: u64 = 200;
/// How often the journal is looked at for what another Emptyhand process does.
pub const WATCH_EVERY_MS: u64 = 500;
pub const IMAGES_MAX: usize = 8;
/// Recent events kept for a page that reconnects (`Last-Event-ID`).
pub const BUFFER: usize = 500;
pub const IMAGE_FILE_MAX: u64 = 20_000_000;

/// Attached images: (name, bytes).
pub type Images = Vec<(String, Vec<u8>)>;

#[derive(Debug, Clone)]
pub struct ControlError(pub String, pub String);

impl ControlError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into(), String::new())
    }

    pub fn detail(message: impl Into<String>, detail: impl Into<String>) -> Self {
        Self(message.into(), detail.into())
    }
}

impl std::fmt::Display for ControlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn err<T>(message: impl Into<String>) -> Result<T, ControlError> {
    Err(ControlError::new(message))
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub fn clip(text: &str, limit: usize) -> String {
    let n = text.chars().count();
    if n <= limit {
        return text.to_string();
    }
    let head: String = text.chars().take(limit / 2).collect();
    let tail: String = text.chars().skip(n - limit / 2).collect();
    format!("{head}\n… {} characters …\n{tail}", py::commas((n - limit) as i64))
}

/// A bash result as (output, succeeded, status such as "2.0s" or "exit 1 · 2.0s").
pub fn bash_parts(result: &str) -> (String, bool, String) {
    // as Python's rpartition: a result that is only its status line (no output) is all tail
    let (body, tail) = match result.rsplit_once('\n') {
        Some((b, t)) => (b.to_string(), t.to_string()),
        None => (String::new(), result.to_string()),
    };
    let (body, tail) = if tail.starts_with('[') { (body, tail) } else { (result.to_string(), String::new()) };
    let ok = tail.starts_with("[exit 0");
    let parts: Vec<&str> =
        if tail.is_empty() { vec!["not run"] } else { tail.trim_matches(['[', ']']).split(", ").collect() };
    let status = if ok { parts[1..].join(" · ") } else { parts.join(" · ") };
    (body, ok, status)
}

/// What the model had written of a reply when it was stopped, as an item of its transcript.
pub fn said_item(provider: &str, text: &str) -> Option<Value> {
    match provider {
        emptyhand_api::RESPONSES => {
            Some(json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": text}]}))
        }
        emptyhand_api::CHAT => Some(json!({"role": "assistant", "content": text})),
        emptyhand_api::ANTHROPIC => Some(json!({"role": "assistant", "content": [{"type": "text", "text": text}]})),
        _ => None,
    }
}

/// What a turn is at after `event`: thinking, writing, running a command (its first line) or another tool, retrying,
/// compacting; None once it ended. Events that say nothing new keep `was`. `label` is the description of the turn's
/// latest step, kept while the model thinks between steps: what Activity shows.
pub fn doing(event: &Value, was: Option<&Value>) -> Option<Value> {
    let kind = event.get("type").and_then(Value::as_str).unwrap_or("");
    let label = was.and_then(|w| w.get("label")).filter(|l| py::truthy(Some(l))).cloned();
    let with = |mut v: Value, label: Option<Value>| {
        if let Some(l) = label {
            v["label"] = l;
        }
        Some(v)
    };
    let was_kind = was.and_then(|w| w.get("kind")).and_then(Value::as_str);
    match kind {
        "model_call" | "reasoning" | "tool_end" | "retry_end" => {
            if kind == "reasoning" && was_kind == Some("thinking") {
                return was.cloned();
            }
            with(json!({"kind": "thinking"}), label)
        }
        "text" => {
            if was_kind == Some("writing") {
                return was.cloned();
            }
            with(json!({"kind": "writing"}), label)
        }
        "tool_start" => {
            let args = event.get("args").filter(|a| a.is_object()).cloned().unwrap_or(json!({}));
            let description = args
                .get("description")
                .and_then(Value::as_str)
                .map(|d| py::take_chars(&d.split_whitespace().collect::<Vec<_>>().join(" "), 120).to_string())
                .unwrap_or_default();
            let command = py::str_or_empty(args.get("command"));
            let first = command.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").to_string();
            let line = if description.is_empty() { first } else { description.clone() };
            let label = if description.is_empty() { label } else { Some(json!(description)) };
            if event.get("name").and_then(Value::as_str) == Some("bash") {
                with(json!({"kind": "command", "text": py::take_chars(&line, 160)}), label)
            } else {
                with(json!({"kind": "tool", "text": py::str_or_empty(event.get("name"))}), label)
            }
        }
        "retry" => with(json!({"kind": "retrying"}), label),
        "compaction_start" => with(json!({"kind": "compacting"}), label),
        "turn_end" | "idle" | "interrupt" => None,
        _ => was.cloned(),
    }
}

fn edit_event(data: &Obj, you: bool) -> Value {
    if py::truthy(data.get("viewed")) {
        let viewed = data["viewed"].as_array().cloned().unwrap_or_default();
        return json!({"type": "context_edit", "viewed": true, "note": export::viewed_note(&viewed)});
    }
    json!({"type": "context_edit", "you": you, "note": export::edit_note(data),
           "tokens_before": data.get("tokens_before"), "tokens_after": data.get("tokens_after_est")})
}

/// The session so far as the events an interface shows, from its journal.
pub fn history(d: &Path) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    let mut asked = 0;
    let mut stored = export::stored_images(d).into_iter();
    let mut pictures: Vec<(Value, Vec<String>)> = Vec::new();
    for ev in export::journal(d) {
        let n = ev.get("images").and_then(py::int_of).unwrap_or(0);
        if ev.get("kind").and_then(Value::as_str) == Some("user") && n > 0 {
            let names = (0..n)
                .filter_map(|_| stored.next())
                .filter_map(|p| p.file_name().map(|f| f.to_string_lossy().into_owned()))
                .collect();
            pictures.push((ev.get("ts").cloned().unwrap_or(Value::Null), names));
        }
    }
    let pics = |ts: &Value| pictures.iter().find(|(t, _)| t == ts).map(|(_, p)| p.clone()).unwrap_or_default();
    for e in export::timeline(d) {
        let k = py::str_of(e.get("kind"));
        let ts = e.get("ts").cloned().unwrap_or(Value::Null);
        match k.as_str() {
            "user" => {
                let mut entry = json!({"type": "user", "text": e.get("text"), "queued": py::truthy(e.get("queued")),
                                       "images": e.get("images").cloned().unwrap_or(json!(0)), "at": ts, "pictures": pics(&ts)});
                if !py::truthy(e.get("queued")) {
                    entry["n"] = json!(asked);
                    asked += 1;
                }
                out.push(entry);
            }
            "shared" => out.push(json!({"type": "shared", "text": clip(&py::str_of(e.get("text")), OUTPUT_MAX)})),
            "assistant" => out.push(json!({"type": "assistant", "text": e.get("text"), "at": ts})),
            "reasoning" => out.push(json!({"type": "thought", "text": e.get("text"), "at": ts})),
            "finish" => out.push(json!({"type": "finish", "summary": e.get("summary"), "at": ts})),
            "edit" => {
                let mut data = Obj::new();
                for key in
                    ["tokens_before", "tokens_after_est", "before", "after", "viewed", "images_before", "images_after"]
                {
                    data.insert(key.into(), e.get(key).cloned().unwrap_or(Value::Null));
                }
                out.push(edit_event(&data, py::truthy(e.get("you"))));
            }
            "compaction" | "compaction_failed" => {
                out.push(json!({"type": "compaction", "note": export::compaction_note(&e)}))
            }
            "interrupt" => {
                if let Some(last) = out.last_mut().filter(|l| l["type"] == "assistant") {
                    last["cut"] = json!(true);
                }
                out.push(json!({"type": "interrupt", "at": ts}));
            }
            "refusal" => out.push(json!({"type": "turn_end", "status": "stopped_refusal", "summary": ""})),
            "turn_end" => {
                out.push(json!({"type": "turn_end", "status": e.get("status"), "summary": e.get("summary"), "at": ts}))
            }
            "changes" => out.push(
                json!({"type": "changes", "files": e.get("files"), "commit": e.get("commit"), "to": e.get("to")}),
            ),
            "bash" | "apply_patch" | "view_image" => {
                let r = e.get("result").and_then(Value::as_object).cloned().unwrap_or_default();
                let args = match e.get("args") {
                    Some(a) if a.get("_truncated").is_some() => json!({"command": a["_truncated"]}),
                    Some(a) => a.clone(),
                    None => json!({}),
                };
                let mut entry = json!({"type": "tool", "name": k, "args": args, "done": !r.is_empty(), "ok": true, "status": "",
                                       "at": r.get("ts").cloned().unwrap_or(Value::Null)});
                if k == "bash" && !r.is_empty() {
                    let took = format!("{:.1}s", r.get("duration_s").and_then(py::float_of).unwrap_or(0.0));
                    let ok = r.get("exit_code") == Some(&json!(0)) && !py::truthy(r.get("killed"));
                    entry["output"] = json!(clip(export::bash_output(d, &e).trim_end_matches('\n'), OUTPUT_MAX));
                    entry["ok"] = json!(ok);
                    entry["status"] = json!(if py::truthy(r.get("killed")) {
                        format!("killed after {took}")
                    } else if ok {
                        took
                    } else {
                        format!("exit {} · {took}", py::str_of(r.get("exit_code")))
                    });
                } else if r.is_empty() {
                    entry["ok"] = json!(false);
                    entry["status"] = json!(if py::truthy(e.get("stopped")) { "stopped" } else { "no result" });
                }
                out.push(entry);
            }
            _ => {}
        }
    }
    out
}

/// One item of the transcript for the context view: what it is, how big, and how it starts.
pub fn item_summary(item: &Value) -> Value {
    let raw = py::dumps(item, false);
    let size = raw.chars().count();
    let mut kind = "note";
    let mut texts: Vec<String> = Vec::new();
    if let Some(o) = item.as_object() {
        let role = o.get("role").and_then(Value::as_str);
        let typ = o.get("type").and_then(Value::as_str);
        let content = o.get("content");
        let blocks: Vec<Value> = content.and_then(Value::as_array).cloned().unwrap_or_default();
        let types: Vec<String> =
            blocks.iter().filter_map(|b| b.get("type").and_then(Value::as_str).map(String::from)).collect();
        let has = |t: &str| types.iter().any(|x| x == t);
        if typ == Some("reasoning")
            || ((has("thinking") || has("redacted_thinking")) && !(has("text") || has("tool_use")))
        {
            kind = "reasoning";
        } else if typ == Some("function_call")
            || (role == Some("assistant") && (py::truthy(o.get("tool_calls")) || has("tool_use")))
        {
            kind = "call";
        } else if typ == Some("function_call_output") || role == Some("tool") || has("tool_result") {
            kind = "result";
        } else if role == Some("user") {
            kind = "user";
        } else if role == Some("assistant") {
            kind = "assistant";
        }
        if let Some(Value::String(s)) = content {
            texts.push(s.clone());
        }
        for b in &blocks {
            if b.is_object() {
                let t = b
                    .get("text")
                    .filter(|v| py::truthy(Some(v)))
                    .or_else(|| b.get("content").filter(|v| py::truthy(Some(v))))
                    .map(|v| py::str_of(Some(v)))
                    .unwrap_or_else(|| py::str_or_empty(b.get("input").and_then(|i| i.get("command"))));
                texts.push(t);
            }
        }
        texts.push(py::str_or_empty(o.get("output")));
        for part in o.get("summary").and_then(Value::as_array).into_iter().flatten() {
            if part.is_object() {
                texts.push(py::str_or_empty(part.get("text")));
            }
        }
        if typ == Some("function_call") {
            let args = py::str_or_empty(o.get("arguments"));
            let parsed = serde_json::from_str::<Value>(if args.is_empty() { "{}" } else { &args }).ok();
            texts.push(match parsed.and_then(|p| p.get("command").filter(|c| py::truthy(Some(c))).cloned()) {
                Some(c) => py::str_of(Some(&c)),
                None => args,
            });
        }
        for call in o.get("tool_calls").and_then(Value::as_array).into_iter().flatten() {
            texts.push(py::str_or_empty(call.get("function").and_then(|f| f.get("arguments"))));
        }
    }
    let images =
        if size < 5_000_000 { raw.matches("\"input_image\"").count() + raw.matches("\"image\"").count() } else { 0 };
    let joined: String = texts.iter().filter(|t| !t.is_empty()).cloned().collect::<Vec<_>>().join(" ");
    let preview: String = joined.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(160).collect();
    if kind == "user" && preview.starts_with("[harness]") {
        kind = "note";
    }
    json!({"kind": kind, "chars": size, "preview": preview, "images": images})
}

pub type Listener = Box<dyn Fn(&Value) + Send + Sync>;
type Shared = Arc<dyn Fn(&Value) + Send + Sync>;

/// What `state()` reads of the agent: kept current here, since a turn holds the agent itself.
#[derive(Default, Clone)]
struct View {
    cfg: Obj,
    meta: Obj,
    items: usize,
    provider: String,
    steer: bool,
}

#[derive(Default)]
struct State {
    busy: bool,
    stopping: bool,
    fresh: bool,
    seq: u64,
    buffer: VecDeque<Value>,
    /// The reply being streamed, and whether its call ended (its reply is then in the transcript).
    said: String,
    call_done: bool,
    retry: Option<Value>,
    doing: Option<Value>,
    transport_notice: Option<Value>,
    queued: Vec<String>,
    waiting: Vec<Value>,
    deferred: Vec<(String, Images)>,
    /// Settings chosen mid-turn take effect once it is over.
    pending: Obj,
    interrupted_event: Option<Value>,
    asked_at: f64,
    elsewhere: bool,
    elsewhere_since: Option<f64>,
    journal_size: u64,
    titling: bool,
    turn_tools: usize,
    suggestion_turn: Option<String>,
    tail_stop: Option<Arc<AtomicBool>>,
    /// The `!command` running, for Esc to stop.
    shell: Option<Cancel>,
    last_snap: Option<Arc<Gate>>,
    view: View,
}

/// Shared between the controller and the agent's observer (which runs on the worker thread).
struct Hub {
    listeners: Mutex<Vec<(u64, Shared)>>,
    next_listener: Mutex<u64>,
    state: Mutex<State>,
    dir: PathBuf,
    cwd: PathBuf,
    out_dir: PathBuf,
    snaps: Arc<Snapshots>,
}

impl Hub {
    fn emit(&self, event: Value) {
        let kind = event.get("type").and_then(Value::as_str).unwrap_or("").to_string();
        if kind == "turn_end" {
            let ok = matches!(event.get("status").and_then(Value::as_str), Some("replied" | "done"));
            let turn = ok.then(|| uuid::Uuid::new_v4().simple().to_string());
            lock(&self.state).suggestion_turn = turn.clone();
            let marker = json!({"outcome": event.get("status"), "time": now(), "turn_id": turn,
                                "summary": py::take_chars(&py::str_or_empty(event.get("summary")), 300)});
            let _ = std::fs::create_dir_all(self.dir.join(".state"));
            let _ = emptyhand_core::write_json(&self.dir.join(".state").join("workbench.json"), &marker);
        }
        let event = {
            let mut st = lock(&self.state);
            if kind == "retry" {
                st.retry = Some(event.clone());
            } else if matches!(
                kind.as_str(),
                "model_call" | "text" | "reasoning" | "tool_start" | "retry_end" | "turn_end" | "transport_fallback"
            ) {
                st.retry = None;
            }
            st.doing = doing(&event, st.doing.as_ref());
            if kind == "transport_fallback" {
                st.transport_notice = Some(event.clone());
            } else if kind == "model_call" || kind == "turn_end" {
                st.transport_notice = None;
            }
            st.seq += 1;
            let mut e = event;
            e["seq"] = json!(st.seq);
            st.buffer.push_back(e.clone());
            while st.buffer.len() > BUFFER {
                st.buffer.pop_front();
            }
            // taken with the number, so a listener added meanwhile gets this event either replayed or live, once
            let listeners: Vec<Shared> = lock(&self.listeners).iter().map(|(_, l)| Arc::clone(l)).collect();
            (e, listeners)
        };
        let (event, listeners) = event;
        for l in listeners {
            l(&event);
        }
    }

    fn state(&self) -> Value {
        let info = session::info(&self.dir).unwrap_or_default();
        let st = lock(&self.state);
        let (cfg, m) = (&st.view.cfg, &st.view.meta);
        let pending_model = st.pending.get("model").and_then(Value::as_str).map(String::from);
        let model = pending_model.or_else(|| cfg.get("model").and_then(Value::as_str).map(String::from));
        let since = if st.busy {
            json!(st.asked_at)
        } else if st.elsewhere {
            json!(st.elsewhere_since)
        } else {
            Value::Null
        };
        json!({"id": self.dir.file_name().map(|n| n.to_string_lossy().into_owned()), "title": py::str_or_empty(info.get("title")),
               "cwd": self.cwd.to_string_lossy(), "busy": st.busy, "project": session::project_path(&info), "stopping": st.stopping,
               "retry": st.retry, "transport_notice": st.transport_notice, "elsewhere": st.elsewhere && !st.busy,
               "pinned": py::truthy(info.get("pinned")), "archived": py::truthy(info.get("archived")),
               "model": cfg.get("model"), "reasoning_effort": cfg.get("reasoning_effort"),
               "efforts": session::models::model_efforts(cfg, model.as_deref()),
               "compaction": cfg.get("compaction"), "progress_updates": cfg.get("progress_updates") == Some(&json!(true)),
               "next_question": cfg.get("next_question") == Some(&json!(true)), "suggestion_turn": st.suggestion_turn,
               "provider": if st.view.provider.is_empty() { uitext::provider_of(cfg) } else { st.view.provider.clone() },
               "models_scope": uitext::models_scope(cfg),
               "connection": cfg.get("connection_id").filter(|c| py::truthy(Some(c))).cloned().unwrap_or(json!("current")),
               "account": account(cfg), "service": uitext::service_text(cfg),
               "context_tokens": m.get("last_context_tokens").filter(|v| py::truthy(Some(v))).cloned().unwrap_or(json!(0)),
               "context_window": cfg.get("context_window"),
               "context_share": uitext::context_share(cfg, m), "cost": uitext::cost_text(m, false),
               "model_calls": m.get("model_calls").cloned().unwrap_or(json!(0)), "since": since, "steer": st.view.steer,
               "commands": m.get("bash_calls").cloned().unwrap_or(json!(0)), "items": st.view.items,
               "undo_off": self.snaps.disabled(), "queued": st.queued, "queued_messages": st.waiting, "pending": st.pending})
    }

    /// While a command runs, pass on what it prints: the runtime writes a command's output to a file of its own.
    fn follow_output(self: &Arc<Self>, known: Option<PathBuf>) {
        let before: Vec<String> = std::fs::read_dir(&self.out_dir)
            .map(|r| r.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        let stop = Arc::new(AtomicBool::new(false));
        lock(&self.state).tail_stop = Some(Arc::clone(&stop));
        let hub = Arc::clone(self);
        let _ = std::thread::Builder::new().name("emptyhand-tail".into()).spawn(move || {
            use std::io::{Read, Seek, SeekFrom};
            // the file the runtime named for the command's output; else the one that appears in the folder
            let (mut path, mut pos, mut sent, mut skipped) = (known, 0u64, 0usize, false);
            let mut pending: Vec<u8> = Vec::new();
            while sent < OUTPUT_MAX {
                let mut waited = 0;
                while waited < TAIL_EVERY_MS && !stop.load(Ordering::SeqCst) {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    waited += 20;
                }
                let done = stop.load(Ordering::SeqCst);
                if path.is_none() {
                    let mut new: Vec<String> = std::fs::read_dir(&hub.out_dir)
                        .map(|r| {
                            r.filter_map(|e| e.ok())
                                .map(|e| e.file_name().to_string_lossy().into_owned())
                                .filter(|n| !before.contains(n))
                                .collect()
                        })
                        .unwrap_or_default();
                    new.sort();
                    path = new.last().map(|n| hub.out_dir.join(n));
                }
                if let Some(p) = &path
                    && let Ok(mut f) = std::fs::File::open(p)
                {
                    let _ = f.seek(SeekFrom::Start(pos));
                    let mut raw = Vec::new();
                    let _ = f.take((OUTPUT_MAX * 4) as u64).read_to_end(&mut raw);
                    pos += raw.len() as u64;
                    pending.extend(raw);
                    let cut = match std::str::from_utf8(&pending) {
                        Ok(_) => pending.len(),
                        Err(e) => e.valid_up_to(),
                    };
                    let mut text = String::from_utf8_lossy(&pending[..cut]).into_owned();
                    pending.drain(..cut);
                    if !skipped && text.contains('\n') {
                        text = text.split_once('\n').map(|(_, r)| r.to_string()).unwrap_or_default(); // the first line is the command
                        skipped = true;
                    } else if !skipped {
                        text.clear();
                    }
                    if !text.is_empty() && !done {
                        sent += text.chars().count();
                        hub.emit(json!({"type": "tool_output", "delta": text}));
                    }
                }
                if done {
                    return;
                }
            }
        });
    }

    fn stop_tail(&self) {
        if let Some(s) = lock(&self.state).tail_stop.take() {
            s.store(true, Ordering::SeqCst);
        }
    }

    /// Delivery and withdrawal must not consume an identical message queued in the other mode.
    fn forget_waiting(st: &mut State, text: &str, mode: &str, latest: bool) -> Option<Value> {
        let matches = |e: &Value| {
            e.get("text").and_then(Value::as_str) == Some(text) && e.get("mode").and_then(Value::as_str) == Some(mode)
        };
        let at = if latest { st.waiting.iter().rposition(matches) } else { st.waiting.iter().position(matches) };
        let entry = at.map(|i| st.waiting.remove(i));
        if entry.is_some()
            && let Some(i) = st.queued.iter().position(|q| q == text)
        {
            st.queued.remove(i);
        }
        entry
    }

    /// The agent's observer, as interface events.
    fn observe(self: &Arc<Self>, kind: &str, data: &Obj) {
        match kind {
            "model_call" => {
                {
                    let mut st = lock(&self.state);
                    st.said.clear();
                    st.call_done = false;
                }
                self.emit(json!({"type": "model_call", "turn": data.get("turn")}));
            }
            "stream" => {
                if lock(&self.state).retry.is_some() {
                    self.emit(json!({"type": "retry_end"}));
                }
                let event = py::str_or_empty(data.get("event"));
                let d = data.get("data").cloned().unwrap_or(json!({}));
                match event.as_str() {
                    "response.output_text.delta" => {
                        let delta = py::str_or_empty(d.get("delta"));
                        lock(&self.state).said.push_str(&delta);
                        self.emit(json!({"type": "text", "delta": delta}));
                    }
                    "response.reasoning_summary_text.delta" => {
                        self.emit(json!({"type": "reasoning", "delta": d.get("delta").cloned().unwrap_or(json!(""))}))
                    }
                    "response.output_item.done" | "response.completed" | "response.reasoning_summary_part.done" => {
                        if event == "response.completed" {
                            lock(&self.state).call_done = true; // the call ended: its reply is in the transcript
                        }
                        self.emit(json!({"type": "block_end"}));
                    }
                    _ => {}
                }
            }
            "tool_start" => {
                {
                    let mut st = lock(&self.state);
                    st.turn_tools += 1;
                    st.call_done = true;
                }
                self.emit(json!({"type": "tool_start", "name": data.get("name"), "args": data.get("args")}));
                if data.get("name").and_then(Value::as_str) == Some("bash") {
                    self.follow_output(data.get("output").and_then(Value::as_str).map(PathBuf::from));
                }
            }
            "tool_end" => {
                self.stop_tail();
                let result = py::str_of(data.get("result"));
                let (output, ok, status) = if data.get("name").and_then(Value::as_str) == Some("bash") {
                    bash_parts(&result)
                } else {
                    (result, true, String::new())
                };
                self.emit(json!({"type": "tool_end", "name": data.get("name"), "output": clip(&output, OUTPUT_MAX), "ok": ok, "status": status}));
            }
            "compaction_start" => self.emit(json!({"type": kind})),
            "compaction" | "compaction_failed" => {
                self.emit(json!({"type": "compaction", "note": export::compaction_note(data), "state": self.state()}))
            }
            "transcript_edit" => {
                let mut e = edit_event(data, data.get("when").and_then(Value::as_str) == Some("between turns"));
                e["state"] = self.state();
                self.emit(e);
            }
            "delivered" => {
                let text = py::str_or_empty(data.get("text"));
                let entry = Self::forget_waiting(&mut lock(&self.state), &text, "steer", false);
                use base64::Engine;
                let pictures: Vec<String> = data
                    .get("images")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|p| {
                        p.get("image_url")
                            .and_then(Value::as_str)
                            .and_then(|u| u.split_once(','))
                            .map(|(_, b)| b.to_string())
                    })
                    .filter_map(|b| base64::engine::general_purpose::STANDARD.decode(b).ok())
                    .filter_map(|bytes| export::store_image(&self.dir, &bytes).ok())
                    .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                    .collect();
                self.emit(json!({"type": "user", "text": text, "queued": true,
                                 "queue_id": entry.as_ref().and_then(|e| e.get("id")).cloned(), "images": pictures.len(), "pictures": pictures}));
            }
            "retry" => {
                lock(&self.state).said.clear(); // the call streams the whole reply again
                let mut e = json!({"type": "retry"});
                for (k, v) in data {
                    e[k] = v.clone();
                }
                self.emit(e);
            }
            "transport_fallback" => {
                lock(&self.state).said.clear();
                let mut e = json!({"type": kind});
                for (k, v) in data {
                    e[k] = v.clone();
                }
                self.emit(e);
            }
            _ => {}
        }
    }
}

/// How this session signs its requests, in the page's words.
fn account(cfg: &Obj) -> String {
    let text = uitext::plan_text(cfg);
    if session::credentials_problem(cfg).is_none()
        && (text.starts_with("Not signed in") || text.ends_with("no API key"))
    {
        let base = cfg
            .get("api_base")
            .filter(|b| py::truthy(Some(b)))
            .map_or_else(|| "the configured service".into(), |b| py::str_of(Some(b)));
        return format!("Using {base}");
    }
    text.replace("/login, or set", "sign in under Settings, or set")
        .replace("no key: emptyhand login anthropic", "no key: add one under Settings")
}

fn journal_size(dir: &Path) -> u64 {
    std::fs::metadata(dir.join("log").join("journal.jsonl")).map(|m| m.len()).unwrap_or(0)
}

fn files_listing(done: &[(String, String)]) -> String {
    let more = if done.len() > 20 { format!(" and {} more", done.len() - 20) } else { String::new() };
    done.iter().take(20).map(|(_, p)| p.as_str()).collect::<Vec<_>>().join(", ") + &more
}

fn status_paths(done: &[(String, String)]) -> Vec<Value> {
    done.iter().map(|(s, p)| json!({"status": s, "path": p})).collect()
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        // A link is not copied (F-08): `copy` would follow it and pull its target's contents into the session.
        let ft = entry.file_type()?;
        if ft.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if ft.is_file() {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

pub struct Controller {
    pub dir: PathBuf,
    pub cwd: PathBuf,
    pub agent: Arc<Mutex<Agent>>,
    pub snaps: Arc<Snapshots>,
    cancel: Cancel,
    inbox: Inbox,
    hub: Arc<Hub>,
    worker: Mutex<Option<JoinHandle<()>>>,
    /// The MCP servers to name in the first message (an ACP client's own included), when not the settings'.
    pub mcp_names: Mutex<Option<Vec<String>>>,
    /// Said before the next message of a loaded session whose MCP servers changed.
    pub mcp_refresh: Mutex<Option<String>>,
    pub closed: Arc<AtomicBool>,
}

impl Controller {
    pub fn open(session_dir: &Path, cwd: &Path) -> Result<Arc<Self>, String> {
        let mut agent = Agent::new(session_dir);
        agent.io.log_to_stderr = false;
        for line in crate::mcp_tools::attach(&mut agent, session_dir) {
            agent.log(&line);
        }
        agent.io.steerable = true; // someone types here: a message can steer a running response
        session::hooks::attach(&mut agent, session_dir, cwd);
        let resumed = agent.start()?;
        let fresh = !resumed || agent.items.is_empty();
        let workdir = agent
            .cfg
            .get("workdir")
            .filter(|w| py::truthy(Some(w)))
            .map_or_else(|| cwd.to_path_buf(), |w| PathBuf::from(py::str_of(Some(w))));
        let snaps = Arc::new(Snapshots::new(session_dir, &workdir));
        let view = view_of(&agent);
        let marker: Value = std::fs::read(session_dir.join(".state").join("workbench.json"))
            .ok()
            .and_then(|r| serde_json::from_slice(&r).ok())
            .unwrap_or(json!({}));
        let suggestion_turn = (matches!(marker.get("outcome").and_then(Value::as_str), Some("replied" | "done")))
            .then(|| marker.get("turn_id").and_then(Value::as_str).map(String::from))
            .flatten();
        let hub = Arc::new(Hub {
            listeners: Mutex::new(Vec::new()),
            next_listener: Mutex::new(0),
            state: Mutex::new(State {
                fresh,
                view,
                suggestion_turn,
                journal_size: journal_size(session_dir),
                ..Default::default()
            }),
            dir: session_dir.to_path_buf(),
            cwd: cwd.to_path_buf(),
            out_dir: session_dir.join("log").join("outputs"),
            snaps: Arc::clone(&snaps),
        });
        let (cancel, inbox) = (agent.cancel_handle(), agent.inbox_handle());
        {
            // the observer runs on the worker thread while the agent is locked there: it must not lock the agent
            let h = Arc::clone(&hub);
            agent.io.observer = Some(Box::new(move |kind: &str, data: &Obj| h.observe(kind, data)));
            let h = Arc::clone(&hub);
            agent.meta_tap = Some(Box::new(move |cfg: &Obj, meta: &Obj| {
                let mut st = lock(&h.state);
                st.view.cfg = cfg.clone();
                st.view.meta = meta.clone();
            }));
        }
        let agent = Arc::new(Mutex::new(agent));
        let me = Arc::new(Self {
            dir: session_dir.to_path_buf(),
            cwd: cwd.to_path_buf(),
            agent,
            snaps,
            cancel,
            inbox,
            hub,
            worker: Mutex::new(None),
            mcp_names: Mutex::new(None),
            mcp_refresh: Mutex::new(None),
            closed: Arc::new(AtomicBool::new(false)),
        });
        let elsewhere = me.locked_elsewhere();
        lock(&me.hub.state).elsewhere = elsewhere;
        let weak = Arc::downgrade(&me);
        let closed = Arc::clone(&me.closed);
        let _ = std::thread::Builder::new().name("emptyhand-watch".into()).spawn(move || watch(weak, closed));
        Ok(me)
    }

    /// Listen to the session's events; returns the id `unlisten` takes.
    pub fn listen(&self, l: Listener) -> u64 {
        let mut n = lock(&self.hub.next_listener);
        *n += 1;
        lock(&self.hub.listeners).push((*n, Arc::from(l)));
        *n
    }

    /// Listen from the event after `after` (the events still kept, or None when the gap is too old), with the
    /// state and number the stream starts from; all in one step, so nothing falls between.
    pub fn listen_from(&self, after: Option<u64>, l: Listener) -> (u64, Option<Vec<Value>>, Value, u64) {
        let state = self.state();
        let st = lock(&self.hub.state);
        let missed = after.and_then(|a| replay(&st, a));
        let mut n = lock(&self.hub.next_listener);
        *n += 1;
        lock(&self.hub.listeners).push((*n, Arc::from(l)));
        (*n, missed, state, st.seq)
    }

    pub fn listening(&self) -> bool {
        !lock(&self.hub.listeners).is_empty()
    }

    pub fn unlisten(&self, id: u64) {
        lock(&self.hub.listeners).retain(|(i, _)| *i != id);
    }

    pub fn emit(&self, event: Value) {
        self.hub.emit(event);
    }

    pub fn seq(&self) -> u64 {
        lock(&self.hub.state).seq
    }

    /// Events emitted after `last_seq` when still in the ring buffer, or None if the gap is too old.
    pub fn replay_after(&self, last_seq: u64) -> Option<Vec<Value>> {
        replay(&lock(&self.hub.state), last_seq)
    }

    /// What an interface shows around the conversation: the model, the context, the cost.
    pub fn state(&self) -> Value {
        self.hub.state()
    }

    pub fn busy(&self) -> bool {
        lock(&self.hub.state).busy
    }

    /// A turn of another process runs, followed here.
    pub fn elsewhere(&self) -> bool {
        lock(&self.hub.state).elsewhere
    }

    pub fn asked_at(&self) -> f64 {
        lock(&self.hub.state).asked_at
    }

    /// What a working turn is at now, for Activity to show.
    pub fn doing(&self) -> Option<Value> {
        lock(&self.hub.state).doing.clone()
    }

    pub fn fresh(&self) -> bool {
        lock(&self.hub.state).fresh
    }

    fn agent(&self) -> MutexGuard<'_, Agent> {
        lock(&self.agent)
    }

    /// The agent's config as `state()` sees it, without waiting for a running turn.
    pub fn cfg(&self) -> Obj {
        lock(&self.hub.state).view.cfg.clone()
    }

    fn refresh_view(&self, agent: &Agent) {
        lock(&self.hub.state).view = view_of(agent);
    }

    /// What this process wrote to the journal is not another's work.
    fn mine(&self) {
        lock(&self.hub.state).journal_size = journal_size(&self.dir);
    }

    /// Whether another Emptyhand process runs a turn of this session now: it holds the session's lock.
    pub fn locked_elsewhere(&self) -> bool {
        if self.busy() {
            return false;
        }
        let Ok(f) = std::fs::OpenOptions::new().read(true).open(self.dir.join(".state").join("session.lock")) else {
            return false;
        };
        match f.try_lock_shared() {
            Ok(()) => {
                let _ = f.unlock();
                false
            }
            Err(_) => true,
        }
    }

    fn invalidate_suggestion(&self, persist: bool) {
        lock(&self.hub.state).suggestion_turn = None;
        if !persist {
            return;
        }
        let path = self.dir.join(".state").join("workbench.json");
        if let Some(mut marker) =
            std::fs::read(&path).ok().and_then(|r| serde_json::from_slice::<Value>(&r).ok()).filter(Value::is_object)
        {
            marker.as_object_mut().map(|m| m.remove("turn_id"));
            let _ = emptyhand_core::write_json(&path, &marker);
        }
    }

    /// The next-question suggestion for a turn: answered by the page's own request, never sent to the model unasked.
    pub fn suggest(&self, turn: &str, cancel: bool) -> Value {
        let st = lock(&self.hub.state);
        if turn.is_empty() || st.suggestion_turn.as_deref() != Some(turn) {
            return json!({"turn": turn, "status": "stale", "text": ""});
        }
        if cancel {
            return json!({"turn": turn, "status": "cancelled", "text": ""});
        }
        json!({"turn": turn, "status": "disabled", "text": ""})
    }

    /// Start a turn, steer the running one ("steer"), or defer a separate turn until it finishes ("queue").
    pub fn send(self: &Arc<Self>, text: &str, images: Images, mode: &str) -> Result<&'static str, ControlError> {
        if mode != "steer" && mode != "queue" {
            return err("Message mode must be steer or queue.");
        }
        let text = text.trim();
        if text.is_empty() && images.is_empty() {
            return err("The message is empty.");
        }
        let text = if text.is_empty() { "(see the image)".to_string() } else { text.to_string() };
        {
            let mut st = lock(&self.hub.state);
            if st.busy {
                let attachments: Vec<Value> = images
                    .iter()
                    .map(|(name, data)| {
                        let picture = export::store_image(&self.dir.join(".state").join("queue"), data)
                            .ok()
                            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                            .unwrap_or_default();
                        json!({"name": name, "picture": picture})
                    })
                    .collect();
                st.queued.push(text.clone());
                st.waiting.push(json!({"id": uuid::Uuid::new_v4().simple().to_string(), "text": text, "mode": mode, "images": attachments}));
                if mode == "queue" {
                    st.deferred.push((text.clone(), images));
                    drop(st);
                } else {
                    let parts: Vec<Value> = images.iter().filter_map(|(_, d)| image_part(d)).collect();
                    drop(st);
                    self.inbox.queue_message(&text, parts);
                }
                self.emit(json!({"type": "queue_changed", "state": self.state()}));
                return Ok("queued");
            }
        }
        if self.locked_elsewhere() {
            lock(&self.hub.state).elsewhere = true;
            return err("The model is working on this session in another Emptyhand window or terminal. Your \
                        message stays in the input: send it once that turn is done.");
        }
        if let Some(p) = session::credentials_problem(&self.cfg()) {
            return err(p);
        }
        self.invalidate_suggestion(true);
        self.cancel.reset();
        {
            let mut st = lock(&self.hub.state);
            st.stopping = false;
            st.busy = true;
            st.asked_at = now();
        }
        let n = self.asked().len();
        self.emit(json!({"type": "user", "text": text, "images": images.len(), "n": n}));
        let me = Arc::clone(self);
        let handle = std::thread::Builder::new()
            .name("emptyhand-turn".into())
            .spawn(move || me.work(text, images))
            .map_err(|e| ControlError::new(e.to_string()))?;
        *lock(&self.worker) = Some(handle);
        Ok("started")
    }

    /// Take back a message sent while the model worked. An id names one of several with the same text.
    pub fn unqueue(&self, text: &str, queue_id: &str) -> Result<(), ControlError> {
        let mut st = lock(&self.hub.state);
        let mut text = text.to_string();
        let entry = if queue_id.is_empty() {
            None
        } else {
            let e = st.waiting.iter().find(|e| e.get("id").and_then(Value::as_str) == Some(queue_id)).cloned();
            if e.is_none() {
                return err("The model has read it already.");
            }
            e
        };
        if let Some(e) = &entry {
            text = py::str_or_empty(e.get("text"));
        }
        if entry.as_ref().is_none_or(|e| e.get("mode").and_then(Value::as_str) == Some("queue")) {
            let deferred: Vec<Value> =
                st.waiting.iter().filter(|e| e.get("mode").and_then(Value::as_str) == Some("queue")).cloned().collect();
            let index = (0..st.deferred.len()).rev().find(|&i| {
                if queue_id.is_empty() {
                    st.deferred[i].0 == text
                } else {
                    deferred.get(i).and_then(|d| d.get("id")).and_then(Value::as_str) == Some(queue_id)
                }
            });
            if let Some(i) = index {
                st.deferred.remove(i);
                let removed = deferred.get(i).cloned();
                if let Some(r) = &removed
                    && let Some(at) = st.waiting.iter().position(|w| w == r)
                {
                    st.waiting.remove(at);
                }
                if let Some(at) = st.queued.iter().position(|q| *q == text) {
                    st.queued.remove(at);
                }
                drop(st);
                self.emit(json!({"type": "unqueued", "text": text, "queue_id": removed.and_then(|r| r.get("id").cloned()), "state": self.state()}));
                return Ok(());
            }
        }
        if let Some(e) = &entry {
            let last = st.waiting.iter().rfind(|w| {
                w.get("mode").and_then(Value::as_str) == Some("steer")
                    && w.get("text").and_then(Value::as_str) == Some(text.as_str())
            });
            if last != Some(e) {
                return err("Take back the newest matching message first.");
            }
        }
        if !st.queued.contains(&text) || !self.inbox.unqueue(&text) {
            return err("The model has read it already.");
        }
        let removed = Hub::forget_waiting(&mut st, &text, "steer", true);
        drop(st);
        self.emit(json!({"type": "unqueued", "text": text, "queue_id": removed.and_then(|r| r.get("id").cloned()), "state": self.state()}));
        Ok(())
    }

    /// The messages the person sent as turns (not the ones delivered mid-turn), oldest first.
    pub fn asked(&self) -> Vec<Obj> {
        export::timeline(&self.dir)
            .into_iter()
            .filter(|e| e.get("kind").and_then(Value::as_str) == Some("user") && !py::truthy(e.get("queued")))
            .collect()
    }

    /// Wait for the running turn (and what it took up after it) to end.
    pub fn join(&self) {
        let h = lock(&self.worker).take();
        if let Some(h) = h {
            let _ = h.join();
        }
    }

    fn work(self: &Arc<Self>, text: String, images: Images) {
        let mut message = Some((text, images));
        while let Some((text, images)) = message.take() {
            if !self.turn(&text, &images) {
                break;
            }
            let leftover = self.inbox.take_pending(Some(1)).into_iter().next();
            let mut st = lock(&self.hub.state);
            let (next, mode, pics): (Option<(String, Images)>, &str, Vec<String>) = match leftover {
                Some((t, parts)) => {
                    let pics = parts
                        .iter()
                        .filter_map(|p| p.get("image_url").and_then(Value::as_str).map(String::from))
                        .collect();
                    (
                        Some((t, parts.iter().filter_map(part_bytes).map(|d| ("image".to_string(), d)).collect())),
                        "steer",
                        pics,
                    )
                }
                None if !st.deferred.is_empty() => {
                    let (t, imgs) = st.deferred.remove(0);
                    let pics = imgs
                        .iter()
                        .filter_map(|(_, d)| image_part(d))
                        .filter_map(|p| p.get("image_url").and_then(Value::as_str).map(String::from))
                        .collect();
                    (Some((t, imgs)), "queue", pics)
                }
                None => (None, "steer", Vec::new()),
            };
            if let Some((t, imgs)) = &next {
                let entry = Hub::forget_waiting(&mut st, t, mode, false);
                drop(st);
                let n = self.asked().len();
                self.emit(json!({"type": "user", "text": t, "images": imgs.len(), "queue_id": entry.and_then(|e| e.get("id").cloned()),
                                 "pics": pics, "n": n}));
            }
            message = next;
        }
        self.hub.stop_tail();
        self.mine();
        let (deferred, stopped) = {
            let mut st = lock(&self.hub.state);
            st.busy = false;
            st.stopping = false;
            st.queued.clear();
            st.waiting.clear();
            (std::mem::take(&mut st.deferred), st.interrupted_event.take())
        };
        if !deferred.is_empty() {
            // A failed turn must not silently discard the follow-ups it never started.
            use base64::Engine;
            let images: Vec<Value> = deferred
                .iter()
                .flat_map(|(_, imgs)| imgs.iter())
                .map(|(name, data)| {
                    json!({
                "name": name, "data": base64::engine::general_purpose::STANDARD.encode(data),
                "url": image_part(data).and_then(|p| p.get("image_url").cloned())})
                })
                .collect();
            self.emit(json!({"type": "returned", "texts": deferred.iter().map(|(t, _)| t.clone()).collect::<Vec<_>>(), "images": images}));
        }
        let problem = self.apply_pending();
        {
            let agent = self.agent();
            self.refresh_view(&agent);
        }
        let state = self.state();
        // A visible "Stopped" receipt must mean rewind is safe, not that cleanup is still busy.
        if let Some(mut stopped) = stopped {
            stopped["state"] = state.clone();
            self.emit(stopped);
        }
        let mut idle = json!({"type": "idle", "state": state});
        if let Some(p) = problem {
            idle["problem"] = json!(p);
        }
        self.emit(idle);
    }

    /// The model or effort chosen while the turn ran, set now that it is over (what could not be, said).
    fn apply_pending(&self) -> Option<String> {
        let pending = std::mem::take(&mut lock(&self.hub.state).pending);
        let mut items: Vec<(String, Value)> = pending.into_iter().collect();
        items.sort_by_key(|(k, _)| k != "model"); // the effort is the model's
        for (key, value) in items {
            let value = if key == "reasoning_effort" {
                session::models::fit_effort(&value, &session::models::model_efforts(&self.cfg(), None))
            } else {
                value
            };
            if let Err(e) = self.configure(&key, value) {
                return Some(e.0);
            }
        }
        None
    }

    fn messages(&self) -> Vec<Value> {
        std::fs::read(self.dir.join("messages.json"))
            .ok()
            .and_then(|r| serde_json::from_slice::<Value>(&r).ok())
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default()
    }

    /// messages.json, as the terminal interface keeps it: what a rewind and an undo go back to.
    fn save_messages(&self, records: &[Value]) {
        let _ = emptyhand_core::write_json(&self.dir.join("messages.json"), &Value::Array(records.to_vec()));
    }

    fn turn(self: &Arc<Self>, text: &str, images: &[(String, Vec<u8>)]) -> bool {
        let mut agent = self.agent();
        let session_lock = match agent.lock() {
            Ok(l) => l,
            Err(_) => {
                drop(agent);
                // taken by another process just now: the message was not sent, and goes back to the input
                lock(&self.hub.state).elsewhere = true;
                self.emit(json!({"type": "turn_end", "status": "error", "not_sent": [text], "give_back": [text],
                                 "summary": "The model is working on this session in another Emptyhand window or terminal; your message was not sent."}));
                return false;
            }
        };
        agent.sync(); // turns run meanwhile by another Emptyhand on this session come first
        let (at, sent) = (agent.items.len(), now());
        lock(&self.hub.state).turn_tools = 0;
        // the snapshot of the files is taken while the model is first called: commands wait for it, the model does not
        let gate = Arc::new(Gate::default());
        let commit: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        {
            let (snaps, opened, dir, commit) =
                (Arc::clone(&self.snaps), Arc::clone(&gate), self.dir.clone(), Arc::clone(&commit));
            let asked = py::take_chars(text, 4000).to_string();
            let label: String = text.lines().next().unwrap_or("").chars().take(80).collect();
            let started = std::thread::Builder::new().name("emptyhand-snapshot".into()).spawn(move || {
                let c = snaps.checkpoint(&label);
                let path = dir.join("messages.json");
                let mut records: Vec<Value> = std::fs::read(&path)
                    .ok()
                    .and_then(|r| serde_json::from_slice::<Value>(&r).ok())
                    .and_then(|v| v.as_array().cloned())
                    .unwrap_or_default();
                records.push(json!({"items": at, "commit": c, "text": asked, "time": sent}));
                let _ = emptyhand_core::write_json(&path, &Value::Array(records));
                *lock(&commit) = c;
                opened.open();
            });
            if started.is_err() {
                gate.open();
            }
        }
        lock(&self.hub.state).last_snap = Some(Arc::clone(&gate));
        agent.tools_gate = Some(Arc::clone(&gate));
        let mut parts = Vec::new();
        for (_, data) in images {
            let _ = export::store_image(&self.dir, data);
            if let Some(p) = image_part(data) {
                parts.push(p);
            }
        }
        let mut text_sent = text.to_string();
        let fresh = std::mem::take(&mut lock(&self.hub.state).fresh);
        let refresh = lock(&self.mcp_refresh).take();
        if fresh {
            let trusted = agent.cfg.get("project_instructions").is_none_or(|v| *v != json!(false));
            let names =
                if agent.tools_only() || agent.mcp_native() { Some(Vec::new()) } else { lock(&self.mcp_names).clone() };
            // The settings' servers get a tool index; an ACP client's own servers (named here) are named only.
            let index = if names.is_none() { crate::mcp_tools::settings_index() } else { None };
            text_sent =
                session::context_block_indexed(&self.cwd, trusted, names.as_deref(), index.as_deref()) + &text_sent;
        } else if let Some(r) = refresh {
            text_sent = format!("{r}\n\n{text_sent}");
        }
        lock(&self.hub.state).call_done = false;
        let t0 = std::time::Instant::now();
        let result = agent.submit(&text_sent, parts);
        agent.tools_gate = None;
        let elapsed = (t0.elapsed().as_secs_f64() * 10.0).round() / 10.0;
        let (status, summary) = match result {
            Err(Cancelled) => {
                // The part of a reply on screen when it was stopped stays in the conversation, for the model too.
                let (said, call_done) = {
                    let mut st = lock(&self.hub.state);
                    (std::mem::take(&mut st.said), st.call_done)
                };
                let cut = if call_done { String::new() } else { said.trim().to_string() };
                let kept = if cut.is_empty() { None } else { said_item(agent.provider.name(), &cut) };
                if kept.is_some() {
                    agent.journal("assistant", json!({"text": cut}));
                }
                agent.interrupted();
                if let Some(k) = kept.clone() {
                    agent.items.push(k);
                    agent.save_transcript(true);
                    agent.save_meta();
                }
                let mut pending: Vec<(String, Vec<Value>)> = self.inbox.take_pending(None);
                let deferred = std::mem::take(&mut lock(&self.hub.state).deferred);
                pending.extend(
                    deferred.into_iter().map(|(t, imgs)| (t, imgs.iter().filter_map(|(_, d)| image_part(d)).collect())),
                );
                let dropped: Vec<String> = pending.iter().map(|(t, _)| t.clone()).collect();
                let returned_images: Vec<Value> = pending
                    .iter()
                    .flat_map(|(_, parts)| parts.iter())
                    .filter_map(|p| p.get("image_url").and_then(Value::as_str))
                    .map(
                        |u| json!({"name": "image", "data": u.split_once(',').map(|(_, b)| b).unwrap_or(""), "url": u}),
                    )
                    .collect();
                drop(session_lock);
                self.refresh_view(&agent);
                drop(agent);
                // Never block stop on an unfinished snapshot; and no diff when no tool ran in this turn.
                if gate.wait(std::time::Duration::ZERO) && lock(&self.hub.state).turn_tools > 0 {
                    self.report_changes(lock(&commit).as_deref());
                }
                let give_back = lock(&self.hub.state).queued.clone();
                lock(&self.hub.state).interrupted_event = Some(
                    json!({"type": "turn_end", "status": "interrupted", "summary": "",
                    "not_sent": dropped, "give_back": give_back, "returned_images": returned_images, "kept": kept.is_some()}),
                );
                return false;
            }
            Ok(r) => r,
        };
        drop(session_lock);
        self.refresh_view(&agent);
        drop(agent);
        while !gate.wait(std::time::Duration::from_secs(1)) {}
        self.report_changes(lock(&commit).as_deref());
        self.emit(json!({"type": "turn_end", "status": status, "summary": if status != "replied" { summary.clone() } else { String::new() },
                         "elapsed_s": elapsed}));
        let payload = json!({"session": self.dir.file_name().map(|n| n.to_string_lossy().into_owned()),
                             "cwd": self.cwd.to_string_lossy(), "status": status, "elapsed_s": elapsed});
        session::hooks::run_event("post_turn", payload.as_object().expect("object"), Some(&self.cwd), false);
        let done = status == "replied" || status == "done";
        let title = {
            let mut st = lock(&self.hub.state);
            let go = done && !st.titling && session::auto_titles();
            if go {
                st.titling = true; // one try per session opened: a failed one is not repeated
            }
            go
        };
        if title {
            let me = Arc::clone(self);
            let _ = std::thread::Builder::new().name("emptyhand-title".into()).spawn(move || {
                if let Some(t) = session::auto_title(&me.dir) {
                    me.emit(json!({"type": "title", "title": t}));
                }
            });
        }
        done
    }

    /// After a turn: which files it changed, kept in the journal so the conversation shows it again later.
    fn report_changes(&self, commit: Option<&str>) {
        let Some(commit) = commit else { return };
        if self.snaps.disabled().is_some() {
            return;
        }
        let Ok(found) = self.snaps.diff(commit, None, 0, "", &[]) else { return };
        let to = py::str_or_empty(found.get("to"));
        self.snaps.finish(commit, &to);
        let files: Vec<Value> = found["files"].as_array().cloned().unwrap_or_default().into_iter().take(200).collect();
        if !files.is_empty() {
            self.agent().journal("changes", json!({"files": files, "commit": commit, "to": to}));
            self.emit(json!({"type": "changes", "files": files, "commit": commit, "to": to}));
        }
    }

    /// Stop the running turn (cut the model response, kill the running command), or the running `!command`.
    pub fn interrupt(&self) {
        if let Some(c) = lock(&self.hub.state).shell.clone() {
            c.cancel();
            return;
        }
        let first = {
            let mut st = lock(&self.hub.state);
            if !st.busy {
                return;
            }
            let first = !st.stopping;
            st.stopping = true;
            first
        };
        if first {
            self.emit(json!({"type": "stopping"}));
        }
        self.cancel.cancel();
    }

    fn wait_snapshot(&self) {
        let gate = lock(&self.hub.state).last_snap.clone();
        if let Some(g) = gate {
            while !g.wait(std::time::Duration::from_secs(1)) {}
        }
    }

    pub fn idle(&self) -> Result<(), ControlError> {
        if self.busy() { err("This waits until the model is done.") } else { Ok(()) }
    }

    /// `!command`: run in the person's shell, in the working directory; the model gets the output with the next
    /// message unless `share` is off. The words the model reads are the terminal interface's.
    pub fn shell(&self, command: &str, share: bool) -> Result<Value, ControlError> {
        let command = command.trim().to_string();
        if command.is_empty() {
            return err("There is no command.");
        }
        let cancel = Cancel::default();
        {
            let mut st = lock(&self.hub.state);
            if st.shell.is_some() {
                return err("A shell command is already running. Stop it before starting another.");
            }
            st.shell = Some(cancel.clone());
        }
        self.invalidate_suggestion(true);
        self.emit(json!({"type": "shell_start", "command": command}));
        let limit = self.cfg().get("tool_output_max_chars").and_then(py::int_of).filter(|n| *n > 0).unwrap_or(40000);
        let out_file = std::env::temp_dir().join(format!(
            "emptyhand-shell-{}-{}.txt",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        let ran = emptyhand_core::bash::find_shell().map(|sh| {
            let env: std::collections::BTreeMap<String, String> = std::env::vars().collect();
            emptyhand_core::bash::run(
                &sh,
                &command,
                &self.cwd,
                &env,
                &out_file,
                std::time::Duration::from_secs(24 * 3600),
                &cancel,
            )
        });
        lock(&self.hub.state).shell = None;
        let raw = std::fs::read(&out_file).ok().map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
        let _ = std::fs::remove_file(&out_file);
        let (rc, mut output) = match ran {
            Some(Ok(r)) => (
                r.code,
                emptyhand_core::agent::truncate_middle(
                    &raw.split_once('\n').map(|(_, r)| r.to_string()).unwrap_or_default(),
                    limit,
                    None,
                ),
            ),
            Some(Err(e)) => (127, e.to_string()),
            None => (127, "No shell to run it in (bash or sh).".into()),
        };
        if cancel.is_set() {
            output.push_str("\n[stopped]");
        }
        if share {
            let shared = format!("I ran this command myself:\n$ {command}\n{}\n[exit {rc}]", output.trim_end());
            if self.busy() {
                self.inbox.queue_message(&shared, Vec::new());
            } else {
                self.agent().add_user_context(&shared);
                self.mine();
            }
        }
        let event = json!({"type": "shell", "command": command, "rc": rc, "output": clip(output.trim_end_matches('\n'), OUTPUT_MAX), "shared": share});
        self.emit(event.clone());
        Ok(event)
    }

    /// A diff of the working directory: between two checkpoints of a turn, or (with neither) since the person's
    /// last message, which is what undo() would put back.
    pub fn changes(&self, commit: Option<&str>, to: Option<&str>) -> Result<Value, ControlError> {
        self.wait_snapshot();
        if let Some(off) = self.snaps.disabled() {
            return Ok(json!({"off": off, "files": [], "patch": "", "label": ""}));
        }
        let (commit, label) = match commit {
            Some(c) => (c.to_string(), String::new()),
            None => {
                let entries = self.snaps.entries();
                let Some(last) = entries.last() else { return Ok(json!({"files": [], "patch": "", "label": ""})) };
                (py::str_or_empty(last.get("commit")), py::str_or_empty(last.get("label")))
            }
        };
        match self.snaps.diff(&commit, to, 200_000, "", &[]) {
            Ok(mut d) => {
                d["label"] = json!(label);
                Ok(d)
            }
            Err(e) => Err(ControlError::detail(
                "The saved checkpoint for these changes could not be read, so they cannot be shown \
                                                here. The Git panel still shows the folder's uncommitted changes.",
                e.to_string(),
            )),
        }
    }

    /// Put the files back as they were before the person's last message; the model is told with the next one.
    pub fn undo(&self) -> Result<Value, ControlError> {
        self.idle()?;
        self.invalidate_suggestion(true);
        self.wait_snapshot();
        if let Some(off) = self.snaps.disabled() {
            return err(off);
        }
        let entries = self.snaps.entries();
        let Some(newest) = entries.last().cloned() else { return err("Nothing to undo in this session.") };
        let (last, done) = match self.snaps.undo(true, false) {
            Ok(Some((e, d))) => (e, d),
            Ok(None) => (newest, Vec::new()),
            Err(e) => return err(format!("The files could not be restored: {e}")),
        };
        let label = py::str_or_empty(last.get("label"));
        if !done.is_empty() {
            self.agent().notes.push(format!(
                "[harness] the user undid the file changes made since their message “{label}”; these files are \
                                             back to their earlier state: {}.",
                files_listing(&done)
            ));
        }
        Ok(json!({"label": label, "files": status_paths(&done)}))
    }

    /// Put some of the files back as they were before the person's last message (a part of undo()).
    pub fn revert_files(&self, paths: &[String]) -> Result<Value, ControlError> {
        self.idle()?;
        self.invalidate_suggestion(true);
        self.wait_snapshot();
        if let Some(off) = self.snaps.disabled() {
            return err(off);
        }
        let entries = self.snaps.entries();
        let Some(last) = entries.last() else { return err("There is no checkpoint to put these files back to.") };
        let label = py::str_or_empty(last.get("label"));
        let done = self
            .snaps
            .restore_paths(&py::str_or_empty(last.get("commit")), paths)
            .map_err(|e| ControlError::new(format!("The files could not be restored: {e}")))?;
        if !done.is_empty() {
            self.agent().notes.push(format!(
                "[harness] the user undid the file changes made since their message “{label}”; these files are \
                                             back to their earlier state: {}.",
                files_listing(&done)
            ));
        }
        Ok(json!({"label": label, "files": status_paths(&done)}))
    }

    /// Where the transcript goes back to: before the message's item. None when a context edit took it out.
    fn cut_point(&self, items: &[Value], record: Option<&Value>, text: &str, nth: usize) -> Option<usize> {
        let snippet: String = text.trim().chars().take(200).collect();
        let found: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(_, it)| !snippet.is_empty() && uitext::user_item_text(it).contains(&snippet))
            .map(|(i, _)| i)
            .collect();
        if let Some(r) = record {
            let at = r.get("items").and_then(py::int_of).unwrap_or(0).max(0) as usize;
            if found.iter().any(|&i| at <= i && i <= at + 2) {
                return Some(at);
            }
        }
        if found.is_empty() { None } else { Some(found[nth.min(found.len() - 1)]) }
    }

    fn firsts(shown: &[Obj]) -> Vec<String> {
        shown.iter().map(|e| py::str_or_empty(e.get("text")).trim().lines().next().unwrap_or("").to_string()).collect()
    }

    pub fn rewind_preview(&self, n: i64) -> Result<Value, ControlError> {
        self.idle()?;
        let (shown, records) = (self.asked(), self.messages());
        if n < 0 || n as usize >= shown.len() {
            return err("There is no such message to go back to.");
        }
        let at = n - (shown.len() as i64 - records.len() as i64);
        let record = (at >= 0).then(|| records.get(at as usize)).flatten();
        let snap = lock(&self.hub.state).last_snap.clone();
        if snap.is_some_and(|g| !g.wait(std::time::Duration::ZERO)) {
            return Ok(
                json!({"files": [], "off": "The file checkpoint is still being saved. Only the conversation will be undone."}),
            );
        }
        let commit = record.and_then(|r| r.get("commit")).filter(|c| py::truthy(Some(c))).map(|c| py::str_of(Some(c)));
        if let Some(off) = self.snaps.disabled() {
            return Ok(json!({"files": [], "off": off}));
        }
        let Some(commit) = commit else {
            return Ok(json!({"files": [], "off": "No saved file checkpoint for this message."}));
        };
        Ok(match self.snaps.preview_restore_to(&commit) {
            Ok(files) => json!({"files": files}),
            Err(e) => json!({"files": [], "off": e.to_string()}),
        })
    }

    /// Back to before the person's message number `n`: the "conversation", the "code", or "both".
    pub fn rewind(&self, n: i64, what: &str, force: bool) -> Result<Value, ControlError> {
        self.idle()?;
        self.invalidate_suggestion(true);
        self.wait_snapshot();
        let shown = self.asked();
        if n < 0 || n as usize >= shown.len() || !matches!(what, "conversation" | "code" | "both") {
            return err("There is no such message to go back to.");
        }
        let n = n as usize;
        let records = self.messages();
        let offset = shown.len() as i64 - records.len() as i64; // records line up with the newest messages
        let ri = n as i64 - offset;
        let record = (ri >= 0).then(|| records.get(ri as usize)).flatten().cloned();
        let firsts = Self::firsts(&shown);
        let text = py::str_or_empty(shown[n].get("text"));
        let nth = firsts[..n].iter().filter(|f| **f == firsts[n]).count();
        let items = self.agent().items.clone();
        let cut = self.cut_point(&items, record.as_ref(), &text, nth);
        let commit =
            record.as_ref().and_then(|r| r.get("commit")).filter(|c| py::truthy(Some(c))).map(|c| py::str_of(Some(c)));
        let mut changes: Vec<(String, String)> = match (&commit, self.snaps.disabled()) {
            (Some(c), None) => self.snaps.changes_since(c).unwrap_or_default(),
            _ => Vec::new(),
        };
        let (code, talk) = (what == "code" || what == "both", what == "conversation" || what == "both");
        if talk && cut.is_none() {
            return err("A context edit took this message out of the transcript; only the files can go back.");
        }
        if code && !talk && changes.is_empty() {
            return err("The files have not changed since this message.");
        }
        let mut listing = files_listing(&changes);
        let mut overwritten: Vec<String> = Vec::new();
        if code
            && !changes.is_empty()
            && let Some(c) = &commit
        {
            changes = self
                .snaps
                .restore_to(c, true, force)
                .map_err(|e| ControlError::new(format!("The files could not be restored: {e}")))?;
            overwritten = lock(&self.snaps.overwritten).as_ref().map(|(_, p)| p.clone()).unwrap_or_default();
            listing = files_listing(&changes);
        }
        if talk && let Some(cut) = cut {
            {
                let mut agent = self.agent();
                agent.items.truncate(cut);
                agent.save_transcript(true);
                agent.journal("rewind", json!({"users": n}));
                agent.save_meta();
                if !code && !changes.is_empty() {
                    agent.notes.push(format!(
                        "[harness] the user rewound the conversation to before one of their messages; the files kept \
                                              the changes made after it: {listing}."
                    ));
                }
                self.refresh_view(&agent);
            }
            self.mine();
            self.save_messages(&records[..ri.max(0) as usize]);
            let mut st = lock(&self.hub.state);
            st.fresh = st.fresh || cut == 0;
        } else if code && !changes.is_empty() {
            self.agent().notes.push(format!(
                "[harness] the user put the files back as they were before their message “{}”: {listing}.",
                py::take_chars(&firsts[n], 80)
            ));
        }
        Ok(
            json!({"text": if talk { text } else { String::new() }, "files": if code { changes.len() } else { 0 }, "conversation": talk,
                  "overwritten": overwritten}),
        )
    }

    /// Put back the person's own changes that a forced rewind overwrote; the model is told with the next message.
    pub fn put_back(&self) -> Result<Value, ControlError> {
        self.idle()?;
        self.invalidate_suggestion(true);
        self.wait_snapshot();
        let Some((before, paths)) = lock(&self.snaps.overwritten).clone() else {
            return err("There are no overwritten changes to put back.");
        };
        let done = self
            .snaps
            .restore_paths(&before, &paths)
            .map_err(|e| ControlError::new(format!("The files could not be restored: {e}")))?;
        *lock(&self.snaps.overwritten) = None;
        if !done.is_empty() {
            self.agent().notes.push(format!(
                "[harness] the user put back their own changes to these files: {}.",
                files_listing(&done)
            ));
        }
        Ok(json!({"files": status_paths(&done)}))
    }

    /// A new session holding this one up to the end of the turn the person's message number `n` started: the
    /// transcript, the journal it is shown from, the images and the file snapshots. This session is left as it is.
    pub fn branch(&self, n: i64) -> Result<PathBuf, ControlError> {
        self.idle()?;
        self.wait_snapshot();
        let shown = self.asked();
        if n < 0 || n as usize >= shown.len() {
            return err("There is no such reply to branch from.");
        }
        let n = n as usize;
        let records = self.messages();
        let offset = shown.len() as i64 - records.len() as i64;
        let (mut items, meta, turn) = {
            let a = self.agent();
            (a.items.clone(), a.meta.clone(), a.meta.get("turn").cloned().unwrap_or(json!(0)))
        };
        let kept: Vec<Value> = records[..((n as i64 + 1 - offset).max(0) as usize).min(records.len())].to_vec();
        if n + 1 < shown.len() {
            let nxt = n + 1;
            let ri = nxt as i64 - offset;
            let record = (ri >= 0).then(|| records.get(ri as usize)).flatten();
            let firsts = Self::firsts(&shown);
            let nth = firsts[..nxt].iter().filter(|f| **f == firsts[nxt]).count();
            let Some(cut) = self.cut_point(&items, record, &py::str_or_empty(shown[nxt].get("text")), nth) else {
                return err(
                    "A context edit took the next message out of the transcript, so the conversation cannot be cut after this reply.",
                );
            };
            items.truncate(cut);
        }
        let info = session::info(&self.dir).unwrap_or_default();
        let d = session::create_with(&self.cwd, true, &Obj::new(), None, session::project_path(&info).is_some(), &[])
            .map_err(ControlError::new)?;
        for name in ["config.json", "prompt.md", "snapshots.json"] {
            if self.dir.join(name).exists() {
                let _ = std::fs::copy(self.dir.join(name), d.join(name));
            }
        }
        for name in ["images", "snapshots.git"] {
            if self.dir.join(name).is_dir() {
                copy_tree(&self.dir.join(name), &d.join(name)).map_err(|e| ControlError::new(e.to_string()))?;
            }
        }
        let _ = std::fs::create_dir_all(d.join("log"));
        let journal = self.dir.join("log").join("journal.jsonl");
        if journal.exists() {
            let _ = std::fs::copy(&journal, d.join("log").join("journal.jsonl"));
        }
        if n + 1 < shown.len() {
            use std::io::Write;
            if let Ok(mut f) =
                std::fs::OpenOptions::new().append(true).create(true).open(d.join("log").join("journal.jsonl"))
            {
                let line =
                    json!({"ts": (now() * 1000.0).round() / 1000.0, "turn": turn, "kind": "rewind", "users": n + 1});
                let _ = writeln!(f, "{}", py::dumps(&line, true));
            }
        }
        let _ = emptyhand_core::write_json(&d.join("messages.json"), &Value::Array(kept));
        let _ = std::fs::create_dir_all(d.join(".state"));
        let mut meta = meta;
        meta.insert("status".into(), json!("idle"));
        meta.insert("finish_summary".into(), Value::Null);
        let _ = emptyhand_core::write_json(&d.join(".state").join("meta.json"), &Value::Object(meta));
        let mut copy = Agent::new(&d); // writes the transcript with its hash and last good copy
        copy.io.log_to_stderr = false;
        copy.start().map_err(ControlError::new)?;
        copy.items = items;
        copy.save_transcript(true);
        copy.save_meta();
        let title = info
            .get("title")
            .filter(|t| py::truthy(Some(t)))
            .map_or_else(|| "Untitled".into(), |t| py::str_of(Some(t)));
        let _ = session::set_title(&d, &if title.ends_with("(branch)") { title } else { format!("{title} (branch)") });
        Ok(d)
    }

    /// The bytes and type of an image the session keeps.
    pub fn image_file(&self, raw: &str) -> Option<(Vec<u8>, String)> {
        let data = std::fs::read(raw).ok()?;
        let mime = emptyhand_providers::image_mime(&data);
        (!mime.is_empty()).then(|| (data, mime.to_string()))
    }

    /// An image the model shows in a reply (`![...](path)`): read for the page, but only an image (by its bytes), and
    /// only from the working directory, the session or the temp directory, so a reply cannot put an unrelated file of
    /// the machine on the page. Err is (HTTP status, message).
    pub fn reply_image(
        &self,
        raw: &str,
        related: &dyn Fn(&Path, &Path) -> bool,
    ) -> Result<(Vec<u8>, String), (u16, String)> {
        let workdir = self.workdir();
        let workdir = workdir.canonicalize().unwrap_or(workdir);
        let given = PathBuf::from(raw.strip_prefix("file://").unwrap_or(raw));
        let given = if given.is_absolute() { given } else { workdir.join(given) };
        let Ok(path) = given.canonicalize() else { return Err((404, "No such image here.".into())) };
        let roots: Vec<PathBuf> = [workdir.clone(), self.dir.clone(), std::env::temp_dir(), PathBuf::from("/tmp")]
            .into_iter()
            .filter_map(|r| r.canonicalize().ok())
            .collect();
        if !path.is_file() || (!roots.iter().any(|r| path.starts_with(r)) && !related(&workdir, &path)) {
            return Err((404, "No such image here.".into()));
        }
        if std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) > IMAGE_FILE_MAX {
            return Err((413, "The image is too large to show.".into()));
        }
        let data = std::fs::read(&path).map_err(|_| (404, "No such image here.".to_string()))?;
        let mime = emptyhand_providers::image_mime(&data);
        if mime.is_empty() {
            return Err((404, "That is not an image.".into()));
        }
        Ok((data, mime.to_string()))
    }

    /// The folder commands run in: the session's workdir, else where it was started.
    pub fn workdir(&self) -> PathBuf {
        self.cfg()
            .get("workdir")
            .filter(|w| py::truthy(Some(w)))
            .map_or_else(|| self.cwd.clone(), |w| PathBuf::from(py::str_of(Some(w))))
    }

    /// The transcript the model edits, item by item, for looking at: nothing here changes it.
    pub fn context(&self) -> Value {
        let (items, tokens, window) = {
            let a = self.agent();
            (
                a.items.iter().map(item_summary).collect::<Vec<_>>(),
                a.meta.get("last_context_tokens").and_then(py::int_of).unwrap_or(0),
                a.cfg.get("context_window").cloned(),
            )
        };
        let total = items.iter().map(|r| r["chars"].as_u64().unwrap_or(0)).sum::<u64>().max(1);
        let rows: Vec<Value> = items
            .into_iter()
            .map(|mut r| {
                let chars = r["chars"].as_u64().unwrap_or(0) as f64;
                r["tokens"] = json!(if tokens > 0 {
                    (tokens as f64 * chars / total as f64).round() as i64
                } else {
                    (chars / 4.0).round() as i64
                });
                r
            })
            .collect();
        json!({"items": rows, "tokens": tokens, "window": window, "path": self.dir.join("transcript.json").to_string_lossy()})
    }

    /// The model or the reasoning effort of this session (and, like /model, of new ones). Chosen while the model
    /// works, it is set when the turn is over: a turn does not change model halfway.
    pub fn configure(&self, key: &str, value: Value) -> Result<(), ControlError> {
        let mut value = value;
        if key == "reasoning_effort" {
            let cfg = self.cfg();
            let model = lock(&self.hub.state)
                .pending
                .get("model")
                .and_then(Value::as_str)
                .map(String::from)
                .or_else(|| cfg.get("model").and_then(Value::as_str).map(String::from))
                .unwrap_or_default();
            let offered = session::models::model_efforts(&cfg, Some(&model));
            if !value.as_str().is_some_and(|v| offered.iter().any(|o| o == v)) {
                return err(if offered.is_empty() {
                    format!("The reasoning effort of {model} cannot be set.")
                } else {
                    format!("{model} takes the effort {}.", uitext::efforts_text(&offered))
                });
            }
        }
        if key == "progress_updates" || key == "next_question" {
            if !value.is_boolean() {
                return err(format!("{key} must be true or false."));
            }
        } else if key == "compaction" {
            value = Value::Object(emptyhand_core::compaction::validate(Some(&value)).map_err(ControlError::new)?);
        } else if !matches!(key, "model" | "reasoning_effort") || !value.as_str().is_some_and(|v| !v.is_empty()) {
            return err(format!("{key} cannot be set here."));
        }
        {
            let mut st = lock(&self.hub.state);
            if st.busy {
                st.pending.insert(key.to_string(), value);
                return Ok(());
            }
        }
        let mut changes = Obj::new();
        changes.insert(key.to_string(), value.clone());
        let mut agent = self.agent();
        if key == "model" {
            let model = py::str_of(Some(&value));
            if let Some(gw) = agent.cfg.get("gateway").and_then(Value::as_object).cloned() {
                let route = session::services::gateway_route(&model, &gw);
                let provider = py::str_or_empty(route.get("provider"));
                if !provider.is_empty() && provider != agent.provider.name() {
                    // e.g. GPT -> Claude through one gateway: another transcript format
                    agent.switch_api(&model, &provider, &route).map_err(ControlError::new)?;
                }
                for (k, v) in route {
                    changes.insert(k, v);
                }
            }
            for (k, v) in session::model_changes(&agent.cfg, &model) {
                changes.insert(k, v);
            }
        }
        let path = self.dir.join("config.json");
        let mut cfg: Obj = std::fs::read(&path)
            .ok()
            .and_then(|r| serde_json::from_slice::<Value>(&r).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        for (k, v) in &changes {
            cfg.insert(k.clone(), v.clone());
            agent.cfg.insert(k.clone(), v.clone());
        }
        let _ = emptyhand_core::write_json(&path, &Value::Object(cfg));
        if key == "progress_updates" {
            agent.load_prompt();
        }
        self.refresh_view(&agent);
        drop(agent);
        self.mine(); // a switch of API is journaled
        Ok(())
    }
}

fn replay(st: &State, last_seq: u64) -> Option<Vec<Value>> {
    if last_seq > st.seq {
        return None;
    }
    if last_seq == st.seq {
        return Some(Vec::new());
    }
    let first = st.buffer.front().and_then(|e| e.get("seq")).and_then(Value::as_u64)?;
    if first > last_seq + 1 {
        return None;
    }
    Some(st.buffer.iter().filter(|e| e.get("seq").and_then(Value::as_u64).unwrap_or(0) > last_seq).cloned().collect())
}

fn view_of(agent: &Agent) -> View {
    let steer = agent.provider.name() == emptyhand_api::RESPONSES
        && emptyhand_providers::responses::steers(&agent.cfg, &agent.io);
    View {
        cfg: agent.cfg.clone(),
        meta: agent.meta.clone(),
        items: agent.items.len(),
        provider: agent.provider.name().to_string(),
        steer,
    }
}

/// Follow another process's turn: when the journal grows while nothing runs here, the page gets the session again as
/// it now is ("external"), with whether that turn still runs; once it ends, this agent takes up its transcript, so
/// the next message here goes on from it.
fn watch(me: std::sync::Weak<Controller>, closed: Arc<AtomicBool>) {
    while !closed.load(Ordering::SeqCst) {
        std::thread::sleep(std::time::Duration::from_millis(WATCH_EVERY_MS));
        let Some(c) = me.upgrade() else { return };
        if c.busy() {
            continue;
        }
        let size = journal_size(&c.dir);
        let (known, was) = {
            let st = lock(&c.hub.state);
            (st.journal_size, st.elsewhere)
        };
        if size == known && !was {
            continue;
        }
        let now_elsewhere = c.locked_elsewhere();
        if size == known && now_elsewhere == was {
            continue;
        }
        if c.busy() || closed.load(Ordering::SeqCst) {
            continue;
        }
        let shown = history(&c.dir);
        c.invalidate_suggestion(false);
        if !now_elsewhere {
            // the other turn ended: its transcript is this agent's now (never waiting on a turn of this process)
            if let Ok(mut agent) = c.agent.try_lock() {
                agent.sync();
                let empty = agent.items.is_empty();
                c.refresh_view(&agent);
                drop(agent);
                let mut st = lock(&c.hub.state);
                st.fresh = st.fresh && empty;
            } else {
                continue;
            }
        }
        {
            let mut st = lock(&c.hub.state);
            st.journal_size = size;
            st.elsewhere = now_elsewhere;
            let asks: Vec<&Value> =
                shown.iter().filter(|e| e["type"] == "user" && !py::truthy(e.get("queued"))).collect();
            st.elsewhere_since =
                now_elsewhere.then(|| asks.last().and_then(|e| e.get("at")).and_then(py::float_of).unwrap_or_else(now));
        }
        c.emit(json!({"type": "external", "state": c.state(), "history": shown, "done": was && !now_elsewhere}));
    }
}

/// An `input_image` part from image bytes, or None when they are not an image the APIs take.
pub fn image_part(data: &[u8]) -> Option<Value> {
    use base64::Engine;
    let mime = emptyhand_providers::image_mime(data);
    (!mime.is_empty()).then(|| {
        json!({"type": "input_image",
        "image_url": format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(data))})
    })
}

fn part_bytes(p: &Value) -> Option<Vec<u8>> {
    use base64::Engine;
    let url = p.get("image_url").and_then(Value::as_str)?;
    let (_, b64) = url.split_once(";base64,")?;
    base64::engine::general_purpose::STANDARD.decode(b64).ok()
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_command_with_no_output_is_read_by_its_status_line() {
        assert_eq!(super::bash_parts("[exit 0, 1.1s]"), (String::new(), true, "1.1s".to_string()));
        assert_eq!(super::bash_parts("out\n[exit 2, 0.3s]"), ("out".to_string(), false, "exit 2 · 0.3s".to_string()));
        assert_eq!(super::bash_parts("no status"), ("no status".to_string(), false, "not run".to_string()));
    }
}
