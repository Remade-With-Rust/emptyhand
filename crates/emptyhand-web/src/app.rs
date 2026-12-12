//! What the page does: load the overview, open and make sessions, follow a session's events, send messages and the
//! page's own commands, and run what a menu row or a dialog chose. The behaviour half of upstream's `app.js`.

use std::cell::RefCell;

use dioxus::prelude::*;
use futures_channel::mpsc::UnboundedSender;
use serde_json::{Value, json};

use crate::api::{self, enc};
use crate::state::*;

thread_local! {
    static STREAM: RefCell<Option<api::Stream>> = const { RefCell::new(None) };
    static EVENTS: RefCell<Option<UnboundedSender<(u64, Value)>>> = const { RefCell::new(None) };
    static LOAD: RefCell<u64> = const { RefCell::new(0) };
    static TICKET: RefCell<String> = const { RefCell::new(String::new()) };
    /// The live stream's own ticket: the asset ticket does not open it (F-09).
    static EVENTS_TICKET: RefCell<String> = const { RefCell::new(String::new()) };
    static PENDING: RefCell<Option<(String, &'static str)>> = const { RefCell::new(None) };
    /// The load whose stream has said hello: it listens, so what is sent now is seen.
    static GREETED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub fn set_events(tx: UnboundedSender<(u64, Value)>) {
    EVENTS.with(|e| *e.borrow_mut() = Some(tx));
}

pub fn ticket() -> String {
    TICKET.with(|t| t.borrow().clone())
}

fn load() -> u64 {
    LOAD.with(|l| *l.borrow())
}

pub fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

pub fn short(path: &str) -> String {
    let home = OVERVIEW.read().as_ref().map(|o| s(o, "home")).unwrap_or_default();
    if !home.is_empty() && path.starts_with(&home) { format!("~{}", &path[home.len()..]) } else { path.to_string() }
}

pub fn base_name(path: &str) -> String {
    path.split(['/', '\\']).filter(|p| !p.is_empty()).next_back().unwrap_or("/").to_string()
}

/// `?cwd=...` or `?no_project=1` for where the page is.
pub fn with_cwd(path: &str) -> String {
    let sep = if path.contains('?') { "&" } else { "?" };
    match CWD.cloned() {
        Some(c) if c.is_empty() => path.to_string(),
        Some(c) => format!("{path}{sep}cwd={}", enc(&c)),
        None => if OVERVIEW.read().is_some() { format!("{path}{sep}no_project=1") } else { path.to_string() },
    }
}

fn location_body() -> Value {
    match CWD.cloned() {
        Some(c) => json!({"cwd": c}),
        None => json!({"project": null}),
    }
}

pub fn apply_theme(theme: &str) {
    if let Some(root) = web_sys::window().and_then(|w| w.document()).and_then(|d| d.document_element()) {
        if theme == "light" || theme == "dark" {
            let _ = root.set_attribute("data-theme", theme);
        } else {
            let _ = root.remove_attribute("data-theme");
        }
    }
}

fn set_hash(id: Option<&str>) {
    if let Some(w) = web_sys::window()
        && let Ok(h) = w.history() {
            let path = w.location().pathname().unwrap_or_default();
            let url = match id { Some(i) => format!("{path}#{i}"), None => path };
            let _ = h.push_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some(&url));
        }
}

fn set_title() {
    let st = STATE.cloned();
    let busy = atwork(st.as_ref());
    let title = st.as_ref().map(|s| s.get("title").and_then(Value::as_str).unwrap_or("").to_string()).filter(|t| !t.is_empty());
    if let Some(d) = web_sys::window().and_then(|w| w.document()) {
        d.set_title(&format!("{}{}", if busy { "● " } else { "" }, title.map(|t| format!("{t} · Emptyhand")).unwrap_or_else(|| "Emptyhand".into())));
    }
}

pub fn set_state(state: Option<Value>) {
    let old = STATE.cloned();
    if let (Some(st), Some(old)) = (&state, old.as_ref())
        && st.get("models_scope") != old.get("models_scope") {
            *MODELS.write() = Models::default();
        }
    let busy = atwork(state.as_ref());
    if busy && let Some(since) = state.as_ref().and_then(|s| s.get("since")).and_then(Value::as_f64) {
        LOG.write().turn_start = since * 1000.0;
    }
    if !busy {
        LOG.write().turn_start = 0.0;
    }
    *STATE.write() = state;
    set_title();
}

pub async fn load_overview() -> api::Result<Value> {
    let mut path = String::from("/api/state");
    let cwd = CWD.cloned();
    if OVERVIEW.read().is_some() || cwd.is_some() {
        path = with_cwd(&path);
    }
    let data = api::get(&path).await?;
    let new_cwd = data.get("cwd").and_then(Value::as_str).map(String::from);
    let moved = *CWD.read() != new_cwd;
    *CWD.write() = new_cwd;
    apply_theme(&s(&data, "theme"));
    if moved {
        spawn(load_commands());
    }
    if MODELS.read().scope != s(&data, "models_scope") && SESSION.read().is_none() {
        *MODELS.write() = Models::default();
    }
    *OVERVIEW.write() = Some(data.clone());
    set_title();
    Ok(data)
}

pub async fn load_commands() {
    let mut q = with_cwd("/api/commands");
    if let Some(sid) = SESSION.cloned() {
        q.push_str(&format!("{}session={sid}", if q.contains('?') { "&" } else { "?" }));
    }
    let got = api::get(&q).await.ok().and_then(|v| v.get("commands").and_then(Value::as_array).cloned()).unwrap_or_default();
    *COMMANDS.write() = got;
}

pub fn overview_refresh() {
    spawn(async move {
        let _ = load_overview().await;
    });
}

/// Run an async action; what it says went wrong goes to the notice.
pub fn guard(f: impl std::future::Future<Output = api::Result<()>> + 'static) {
    spawn(async move {
        if let Err(e) = f.await {
            notice(e.message);
        }
    });
}

fn stop_listening() -> u64 {
    LOAD.with(|l| *l.borrow_mut() += 1);
    STREAM.with(|s| *s.borrow_mut() = None);
    notice("");
    load()
}

pub fn clear_session() {
    stop_listening();
    *SESSION.write() = None;
    LOG.write().reset();
    *DRAWER.write() = None;
    set_hash(None);
    set_state(None);
    TICKET.with(|t| t.borrow_mut().clear());
    EVENTS_TICKET.with(|t| t.borrow_mut().clear());
    focus_input();
}

pub fn focus_input() {
    spawn(async move {
        api::sleep_ms(0).await;
        if let Some(el) = web_sys::window().and_then(|w| w.document()).and_then(|d| d.get_element_by_id("input"))
            && let Some(h) = wasm_bindgen::JsCast::dyn_ref::<web_sys::HtmlElement>(&el) {
                let _ = h.focus();
            }
    });
}

pub async fn open_session(id: String) -> api::Result<bool> {
    let me = stop_listening();
    let data = api::get(&format!("/api/sessions/{id}")).await?;
    if me != load() {
        return Ok(false);
    }
    TICKET.with(|t| *t.borrow_mut() = s(&data, "asset_ticket"));
    EVENTS_TICKET.with(|t| *t.borrow_mut() = s(&data, "events_ticket"));
    if SESSION.read().as_deref() != Some(&id) {
        *DRAWER.write() = None;
    }
    *SESSION.write() = Some(id.clone());
    set_hash(Some(&id));
    let state = data.get("state").cloned();
    let history: Vec<Value> = data.get("history").and_then(Value::as_array).cloned().unwrap_or_default();
    LOG.write().replay(&history);
    set_state(state.clone());
    let project = state.as_ref().and_then(|st| match st.get("project") {
        Some(Value::Null) => Some(None),
        Some(p) => p.as_str().map(|p| Some(p.to_string())),
        None => st.get("cwd").and_then(Value::as_str).map(|c| Some(c.to_string())),
    });
    if let Some(p) = project
        && *CWD.read() != p {
            *CWD.write() = p;
            let _ = load_overview().await;
        }
    spawn(load_commands());
    focus_input();
    let url = format!("/api/sessions/{id}/events?ticket={}", enc(&EVENTS_TICKET.with(|t| t.borrow().clone())));
    let sid = id.clone();
    let greeted = std::rc::Rc::new(std::cell::Cell::new(false));
    let g2 = std::rc::Rc::clone(&greeted);
    let stream = api::Stream::open(&url, move |ev| {
        EVENTS.with(|e| {
            if let Some(tx) = e.borrow().as_ref() {
                let _ = tx.unbounded_send((me, ev));
            }
        });
    }, move |closed| {
        if g2.get() {
            EVENTS.with(|e| {
                if let Some(tx) = e.borrow().as_ref() {
                    let _ = tx.unbounded_send((me, json!({"type": "_error", "closed": closed, "session": sid})));
                }
            });
        }
    });
    greeted.set(true);
    STREAM.with(|s| *s.borrow_mut() = stream);
    // the stream is listening before anything is sent to the session
    for _ in 0..250 {
        if GREETED.with(std::cell::Cell::get) == me || me != load() {
            break;
        }
        api::sleep_ms(20).await;
    }
    Ok(me == load())
}

/// One event of the open session's stream (from the coroutine `main.rs` runs).
pub fn handle_event(load_id: u64, ev: Value) {
    if load_id != load() {
        return;
    }
    let kind = s(&ev, "type");
    if kind != "_error" && NOTICE.read().starts_with("Connection interrupted") {
        notice("");
    }
    match kind.as_str() {
        "_error" => {
            notice("Connection interrupted — reconnecting…");
            if ev.get("closed").and_then(Value::as_bool).unwrap_or(false) {
                let sid = s(&ev, "session");
                spawn(async move {
                    api::sleep_ms(1000).await;
                    match api::get("/api/ping").await {
                        Ok(_) => {
                            if SESSION.read().as_deref() == Some(&sid) {
                                let _ = open_session(sid).await;
                            }
                        }
                        Err(e) => notice(e.message),
                    }
                });
            }
        }
        "hello" | "idle" => {
            if kind == "hello" {
                GREETED.with(|g| g.set(load_id));
            }
            set_state(ev.get("state").cloned());
            if kind == "idle" {
                overview_refresh();
                if let Some(p) = ev.get("problem").and_then(Value::as_str) {
                    notice(p);
                }
            }
        }
        "queue_changed" | "unqueued" | "flags" => {
            if let Some(st) = ev.get("state") {
                set_state(Some(st.clone()));
            }
        }
        "title" => {
            if let Some(mut st) = STATE.cloned() {
                st["title"] = ev.get("title").cloned().unwrap_or(json!(""));
                set_state(Some(st));
            }
            overview_refresh();
        }
        "deleted" => {
            toast("this session was deleted (moved to Emptyhand's trash folder)", None);
            clear_session();
            overview_refresh();
        }
        "external" => {
            let history: Vec<Value> = ev.get("history").and_then(Value::as_array).cloned().unwrap_or_default();
            LOG.write().replay(&history);
            set_state(ev.get("state").cloned());
            if NOTICE.read().contains("another Emptyhand window or terminal") {
                notice("");
            }
            overview_refresh();
        }
        "stopping" => {
            if let Some(mut st) = STATE.cloned() {
                st["stopping"] = json!(true);
                *STATE.write() = Some(st);
            }
        }
        "shell_start" => notice(format!("Running {} in your shell · Esc stops it", s(&ev, "command").lines().next().unwrap_or("").chars().take(80).collect::<String>())),
        "returned" => {
            let texts: Vec<String> = ev.get("texts").and_then(Value::as_array).map(|a| a.iter().filter_map(|t| t.as_str().map(String::from)).collect()).unwrap_or_default();
            put_in_input(&texts.join("\n\n"));
            notice("Queued messages were not sent; they are back in the input.");
        }
        _ => {
            if kind == "shell" && NOTICE.read().starts_with("Running ") {
                notice("");
            }
            if kind == "user" {
                let queued = ev.get("queued").and_then(Value::as_bool).unwrap_or(false);
                if !queued && let Some(mut st) = STATE.cloned()
                    && !st.get("busy").and_then(Value::as_bool).unwrap_or(false) {
                        st["busy"] = json!(true);
                        st["stopping"] = json!(false);
                        *STATE.write() = Some(st);
                    }
            }
            if kind == "turn_end" {
                if let Some(st) = ev.get("state") {
                    set_state(Some(st.clone()));
                }
                if let Some(back) = ev.get("give_back").and_then(Value::as_array).filter(|a| !a.is_empty()) {
                    let texts: Vec<String> = back.iter().filter_map(|t| t.as_str().map(String::from)).collect();
                    put_in_input(&texts.join("\n\n"));
                }
            }
            if kind == "model_call" {
                overview_refresh();
            }
            LOG.write().apply(&ev);
        }
    }
}

/// Text that comes back to the input goes before what is being typed there, never in its place.
pub fn put_in_input(text: &str) {
    let typed = INPUT.cloned();
    *INPUT.write() = if typed.trim().is_empty() { text.to_string() } else { format!("{text}\n\n{typed}") };
}

/// A new session where the page is; a folder nobody has decided about is asked about first.
async fn create_session() -> api::Result<Option<String>> {
    match api::post("/api/sessions", location_body()).await {
        Ok(made) => Ok(Some(s(&made, "id"))),
        Err(e) if e.code == "needs_trust" => {
            let folder = e.data.get("project").and_then(Value::as_str).unwrap_or("").to_string();
            *DIALOG.write() = Some(Dialog::Trust { folder });
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// The open session, made for what is in the input when there is none.
async fn ensure_session() -> api::Result<bool> {
    if SESSION.read().is_some() {
        return Ok(true);
    }
    let Some(id) = create_session().await? else { return Ok(false) };
    if !open_session(id).await? {
        return Ok(false);
    }
    let chosen = NEXT.cloned();
    *NEXT.write() = json!({});
    for key in ["model", "reasoning_effort"] {
        let want = chosen.get(key).and_then(Value::as_str).unwrap_or("");
        let have = STATE.read().as_ref().map(|st| s(st, key)).unwrap_or_default();
        if !want.is_empty() && want != have {
            let sid = SESSION.cloned().unwrap_or_default();
            if let Ok(r) = api::post(&format!("/api/sessions/{sid}/config"), json!({"key": key, "value": want})).await {
                set_state(r.get("state").cloned());
            }
        }
    }
    Ok(true)
}

/// The folder trusted (or not), then what was being sent goes on.
pub fn answer_trust(trusted: Option<bool>) {
    *DIALOG.write() = None;
    let Some(trusted) = trusted else {
        PENDING.with(|p| p.borrow_mut().take());
        return;
    };
    guard(async move {
        api::post("/api/trust", json!({"cwd": CWD.cloned(), "trusted": trusted})).await?;
        let pending = PENDING.with(|p| p.borrow_mut().take());
        if let Some((text, mode)) = pending {
            *INPUT.write() = text;
            send(mode);
        }
        Ok(())
    });
}

pub const COMMAND_LIST: &[(&str, &str)] = &[
    ("/new", "start a new session in this folder"),
    ("/model", "switch the model"),
    ("/effort", "reasoning effort"),
    ("/diff", "what the files changed since your last message"),
    ("/undo", "put the files back as they were before your last message"),
    ("/rewind", "go back to before one of your messages"),
    ("/context", "look inside the model's context"),
    ("/rename", "give this session a title"),
    ("/export", "save this session as a web page"),
    ("/copy", "copy the model's last reply"),
    ("/pin", "pin this session to the top of its project, or unpin it"),
    ("/archive", "archive this session (search still finds it)"),
    ("/mcp", "MCP servers"),
    ("/skills", "the skills a session here is told about"),
    ("/login", "sign in, or add an API key"),
    ("/settings", "theme, notifications and the rest"),
    ("/help", "keys and commands"),
];

/// A page command: "ran", "unknown", or "message" (sent as it is).
pub fn run_command(text: &str) -> &'static str {
    let name = text.split_whitespace().next().unwrap_or("");
    let sid = SESSION.cloned();
    let st = STATE.cloned();
    let none = || toast("there is no session yet", None);
    match name {
        "/new" => clear_session(),
        "/model" => crate::menus::open_models(),
        "/effort" => crate::menus::open_models(),
        "/diff" => run_act(Act::Changes),
        "/undo" => run_act(Act::Undo),
        "/rewind" => run_act(Act::Rewind),
        "/context" => run_act(Act::Context),
        "/rename" => match (sid, st) { (Some(id), Some(st)) => run_act(Act::Rename(id, s(&st, "title"))), _ => none() },
        "/export" => match sid { Some(id) => run_act(Act::Export(id, "")), None => none() },
        "/copy" => run_act(Act::CopyLast),
        "/pin" => match (sid, st) { (Some(id), Some(st)) => run_act(Act::Flag(id, "pinned", !st.get("pinned").and_then(Value::as_bool).unwrap_or(false))), _ => none() },
        "/archive" => match (sid, st) { (Some(id), Some(st)) => run_act(Act::Flag(id, "archived", !st.get("archived").and_then(Value::as_bool).unwrap_or(false))), _ => none() },
        "/mcp" => run_act(Act::Settings("mcp")),
        "/skills" => run_act(Act::Settings("skills")),
        "/login" => run_act(Act::Settings("account")),
        "/settings" => run_act(Act::Settings("defaults")),
        "/help" => run_act(Act::Help),
        _ => {
            if COMMANDS.read().iter().any(|c| format!("/{}", s(c, "name")) == name.to_lowercase()) || name[1..].contains('/') || name == "/" {
                return "message";
            }
            let near = COMMAND_LIST.iter().map(|(c, _)| c.to_string()).chain(COMMANDS.read().iter().map(|c| format!("/{}", s(c, "name"))))
                .find(|c| c.get(1..3) == name.get(1..3));
            notice(format!("{name} is not a command here{}. Type / to see them; start with a space to send it to the model as it is.",
                           near.map(|n| format!(" ({n}?)")).unwrap_or_default()));
            return "unknown";
        }
    }
    "ran"
}

/// Send what is in the input: to the running turn ("steer", or "queue" for a turn of its own after it).
pub fn send(mode: &'static str) {
    let text = INPUT.read().trim().to_string();
    if text.is_empty() {
        return;
    }
    notice("");
    POPUP.write().items.clear();
    if text.starts_with('!') {
        let share = !text.starts_with("!!");
        let command = text[if share { 1 } else { 2 }..].trim().to_string();
        if command.is_empty() {
            notice("Write a command after ! to run it in your shell (!! keeps its output from the model).");
            return;
        }
        guard(async move {
            if !ensure_session().await? {
                return Ok(());
            }
            *INPUT.write() = String::new();
            let sid = SESSION.cloned().unwrap_or_default();
            if let Err(e) = api::post(&format!("/api/sessions/{sid}/shell"), json!({"command": command, "share": share})).await {
                if INPUT.read().trim().is_empty() {
                    put_in_input(&text);
                }
                return Err(e);
            }
            Ok(())
        });
        return;
    }
    if text.starts_with('/') {
        match run_command(&text) {
            "ran" => {
                *INPUT.write() = String::new();
                return;
            }
            "unknown" => return,
            _ => {}
        }
    }
    let ready = OVERVIEW.read().as_ref().map(|o| o.get("ready").and_then(Value::as_bool).unwrap_or(true)).unwrap_or(true);
    if SESSION.read().is_none() && !ready {
        notice("Connect a model to send this. Your message stays here until you do.");
        run_act(Act::Settings("account"));
        return;
    }
    *INPUT.write() = String::new();
    spawn(async move {
        let result: api::Result<()> = async {
            if !ensure_session().await? {
                PENDING.with(|p| *p.borrow_mut() = Some((text.clone(), mode)));
                return Ok(());
            }
            let sid = SESSION.cloned().unwrap_or_default();
            let r = api::post(&format!("/api/sessions/{sid}/message"), json!({"mode": mode, "text": text, "images": []})).await?;
            if s(&r, "result") != "queued" {
                LOG.write().turn_start = api::now_ms();
                if let Some(mut st) = STATE.cloned() {
                    st["busy"] = json!(true);
                    st["stopping"] = json!(false);
                    *STATE.write() = Some(st);
                }
                overview_refresh();
            }
            Ok(())
        }.await;
        if let Err(e) = result {
            if INPUT.read().trim().is_empty() {
                *INPUT.write() = text.clone();
            }
            notice(e.message);
        }
    });
}

pub fn interrupt() {
    if let Some(sid) = SESSION.cloned() {
        guard(async move {
            api::post(&format!("/api/sessions/{sid}/interrupt"), json!({})).await?;
            Ok(())
        });
    }
}

pub fn copy(text: String, said: &'static str) {
    spawn(async move {
        if api::copy_text(&text).await { toast(said, None) } else { toast("could not reach the clipboard", None) }
    });
}

/// What a menu row, a toast's button or a dialog chose.
pub fn run_act(act: Act) {
    *MENU.write() = None;
    match act {
        Act::Rename(id, title) => {
            *DIALOG.write() = Some(Dialog::Text { title: "Rename".into(), text: "A title for this session.".into(), value: title,
                                                  action: "Rename".into(), then: TextThen::Rename(id) });
        }
        Act::Flag(id, name, on) => guard(async move {
            let data = api::post(&format!("/api/sessions/{id}/flag"), json!({"name": name, "on": on})).await?;
            if SESSION.read().as_deref() == Some(&id) {
                set_state(data.get("state").cloned());
            }
            load_overview().await?;
            let said = if name == "pinned" { if on { "pinned to the top of the list" } else { "unpinned" } }
                       else if on { "archived: out of the list, and found by search" } else { "back in the list" };
            toast(said, (name == "archived" && on).then(|| ("Undo".to_string(), Act::Flag(id.clone(), "archived", false))));
            Ok(())
        }),
        Act::ExportMenu(id) => {
            crate::menus::pop(&format!("session:{id}"), vec![Row::Item("Export as a web page".into(), Act::Export(id.clone(), ""), ""),
                                                              Row::Item("Export as Markdown".into(), Act::Export(id, "md"), "")], "", MenuKind::Rows);
        }
        Act::Export(id, format) => guard(async move {
            let q = if format.is_empty() { String::new() } else { format!("?format={format}") };
            api::save(&format!("/api/sessions/{id}/export{q}"), &format!("emptyhand-{id}.{}", if format.is_empty() { "html" } else { format })).await
        }),
        Act::Delete(id, title) => {
            *DIALOG.write() = Some(Dialog::Confirm {
                title: "Delete this session?".into(),
                text: format!("“{}”\nIt is moved to the trash folder in Emptyhand's home, not erased. The files it changed stay as they are.",
                              if title.is_empty() { id.clone() } else { title }),
                action: "Delete".into(), danger: true, then: Act::Restore(format!("delete:{id}")) });
        }
        Act::Restore(what) => {
            if let Some(id) = what.strip_prefix("delete:") {
                let id = id.to_string();
                guard(async move {
                    api::post(&format!("/api/sessions/{id}/delete"), json!({})).await?;
                    if SESSION.read().as_deref() == Some(&id) {
                        clear_session();
                    }
                    load_overview().await?;
                    toast("moved to the trash", Some(("Undo".into(), Act::Restore(id))));
                    Ok(())
                });
            } else {
                guard(async move {
                    api::post("/api/workbench/restore", json!({"id": what})).await?;
                    load_overview().await?;
                    toast("restored", None);
                    Ok(())
                });
            }
        }
        Act::Open(id) => {
            *NAV.write() = false;
            guard(async move { open_session(id).await.map(|_| ()) });
        }
        Act::NewHere(path) => {
            *CWD.write() = Some(path);
            clear_session();
            overview_refresh();
        }
        Act::CopyText(text, said) => {
            let said: &'static str = match said.as_str() { "path" => "path copied", "wd" => "working directory copied", _ => "copied" };
            copy(text, said);
        }
        Act::RemoveProject(path) => guard(async move {
            api::post("/api/projects", json!({"path": path, "remove": true})).await?;
            load_overview().await?;
            Ok(())
        }),
        Act::Archived(path, name) => guard(async move {
            let q = match &path { None => "/api/archived?no_project=1".to_string(), Some(p) => format!("/api/archived?path={}", enc(p)) };
            let found = api::get(&q).await?;
            let options: Vec<(String, String, Act)> = found.get("hits").and_then(Value::as_array).into_iter().flatten()
                .map(|h| (if s(h, "title").is_empty() { "(no title)".into() } else { s(h, "title") }, crate::side::when(h.get("updated").and_then(Value::as_f64).unwrap_or(0.0)), Act::Open(s(h, "id")))).collect();
            *DIALOG.write() = Some(Dialog::Choose { title: if path.is_none() { "Archived conversations".into() } else { format!("Archived in {name}") },
                                                    text: "Open one, then Unarchive it from its menu to list it again.".into(), options });
            Ok(())
        }),
        Act::Changes | Act::Diff => {
            let Some(sid) = SESSION.cloned() else { toast("there is no session yet", None); return };
            guard(async move {
                let data = api::get(&format!("/api/sessions/{sid}/changes")).await?;
                *DRAWER.write() = Some(Drawer::Changes(data));
                Ok(())
            });
        }
        Act::Context => {
            let Some(sid) = SESSION.cloned() else { toast("there is no session yet", None); return };
            guard(async move {
                let data = api::get(&format!("/api/sessions/{sid}/context")).await?;
                *DRAWER.write() = Some(Drawer::Context(data));
                Ok(())
            });
        }
        Act::Undo => {
            let Some(sid) = SESSION.cloned() else { toast("there is no session yet", None); return };
            guard(async move {
                let data = api::post(&format!("/api/sessions/{sid}/undo"), json!({})).await?;
                set_state(data.get("state").cloned());
                let n = data.get("files").and_then(Value::as_array).map_or(0, Vec::len);
                toast(if n == 0 { "nothing to put back".to_string() } else { format!("{n} file{} put back", if n == 1 { "" } else { "s" }) }, None);
                Ok(())
            });
        }
        Act::Rewind => {
            if SESSION.read().is_none() {
                toast("there is no session yet", None);
                return;
            }
            *DIALOG.write() = Some(Dialog::Rewind);
        }
        Act::Branch(n) => {
            let Some(sid) = SESSION.cloned() else { return };
            guard(async move {
                let made = api::post(&format!("/api/sessions/{sid}/branch"), json!({"n": n})).await?;
                open_session(s(&made, "id")).await?;
                toast("branched into a new chat", None);
                Ok(())
            });
        }
        Act::Settings(page) => {
            *DIALOG.write() = Some(Dialog::Settings(page.to_string()));
            spawn(async move {
                if let Ok(v) = api::get(&with_cwd("/api/settings")).await {
                    *SETTINGS.write() = Some(v);
                }
            });
        }
        Act::Help => *DIALOG.write() = Some(Dialog::Help),
        Act::Model(name) => choose_model(name),
        Act::Effort(e) => set_effort(e),
        Act::CopyLast => {
            let last = LOG.read().entries.iter().rev().find_map(|e| match &e.kind { Kind::Say { raw, .. } => Some(raw.clone()), _ => None });
            match last { Some(t) => copy(t, "reply copied"), None => toast("nothing to copy yet", None) }
        }
        Act::NewSession => clear_session(),
        Act::MoreActions(id) => crate::menus::more_actions(&id),
        Act::Panel(which) => crate::drawer::open(which),
        Act::Terminal => crate::drawer::open("terminal"),
    }
}

pub fn choose_model(picked: String) {
    if SESSION.read().is_none() {
        let mut next = NEXT.cloned();
        next["model"] = json!(picked);
        next["models_scope"] = OVERVIEW.read().as_ref().and_then(|o| o.get("models_scope").cloned()).unwrap_or(Value::Null);
        *NEXT.write() = next;
        toast(format!("model: {picked}, for this new session"), None);
        return;
    }
    let sid = SESSION.cloned().unwrap_or_default();
    guard(async move {
        let r = api::post(&format!("/api/sessions/{sid}/config"), json!({"key": "model", "value": picked})).await?;
        set_state(r.get("state").cloned());
        let busy = STATE.read().as_ref().is_some_and(|s| s.get("busy").and_then(Value::as_bool).unwrap_or(false));
        toast(if busy { format!("model: {picked}, from your next message") } else { format!("model: {picked}") }, None);
        Ok(())
    });
}

pub fn set_effort(effort: String) {
    if SESSION.read().is_none() {
        let mut next = NEXT.cloned();
        next["reasoning_effort"] = json!(effort);
        *NEXT.write() = next;
        return;
    }
    let sid = SESSION.cloned().unwrap_or_default();
    guard(async move {
        let r = api::post(&format!("/api/sessions/{sid}/config"), json!({"key": "reasoning_effort", "value": effort})).await?;
        set_state(r.get("state").cloned());
        Ok(())
    });
}

/// The models the picker offers, fetched as it opens (the server keeps the list too).
pub async fn fetch_models() {
    let path = match SESSION.cloned() {
        Some(sid) => format!("/api/sessions/{sid}/models"),
        None => with_cwd("/api/models"),
    };
    match api::get(&path).await {
        Ok(got) => {
            *MODELS.write() = Models { list: Some(got.get("models").and_then(Value::as_array).map(|a| a.iter().filter_map(|m| m.as_str().map(String::from)).collect()).unwrap_or_default()),
                                       efforts: got.get("efforts").and_then(Value::as_object).cloned().unwrap_or_default(), error: None,
                                       scope: s(&got, "models_scope") };
        }
        Err(e) => MODELS.write().error = Some(e.message),
    }
}

pub fn answer_text(then: TextThen, value: Option<String>) {
    *DIALOG.write() = None;
    let Some(v) = value.filter(|v| !v.trim().is_empty()) else { return };
    match then {
        TextThen::Rename(id) => guard(async move {
            let data = api::post(&format!("/api/sessions/{id}/title"), json!({"title": v})).await?;
            if SESSION.read().as_deref() == Some(&id) {
                set_state(data.get("state").cloned());
            }
            load_overview().await?;
            Ok(())
        }),
        TextThen::Feedback(reference, quote) => {
            let quoted = if quote.is_empty() { String::new() } else { format!("```\n{quote}\n```\n") };
            put_in_input(&format!("Review: {reference}\n{quoted}{v}"));
            focus_input();
            toast("feedback added to draft", None);
        }
        TextThen::AddProject => guard(async move {
            let made = api::post("/api/projects", json!({"path": v})).await?;
            *CWD.write() = made.get("path").and_then(Value::as_str).map(String::from);
            clear_session();
            load_overview().await?;
            Ok(())
        }),
    }
}

/// Undo a "delete" from its toast, or anything else a confirmation asked about.
pub fn confirmed(then: Act) {
    *DIALOG.write() = None;
    run_act(then);
}
