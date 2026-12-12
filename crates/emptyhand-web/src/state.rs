//! What the page holds: the overview of sessions, the open session's state and its conversation, and the menus and
//! dialogs that are open. Upstream keeps all of this in one `view` object and draws by hand; here each piece is a
//! signal, and the conversation is a list of entries that `log.rs` folds as upstream's `foldRun` does.

use std::collections::BTreeSet;

use dioxus::prelude::*;
use serde_json::{Value, json};

pub static OVERVIEW: GlobalSignal<Option<Value>> = Signal::global(|| None);
pub static SESSION: GlobalSignal<Option<String>> = Signal::global(|| None);
pub static STATE: GlobalSignal<Option<Value>> = Signal::global(|| None);
pub static LOG: GlobalSignal<Log> = Signal::global(Log::default);
pub static NOTICE: GlobalSignal<String> = Signal::global(String::new);
pub static TOASTS: GlobalSignal<Vec<Toast>> = Signal::global(Vec::new);
pub static MENU: GlobalSignal<Option<Menu>> = Signal::global(|| None);
pub static DIALOG: GlobalSignal<Option<Dialog>> = Signal::global(|| None);
pub static INPUT: GlobalSignal<String> = Signal::global(String::new);
pub static POPUP: GlobalSignal<Popup> = Signal::global(Popup::default);
pub static MODELS: GlobalSignal<Models> = Signal::global(Models::default);
/// The model and effort picked before there is a session.
pub static NEXT: GlobalSignal<Value> = Signal::global(|| json!({}));
pub static FOLDED: GlobalSignal<BTreeSet<String>> = Signal::global(BTreeSet::new);
pub static CWD: GlobalSignal<Option<String>> = Signal::global(|| None);
pub static TICK: GlobalSignal<u64> = Signal::global(|| 0);
/// The sidebar hidden (wide screens) or open over the page (narrow ones).
pub static NOSIDE: GlobalSignal<bool> = Signal::global(|| false);
pub static NAV: GlobalSignal<bool> = Signal::global(|| false);
pub static DRAWER: GlobalSignal<Option<Drawer>> = Signal::global(|| None);
pub static FILTER: GlobalSignal<String> = Signal::global(String::new);
pub static COMMANDS: GlobalSignal<Vec<Value>> = Signal::global(Vec::new);
pub static SETTINGS: GlobalSignal<Option<Value>> = Signal::global(|| None);
pub static FIND: GlobalSignal<Option<String>> = Signal::global(|| None);

#[derive(Clone, PartialEq, Default)]
pub struct Models {
    pub list: Option<Vec<String>>,
    pub efforts: serde_json::Map<String, Value>,
    pub error: Option<String>,
    pub scope: String,
}

#[derive(Clone, PartialEq)]
pub struct Toast {
    pub id: u64,
    pub text: String,
    pub action: Option<(String, Act)>,
    pub done: bool,
}

/// What a menu row or toast button does: named actions the app knows how to run.
#[derive(Clone, PartialEq, Debug)]
pub enum Act {
    Rename(String, String),
    Flag(String, &'static str, bool),
    Export(String, &'static str),
    ExportMenu(String),
    Delete(String, String),
    Restore(String),
    Open(String),
    NewHere(String),
    CopyText(String, String),
    RemoveProject(String),
    Archived(Option<String>, String),
    Panel(&'static str),
    Terminal,
    Undo,
    Context,
    Changes,
    Rewind,
    Settings(&'static str),
    Model(String),
    Effort(String),
    Branch(i64),
    Help,
    Diff,
    CopyLast,
    NewSession,
    MoreActions(String),
}

#[derive(Clone, PartialEq)]
pub enum Row {
    Item(String, Act, &'static str),
    Rule,
    Head(String),
}

#[derive(Clone, PartialEq)]
pub struct Menu {
    /// The element it grew from, by id (or a data-menu key), for placing it and giving the focus back.
    pub anchor: String,
    pub rows: Vec<Row>,
    pub cls: &'static str,
    pub kind: MenuKind,
    pub left: f64,
    pub top: f64,
    pub below: bool,
    pub seq: u64,
}

#[derive(Clone, PartialEq)]
pub enum MenuKind {
    Rows,
    Models,
    Project,
}

#[derive(Clone, PartialEq)]
pub enum Dialog {
    Confirm { title: String, text: String, action: String, danger: bool, then: Act },
    Text { title: String, text: String, value: String, action: String, then: TextThen },
    Choose { title: String, text: String, options: Vec<(String, String, Act)> },
    Trust { folder: String },
    Settings(String),
    Rewind,
    RewindTo { n: i64, text: String, files: Option<Vec<Value>>, off: String, revert: bool },
    Help,
}

#[derive(Clone, PartialEq, Debug)]
pub enum TextThen {
    Rename(String),
    AddProject,
    /// Review feedback on a file (and line): added to the draft, not sent.
    Feedback(String, String),
}

#[derive(Clone, PartialEq)]
pub enum Drawer {
    Changes(Value),
    Context(Value),
    Files(Value),
    Git(Value),
    Preview(Value),
    Terminal,
}

#[derive(Clone, PartialEq, Default)]
pub struct Popup {
    pub items: Vec<(String, String, bool)>,
    pub at: usize,
    /// "commands" or "files": what picking one does
    pub kind: &'static str,
}

// ---- the conversation ---------------------------------------------------------------------------------------- //

#[derive(Clone, PartialEq, Debug)]
pub enum Kind {
    You { text: String, n: Option<i64>, queued: bool, pictures: Vec<String>, pics: Vec<String>, images: i64, ended: f64 },
    Say { raw: String, cls: &'static str },
    Tool { name: String, args: Value, output: String, status: String, ok: Option<bool>, running: bool, stopped: bool, shell: Option<bool> },
    Note { text: String, cls: &'static str },
    Ctx { what: String, note: String, cls: &'static str },
    Files { files: Value, commit: String, to: String },
    Receipt { text: String, err: bool, again: Option<(i64, String)> },
}

#[derive(Clone, PartialEq, Debug)]
pub struct Entry {
    pub id: u64,
    /// When it happened (ms).
    pub at: f64,
    /// Commands in a row share a group: one box of steps.
    pub group: u64,
    pub kind: Kind,
}

#[derive(Clone, PartialEq, Default)]
pub struct Log {
    pub entries: Vec<Entry>,
    pub next: u64,
    pub group: u64,
    /// The reply being written, and the command running: their entries' ids.
    pub text: Option<u64>,
    pub tool: Option<u64>,
    pub tool_started: f64,
    pub turn_start: f64,
    pub work_description: String,
    pub clock: f64,
    pub replaying: bool,
    pub asked: Option<(i64, String)>,
    pub sent: Vec<String>,
    pub seen_users: BTreeSet<String>,
    pub retry: Option<Value>,
}

pub const ENDINGS: &[(&str, &str)] = &[
    ("interrupted", "Stopped"),
    ("stopped_refusal", "The provider's safety classifier stopped this response; nothing from it was kept."),
    ("context_full", "The conversation no longer fits the model's context window."),
    ("stopped_usage_limit", "Usage limit reached."),
    ("stopped_max_turns", "Stopped at the limit of model calls for one turn."),
    ("stopped_max_cost", "Stopped at this session's cost limit."),
];

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

pub fn tool_description(args: &Value) -> String {
    args.get("description").and_then(Value::as_str).map(|d| d.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(120).collect())
        .unwrap_or_default()
}

impl Log {
    fn add(&mut self, kind: Kind) -> u64 {
        self.next += 1;
        let id = self.next;
        self.entries.push(Entry { id, at: self.clock, group: self.group, kind });
        id
    }

    pub fn end_group(&mut self) {
        self.group += 1;
    }

    fn close_text(&mut self) {
        self.text = None;
    }

    fn get(&mut self, id: u64) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|e| e.id == id)
    }

    fn end_tool(&mut self, id: u64, data: &Value) {
        if let Some(e) = self.get(id)
            && let Kind::Tool { output, status, ok, running, stopped, .. } = &mut e.kind {
                *running = false;
                *status = s(data, "status");
                *stopped = status == "stopped";
                *ok = data.get("ok").and_then(Value::as_bool);
                let out = s(data, "output");
                *output = if !out.is_empty() { out } else if data.get("done") == Some(&json!(false)) { String::new() } else { "(no output)".into() };
            }
    }

    /// The live line's words: what the model is doing, by the latest command's description.
    pub fn live_label(&self, stopping: bool) -> String {
        if stopping {
            return "Stopping…".into();
        }
        let current = self.tool.and_then(|id| self.entries.iter().find(|e| e.id == id)).and_then(|e| match &e.kind {
            Kind::Tool { args, .. } => Some(tool_description(args)),
            _ => None,
        }).filter(|d| !d.is_empty());
        current.or_else(|| (!self.work_description.is_empty()).then(|| self.work_description.clone())).unwrap_or_else(|| "Working".into())
    }

    pub fn described(&self) -> bool {
        let current = self.tool.and_then(|id| self.entries.iter().find(|e| e.id == id)).is_some_and(|e| matches!(&e.kind, Kind::Tool { args, .. } if !tool_description(args).is_empty()));
        current || !self.work_description.is_empty()
    }

    pub fn reset(&mut self) {
        *self = Log::default();
    }

    /// One event of the session, as upstream's `showEvent` handles it.
    pub fn apply(&mut self, ev: &Value) {
        let kind = s(ev, "type");
        if kind == "user" {
            let key = if !ev.get("queued").and_then(Value::as_bool).unwrap_or(false) && ev.get("n").and_then(Value::as_i64).is_some() {
                Some(format!("turn:{}", ev["n"]))
            } else {
                ev.get("seq").and_then(Value::as_i64).map(|q| format!("event:{q}"))
            };
            if let Some(k) = key
                && !self.seen_users.insert(k) {
                    return;
                }
        }
        let before = self.clock;
        if let Some(at) = ev.get("at").and_then(Value::as_f64) {
            self.clock = at * 1000.0;
        } else if !self.replaying {
            self.clock = crate::api::now_ms();
        }
        match kind.as_str() {
            "user" => {
                self.close_text();
                self.end_group();
                let queued = ev.get("queued").and_then(Value::as_bool).unwrap_or(false);
                if !queued {
                    // the turn before it ended when its last event did
                    if let Some(Entry { kind: Kind::You { ended, .. }, .. }) = self.entries.iter_mut().rev().find(|e| matches!(&e.kind, Kind::You { queued: false, .. }))
                        && *ended == 0.0 {
                            *ended = before;
                        }
                    self.work_description.clear();
                    self.asked = ev.get("n").and_then(Value::as_i64).map(|n| (n, s(ev, "text")));
                    for e in &mut self.entries {
                        if let Kind::Receipt { again, .. } = &mut e.kind {
                            *again = None;
                        }
                    }
                    if !self.replaying {
                        self.turn_start = crate::api::now_ms();
                    }
                }
                self.sent.push(s(ev, "text"));
                let pictures = ev.get("pictures").and_then(Value::as_array).map(|a| a.iter().filter_map(|p| p.as_str().map(String::from)).collect()).unwrap_or_default();
                let pics = ev.get("pics").and_then(Value::as_array).map(|a| a.iter().filter_map(|p| p.as_str().map(String::from)).collect()).unwrap_or_default();
                self.add(Kind::You { text: s(ev, "text"), n: ev.get("n").and_then(Value::as_i64), queued, pictures, pics,
                                     images: ev.get("images").and_then(Value::as_i64).unwrap_or(0), ended: 0.0 });
            }
            "shared" => {
                self.close_text();
                self.end_group();
                let text = s(ev, "text");
                let line = text.split('\n').nth(1).or_else(|| text.split('\n').next()).unwrap_or("").to_string();
                self.add(Kind::Note { text: format!("Shared with the model: {line}"), cls: "note" });
                self.end_group();
            }
            "shell" => {
                self.close_text();
                self.end_group();
                let rc = ev.get("rc").and_then(Value::as_i64).unwrap_or(0);
                let id = self.add(Kind::Tool { name: "bash".into(), args: json!({"command": s(ev, "command")}), output: String::new(), status: String::new(),
                                               ok: None, running: true, stopped: false, shell: Some(ev.get("shared").and_then(Value::as_bool).unwrap_or(false)) });
                self.end_tool(id, &json!({"ok": rc == 0, "status": if rc == 0 { "you ran this".into() } else { format!("you ran this · exit {rc}") },
                                          "output": s(ev, "output")}));
                self.end_group();
            }
            "model_call" => {
                self.close_text();
                self.retry = None;
            }
            "text" => {
                let delta = s(ev, "delta");
                match self.text {
                    Some(id) => {
                        if let Some(Entry { kind: Kind::Say { raw, .. }, .. }) = self.get(id) {
                            raw.push_str(&delta);
                        }
                    }
                    None => {
                        self.end_group();
                        let id = self.add(Kind::Say { raw: delta, cls: "say" });
                        self.text = Some(id);
                    }
                }
            }
            "assistant" => {
                self.close_text();
                self.end_group();
                self.add(Kind::Say { raw: s(ev, "text"), cls: if ev.get("cut").and_then(Value::as_bool).unwrap_or(false) { "say cut" } else { "say" } });
            }
            "block_end" | "reasoning" | "thought" | "retry_end" => {}
            "tool_start" => {
                self.close_text();
                let args = ev.get("args").cloned().unwrap_or(json!({}));
                let d = tool_description(&args);
                if !d.is_empty() {
                    self.work_description = d;
                }
                let id = self.add(Kind::Tool { name: s(ev, "name"), args, output: String::new(), status: "running".into(), ok: None, running: true, stopped: false, shell: None });
                self.tool = Some(id);
                self.tool_started = crate::api::now_ms();
            }
            "tool_output" => {
                if let Some(id) = self.tool
                    && let Some(Entry { kind: Kind::Tool { output, .. }, .. }) = self.get(id) {
                        output.push_str(&s(ev, "delta"));
                        let n = output.chars().count();
                        if n > 6000 {
                            *output = output.chars().skip(n - 6000).collect();
                        }
                    }
            }
            "tool_end" => {
                if let Some(id) = self.tool.take() {
                    self.end_tool(id, ev);
                }
            }
            "tool" => {
                self.close_text();
                let args = ev.get("args").cloned().unwrap_or(json!({}));
                let d = tool_description(&args);
                if !d.is_empty() {
                    self.work_description = d;
                }
                let id = self.add(Kind::Tool { name: s(ev, "name"), args, output: String::new(), status: String::new(), ok: None, running: true, stopped: false, shell: None });
                self.end_tool(id, ev);
            }
            "compaction_start" => {
                self.close_text();
                self.add(Kind::Note { text: "Compacting context…".into(), cls: "note" });
            }
            "compaction" => {
                self.close_text();
                self.end_group();
                self.add(Kind::Note { text: s(ev, "note"), cls: "note" });
            }
            "context_edit" => {
                self.close_text();
                self.end_group();
                if ev.get("viewed").and_then(Value::as_bool).unwrap_or(false) {
                    self.add(Kind::Note { text: format!("The model looked at {}", s(ev, "note")), cls: "note viewed" });
                } else if ev.get("you").and_then(Value::as_bool).unwrap_or(false) {
                    self.add(Kind::Ctx { what: "You edited the context".into(), note: s(ev, "note"), cls: "" });
                } else {
                    self.add(Kind::Ctx { what: "The model edited its context".into(), note: s(ev, "note"), cls: "own" });
                }
            }
            "finish" => {
                self.close_text();
                self.end_group();
                let summary = s(ev, "summary");
                if !summary.trim().is_empty() {
                    self.add(Kind::Say { raw: summary, cls: "say finish" });
                }
            }
            "changes" => {
                self.close_text();
                self.end_group();
                self.add(Kind::Files { files: ev.get("files").cloned().unwrap_or(json!([])), commit: s(ev, "commit"), to: s(ev, "to") });
            }
            "interrupt" => {
                self.close_text();
                self.end_group();
                self.add(Kind::Receipt { text: "Stopped".into(), err: false, again: None });
            }
            "retry" => {
                self.retry = Some(ev.clone());
            }
            "transport_fallback" => {
                if !self.entries.iter().any(|e| matches!(&e.kind, Kind::Note { cls: "note transport-warning", .. })) {
                    self.add(Kind::Note { text: s(ev, "message"), cls: "note transport-warning" });
                }
            }
            "turn_end" => {
                let status = s(ev, "status");
                if ["error", "stopped_usage_limit", "stopped_refusal", "context_full"].contains(&status.as_str())
                    && let Some(id) = self.text {
                        self.entries.retain(|e| e.id != id); // the call's partial reply goes with it
                    }
                let cut = status == "interrupted" && !self.replaying && self.text.is_some();
                if cut
                    && let Some(id) = self.text
                    && let Some(Entry { kind: Kind::Say { cls, .. }, .. }) = self.get(id) {
                        *cls = "say cut";
                    }
                self.close_text();
                if cut {
                    let kept = ev.get("kept").and_then(Value::as_bool).unwrap_or(false);
                    self.add(Kind::Note { text: if kept { "Stopped mid-reply: the model has what it wrote so far.".into() }
                                                else { "Stopped mid-reply: the model does not keep this part, and it is gone on a reload.".into() }, cls: "note" });
                }
                if let Some(id) = self.tool.take() {
                    let live = self.get(id).and_then(|e| match &e.kind { Kind::Tool { output, .. } => Some(output.clone()), _ => None }).unwrap_or_default();
                    self.end_tool(id, &json!({"ok": false, "status": "stopped", "output": live}));
                }
                self.end_group();
                if let Some(Entry { kind: Kind::You { ended, .. }, .. }) = self.entries.iter_mut().rev().find(|e| matches!(&e.kind, Kind::You { queued: false, .. })) {
                    *ended = self.clock;
                }
                self.work_description.clear();
                let good = status == "replied" || status == "done";
                if !good {
                    let summary = s(ev, "summary");
                    let text = if !summary.is_empty() { summary } else {
                        ENDINGS.iter().find(|(k, _)| *k == status).map(|(_, v)| v.to_string()).unwrap_or_else(|| "The turn failed.".into())
                    };
                    let again = if status == "error" { self.asked.clone() } else { None };
                    self.add(Kind::Receipt { text, err: status != "interrupted", again });
                }
                if let Some(ns) = ev.get("not_sent").and_then(Value::as_array).filter(|a| !a.is_empty()) {
                    let texts: Vec<String> = ns.iter().filter_map(|t| t.as_str().map(String::from)).collect();
                    let back = !self.replaying && ev.get("give_back").and_then(Value::as_array).is_some_and(|a| !a.is_empty());
                    self.add(Kind::Note { text: format!("Not sent: {}{}", texts.join(" / "), if back { " · back in the input" } else { "" }), cls: "note" });
                }
                self.turn_start = 0.0;
            }
            _ => {}
        }
    }

    /// The session so far, read back: drawn as it happened.
    pub fn replay(&mut self, history: &[Value]) {
        self.reset();
        self.replaying = true;
        for ev in history {
            self.apply(ev);
        }
        self.close_text();
        self.end_group();
        if let Some(Entry { kind: Kind::You { ended, .. }, .. }) = self.entries.iter_mut().rev().find(|e| matches!(&e.kind, Kind::You { queued: false, .. }))
            && *ended == 0.0 {
                *ended = self.clock;
            }
        self.replaying = false;
    }
}

pub fn atwork(state: Option<&Value>) -> bool {
    state.is_some_and(|s| s.get("busy").and_then(Value::as_bool).unwrap_or(false) || s.get("elsewhere").and_then(Value::as_bool).unwrap_or(false))
}

static TOAST_SEQ: GlobalSignal<u64> = Signal::global(|| 0);

pub fn toast(text: impl Into<String>, action: Option<(String, Act)>) {
    let mut seq = TOAST_SEQ.write();
    *seq += 1;
    let id = *seq;
    let text = text.into();
    let mut chars = text.chars();
    let text = chars.next().map(|c| c.to_uppercase().collect::<String>() + chars.as_str()).unwrap_or_default();
    let wait = if action.is_some() { 6000 } else { 3000 };
    TOASTS.write().push(Toast { id, text, action, done: false });
    spawn(async move {
        crate::api::sleep_ms(wait).await;
        TOASTS.write().retain(|t| t.id != id);
    });
}

pub fn notice(text: impl Into<String>) {
    *NOTICE.write() = text.into();
}
