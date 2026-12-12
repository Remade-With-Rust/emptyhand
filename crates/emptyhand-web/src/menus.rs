//! Menus that grow out of what was clicked (`.pop`), the model picker, and the dialogs: confirm, a line of text, a
//! choice, the folder's trust, rewind, help. Upstream's `popMenu`, `pickModelAndEffort`, `openDialog` and friends.

use std::cell::Cell;

use dioxus::prelude::*;
use serde_json::{Value, json};
use wasm_bindgen::JsCast;

use crate::api;
use crate::app::{self, s};
use crate::icons::Icon;
use crate::md;
use crate::state::*;

thread_local! {
    static STUCK: Cell<bool> = const { Cell::new(true) };
    static LAST_TOP: Cell<f64> = const { Cell::new(0.0) };
    static SEQ: Cell<u64> = const { Cell::new(0) };
}

fn element(id: &str) -> Option<web_sys::Element> {
    web_sys::window()?.document()?.get_element_by_id(id)
}

/// Follow the newest lines until the person scrolls up; back at the bottom, follow again.
pub fn follow_scroll() {
    let Some(log) = element("log") else { return };
    let top = log.scroll_top() as f64;
    let from_bottom = (log.scroll_height() - log.scroll_top() - log.client_height()) as f64;
    if top < LAST_TOP.with(Cell::get) - 1.0 {
        STUCK.with(|s| s.set(from_bottom < 8.0));
    } else if from_bottom < 24.0 {
        STUCK.with(|s| s.set(true));
    }
    LAST_TOP.with(|l| l.set(top));
}

pub fn scroll_log() {
    if !STUCK.with(Cell::get) {
        return;
    }
    spawn(async move {
        api::sleep_ms(0).await;
        if let Some(log) = element("log") {
            log.set_scroll_top(log.scroll_height());
            LAST_TOP.with(|l| l.set(log.scroll_top() as f64));
        }
    });
}

pub fn scroll_terminal() {
    spawn(async move {
        api::sleep_ms(0).await;
        if let Some(t) = element("terminal-screen") {
            t.set_scroll_top(t.scroll_height());
        }
    });
}

pub fn to_bottom() {
    STUCK.with(|s| s.set(true));
    scroll_log();
}

/// A menu next to the element `anchor` names (an id), opening on the side with room.
pub fn pop(anchor: &str, rows: Vec<Row>, cls: &'static str, kind: MenuKind) {
    let same = MENU.read().as_ref().is_some_and(|m| m.anchor == anchor && m.kind == kind);
    if same {
        *MENU.write() = None;
        return;
    }
    let (left, top, below) = place(anchor, if kind == MenuKind::Models { 320.0 } else { 220.0 }, rows.len());
    let seq = SEQ.with(|s| { s.set(s.get() + 1); s.get() });
    *MENU.write() = Some(Menu { anchor: anchor.to_string(), rows, cls, kind, left, top, below, seq });
}

fn place(anchor: &str, width: f64, rows: usize) -> (f64, f64, bool) {
    let w = web_sys::window();
    let (iw, ih) = w.as_ref().map(|w| (w.inner_width().ok().and_then(|v| v.as_f64()).unwrap_or(1280.0), w.inner_height().ok().and_then(|v| v.as_f64()).unwrap_or(800.0)))
        .unwrap_or((1280.0, 800.0));
    let Some(el) = element(anchor) else { return (iw / 2.0 - width / 2.0, ih / 3.0, true) };
    let r = el.get_bounding_client_rect();
    let height = (rows as f64 * 34.0 + 16.0).min(ih - 16.0);
    let left = (r.right() - width).max(8.0).min(iw - width - 8.0);
    let below = r.bottom() + 6.0 + height < ih;
    let top = if below { r.bottom() + 6.0 } else { (r.top() - height - 6.0).max(8.0) };
    (left, top, below)
}

/// Put the open menu where upstream's `popMenu` puts it, by its measured size: under its control when there is room,
/// else over it, its right edge at the control's, inside the window.
fn place_open(models: bool) {
    spawn(async move {
        api::sleep_ms(0).await;
        let Some(doc) = web_sys::window().and_then(|w| w.document()) else { return };
        let Some(pop) = doc.query_selector(".pop").ok().flatten().and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok()) else { return };
        let anchor = MENU.read().as_ref().map(|m| m.anchor.clone()).unwrap_or_default();
        let Some(a) = element(&anchor) else { return };
        let w = web_sys::window().expect("window");
        let iw = w.inner_width().ok().and_then(|v| v.as_f64()).unwrap_or(1280.0);
        let ih = w.inner_height().ok().and_then(|v| v.as_f64()).unwrap_or(800.0);
        let r = a.get_bounding_client_rect();
        if models
            && let Some(list) = pop.query_selector(".model-list").ok().flatten().and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok()) {
                let room = r.top().max(ih - r.bottom()) - 16.0;
                let fixed = (pop.offset_height() - list.offset_height()) as f64;
                let _ = list.style().set_property("max-height", &format!("{}px", (room - fixed).clamp(120.0, 340.0)));
            }
        let (pw, ph) = (pop.offset_width() as f64, pop.offset_height() as f64);
        let left = (r.right() - pw).max(8.0).min(iw - pw - 8.0);
        let below = r.bottom() + 6.0 + ph < ih;
        let top = if below { r.bottom() + 6.0 } else { (r.top() - ph - 6.0).max(8.0) };
        let st = pop.style();
        let _ = st.set_property("left", &format!("{left}px"));
        let _ = st.set_property("top", &format!("{top}px"));
        let x = (r.left() + r.width() / 2.0 - left).clamp(0.0, pw);
        let _ = st.set_property("transform-origin", &format!("{}px {}", x.round(), if below { "top" } else { "bottom" }));
    });
}

pub fn more_actions(id: &str) {
    let st = STATE.cloned().unwrap_or(json!({}));
    let mut rows = Vec::new();
    let used = match (st.get("context_tokens").and_then(Value::as_i64), st.get("context_window").and_then(Value::as_i64)) {
        (Some(t), Some(w)) if w > 0 => format!("{} of {} tokens in context", tokens(t), tokens(w)),
        _ => String::new(),
    };
    let line = [used, s(&st, "cost")].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" · ");
    if !line.is_empty() {
        rows.push(Row::Head(line));
    }
    rows.push(Row::Item("Undo those changes".into(), Act::Undo, ""));
    rows.push(Row::Item("Go back to an earlier message".into(), Act::Rewind, ""));
    rows.push(Row::Item("Look inside the model's context".into(), Act::Context, ""));
    rows.push(Row::Item("Copy the last reply".into(), Act::CopyLast, ""));
    rows.push(Row::Rule);
    rows.push(Row::Item("Copy working directory".into(), Act::CopyText(s(&st, "cwd"), "wd".into()), ""));
    rows.push(Row::Rule);
    rows.push(Row::Item("Export as a web page".into(), Act::Export(id.to_string(), ""), ""));
    rows.push(Row::Item("Export as Markdown".into(), Act::Export(id.to_string(), "md"), ""));
    *MENU.write() = None;
    pop("more", rows, "", MenuKind::Rows);
}

pub fn tokens(n: i64) -> String {
    let f = n as f64;
    if f >= 1e6 { format!("{:.1}M", f / 1e6) } else if f >= 1000.0 { if f >= 1e5 { format!("{:.0}K", f / 1000.0) } else { format!("{:.1}K", f / 1000.0) } } else { n.to_string() }
}

pub fn open_models() {
    spawn(app::fetch_models());
    pop("model", Vec::new(), "models", MenuKind::Models);
}

pub fn pick_project() {
    let projects: Vec<Value> = OVERVIEW.read().as_ref().and_then(|o| o.get("projects")).and_then(Value::as_array).cloned().unwrap_or_default();
    let mut rows: Vec<Row> = vec![Row::Head("Work in".into())];
    rows.push(Row::Item("No project: just a conversation".into(), Act::NewHere(String::new()), ""));
    for p in projects.iter().filter(|p| !p.get("missing").and_then(Value::as_bool).unwrap_or(false)) {
        rows.push(Row::Item(s(p, "name"), Act::NewHere(s(p, "path")), ""));
    }
    rows.push(Row::Rule);
    rows.push(Row::Item("Add a project…".into(), Act::Settings("__add_project"), ""));
    pop("where", rows, "projects-menu", MenuKind::Project);
}

pub fn quick() {
    *FILTER.write() = String::new();
    let mut rows = vec![Row::Head("Go to".into())];
    let ov = OVERVIEW.cloned();
    for group in ov.iter().flat_map(|o| o.get("projects").and_then(Value::as_array).cloned().unwrap_or_default().into_iter()
        .chain(o.get("no_project").cloned())) {
        for r in group.get("sessions").and_then(Value::as_array).cloned().unwrap_or_default().iter().take(8) {
            let title = if s(r, "title").is_empty() { "(no title)".to_string() } else { s(r, "title") };
            rows.push(Row::Item(format!("{title} · {}", s(r, "project")), Act::Open(s(r, "id")), ""));
        }
    }
    rows.push(Row::Rule);
    rows.push(Row::Item("New conversation".into(), Act::NewSession, ""));
    rows.push(Row::Item("Settings".into(), Act::Settings("defaults"), ""));
    rows.push(Row::Item("Keys and commands".into(), Act::Help, ""));
    pop("quick", rows, "palette", MenuKind::Rows);
}

pub fn activity() {
    let ov = OVERVIEW.cloned();
    let mut rows = vec![Row::Head("Activity".into())];
    let mut any = false;
    for group in ov.iter().flat_map(|o| o.get("projects").and_then(Value::as_array).cloned().unwrap_or_default().into_iter().chain(o.get("no_project").cloned())) {
        for r in group.get("sessions").and_then(Value::as_array).cloned().unwrap_or_default() {
            if r.get("busy").and_then(Value::as_bool).unwrap_or(false) {
                any = true;
                rows.push(Row::Item(format!("● {} · working", s(&r, "title")), Act::Open(s(&r, "id")), ""));
            }
        }
    }
    if !any {
        rows.push(Row::Head("Nothing is working, and nothing finished unread.".into()));
    }
    pop("inbox", rows, "activity", MenuKind::Rows);
}

pub fn rewind_to(n: i64) {
    let text = LOG.read().entries.iter().find_map(|e| match &e.kind { Kind::You { n: Some(m), text, .. } if *m == n => Some(text.clone()), _ => None }).unwrap_or_default();
    *DIALOG.write() = Some(Dialog::RewindTo { n, text, files: None, off: String::new(), revert: true });
    let Some(sid) = SESSION.cloned() else { return };
    spawn(async move {
        let got = api::get(&format!("/api/sessions/{sid}/rewind-preview?n={n}")).await;
        let mut d = DIALOG.write();
        if let Some(Dialog::RewindTo { files, off, revert, .. }) = d.as_mut() {
            match got {
                Ok(v) => {
                    let list = v.get("files").and_then(Value::as_array).cloned().unwrap_or_default();
                    *off = s(&v, "off");
                    if list.is_empty() {
                        *revert = false;
                    }
                    *files = Some(list);
                }
                Err(e) => *off = e.message,
            }
        }
    });
}

fn do_rewind(n: i64, what: &'static str, force: bool) {
    *DIALOG.write() = None;
    let Some(sid) = SESSION.cloned() else { return };
    app::guard(async move {
        let done = api::post(&format!("/api/sessions/{sid}/rewind"), json!({"n": n, "what": what, "force": force})).await?;
        let history: Vec<Value> = done.get("history").and_then(Value::as_array).cloned().unwrap_or_default();
        LOG.write().replay(&history);
        app::set_state(done.get("state").cloned());
        let text = s(&done, "text");
        if !text.is_empty() {
            app::put_in_input(&text);
        }
        let files = done.get("files").and_then(Value::as_i64).unwrap_or(0);
        toast(if files > 0 { format!("back to before that message · {files} file{} put back", if files == 1 { "" } else { "s" }) } else { "back to before that message".into() }, None);
        app::focus_input();
        Ok(())
    });
}

pub fn try_again(n: i64, asked: String) {
    let Some(sid) = SESSION.cloned() else { return };
    app::guard(async move {
        let done = api::post(&format!("/api/sessions/{sid}/rewind"), json!({"n": n, "what": "conversation"})).await?;
        let history: Vec<Value> = done.get("history").and_then(Value::as_array).cloned().unwrap_or_default();
        LOG.write().replay(&history);
        app::set_state(done.get("state").cloned());
        *INPUT.write() = asked;
        app::send("steer");
        Ok(())
    });
}

fn model_label(id: &str) -> String {
    let name = id.rsplit('/').next().unwrap_or(id);
    if name.len() > 1 && name.starts_with('o') && name[1..2].chars().all(|c| c.is_ascii_digit()) {
        return name.to_string();
    }
    let lower = name.to_lowercase();
    let families = ["claude", "gpt", "gemini", "deepseek", "qwen", "kimi", "grok", "llama", "mistral", "glm"];
    let start = families.iter().filter_map(|f| lower.find(f)).min().unwrap_or(0);
    let mut name = name[start..].to_string();
    for suffix in ["-latest", "-preview"] {
        if name.to_lowercase().ends_with(suffix) {
            name.truncate(name.len() - suffix.len());
        }
    }
    let words: Vec<&str> = name.split('-').filter(|w| !w.is_empty()).collect();
    let mut out: Vec<String> = Vec::new();
    for w in words {
        let digit = w.len() <= 2 && w.chars().all(|c| c.is_ascii_digit());
        let prev_digit = out.last().is_some_and(|p| p.chars().last().is_some_and(|c| c.is_ascii_digit()) && !p.eq_ignore_ascii_case("gpt"));
        if digit && prev_digit {
            if let Some(p) = out.last_mut() {
                p.push('.');
                p.push_str(w);
            }
        } else {
            out.push(w.to_string());
        }
    }
    let label: Vec<String> = out.iter().enumerate().map(|(i, w)| {
        let l = w.to_lowercase();
        if i == 0 && let Some(b) = [("gpt", "GPT"), ("glm", "GLM"), ("deepseek", "DeepSeek"), ("qwen", "Qwen")].iter().find(|(k, _)| *k == l) {
            return b.1.to_string();
        }
        if i > 0 && out[i - 1].eq_ignore_ascii_case("gpt") && w.starts_with(|c: char| c.is_ascii_digit()) {
            return w.clone();
        }
        let mut c = w.chars();
        c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
    }).collect();
    let joined = label.join(" ");
    let joined = if let Some(rest) = joined.strip_prefix("GPT ") && rest.starts_with(|c: char| c.is_ascii_digit()) { format!("GPT-{rest}") } else { joined };
    if joined.is_empty() { id.to_string() } else { joined }
}

pub fn label_of(id: &str) -> String {
    model_label(id)
}

pub fn effort_name(effort: &str, offered: &[String]) -> String {
    match effort {
        "none" => "Off".into(),
        "high" if offered.len() == 2 && offered[0] == "none" => "On".into(),
        "xhigh" => "Extra high".into(),
        e => {
            let mut c = e.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        }
    }
}

pub fn efforts_for(model: &str) -> Vec<String> {
    let as_list = |v: Option<&Value>| v.and_then(Value::as_array).map(|a| a.iter().filter_map(|e| e.as_str().map(String::from)).collect::<Vec<_>>());
    let st = STATE.cloned();
    if let Some(st) = &st {
        let now = st.get("pending").and_then(|p| p.get("model")).and_then(Value::as_str).map(String::from).unwrap_or_else(|| s(st, "model"));
        if model == now && let Some(e) = as_list(st.get("efforts")) {
            return e;
        }
    }
    let known = MODELS.read().efforts.get(model).cloned();
    if let Some(e) = as_list(known.as_ref()) {
        return e;
    }
    let ov = OVERVIEW.cloned();
    if st.is_none() && ov.as_ref().is_some_and(|o| s(o, "model") == model)
        && let Some(e) = as_list(ov.as_ref().and_then(|o| o.get("efforts"))) {
            return e;
        }
    as_list(ov.as_ref().and_then(|o| o.get("default_efforts"))).unwrap_or_else(|| ["low", "medium", "high", "xhigh", "max"].iter().map(|s| s.to_string()).collect())
}

pub fn model_now() -> (String, String) {
    match STATE.cloned() {
        Some(st) => {
            let p = st.get("pending").cloned().unwrap_or(json!({}));
            (p.get("model").and_then(Value::as_str).map(String::from).unwrap_or_else(|| s(&st, "model")),
             p.get("reasoning_effort").and_then(Value::as_str).map(String::from).unwrap_or_else(|| s(&st, "reasoning_effort")))
        }
        None => {
            let next = NEXT.cloned();
            let ov = OVERVIEW.cloned().unwrap_or(json!({}));
            (next.get("model").and_then(Value::as_str).map(String::from).unwrap_or_else(|| s(&ov, "model")),
             next.get("reasoning_effort").and_then(Value::as_str).map(String::from).unwrap_or_else(|| s(&ov, "reasoning_effort")))
        }
    }
}

#[component]
fn ModelPicker(menu: Menu) -> Element {
    let mut query = use_signal(String::new);
    let seq = menu.seq;
    let listed = MODELS.read().list.as_ref().map_or(0, Vec::len);
    use_effect(use_reactive!(|seq, listed| { let _ = (seq, listed); place_open(true); }));
    let models = MODELS.cloned();
    let (now, effort) = model_now();
    let q = query.read().trim().to_lowercase();
    let typed = query.read().trim().to_string();
    let mut available: Vec<String> = models.list.clone().unwrap_or_default();
    if models.list.as_ref().is_some_and(Vec::is_empty) && !now.is_empty() {
        available.push(now.clone());
    }
    let shown: Vec<(String, bool)> = {
        let mut v: Vec<(String, bool)> = available.iter().filter(|n| format!("{} {}", n, model_label(n)).to_lowercase().contains(&q)).map(|n| (n.clone(), true)).collect();
        if !typed.is_empty() && v.is_empty() {
            v.push((typed.clone(), false));
        }
        v
    };
    let offered = efforts_for(&now);
    let style = format!("left:{}px;top:{}px", menu.left, menu.top);
    rsx! {
        div { key: "{menu.seq}", class: "pop models", role: "dialog", "aria-label": "Model and reasoning effort", style: "{style}",
            input { r#type: "search", placeholder: "Search models", "aria-label": "Search models", autocomplete: "off", autofocus: true,
                oninput: move |e| query.set(e.value()),
                onkeydown: move |e: KeyboardEvent| {
                    if e.key() == Key::Escape { *MENU.write() = None; app::focus_input(); }
                    if e.key() == Key::Enter { if let Some((n, _)) = shown_first(&query.read(), &available_clone()) { app::run_act(Act::Model(n)); app::focus_input(); } }
                }
            }
            div { class: "model-list", id: "model-list", role: "listbox", "aria-label": "Models",
                if models.list.is_none() {
                    p { class: "empty", {models.error.clone().unwrap_or_else(|| "Loading models…".into())} }
                }
                if !shown.is_empty() { h3 { class: "model-heading", "All models" } }
                for (name, listed) in shown.iter().cloned() {
                    button { class: if name == now { "current" } else { "" }, r#type: "button", role: "option", title: "{name}", tabindex: "-1",
                        onclick: { let n = name.clone(); move |_| { app::run_act(Act::Model(n.clone())); app::focus_input(); } },
                        if listed { span { class: "name", {model_label(&name)} } } else { span { class: "name", "Use “{name}”" } }
                        if name == now { Icon { name: "check" } }
                    }
                }
                if models.list.as_ref().is_some_and(Vec::is_empty) && typed.is_empty() {
                    p { class: "empty", "This service does not list its models. Type a model's name to use it." }
                }
            }
            div { class: "efforts",
                span { class: "sub", "Reasoning effort" }
                div { class: "seg", role: "group", "aria-label": "Reasoning effort",
                    if offered.is_empty() { span { class: "sub", "Set by the model" } }
                    for e in offered.iter().cloned() {
                        button { class: if e == effort { "on" } else { "" }, r#type: "button", "aria-pressed": if e == effort { "true" } else { "false" },
                            onclick: { let e2 = e.clone(); move |_| { *MENU.write() = None; app::run_act(Act::Effort(e2.clone())); app::focus_input(); } },
                            {effort_name(&e, &offered)}
                        }
                    }
                }
            }
        }
    }
}

fn available_clone() -> Vec<String> {
    MODELS.read().list.clone().unwrap_or_default()
}

fn shown_first(query: &str, available: &[String]) -> Option<(String, bool)> {
    let q = query.trim().to_lowercase();
    available.iter().find(|n| format!("{} {}", n, model_label(n)).to_lowercase().contains(&q)).map(|n| (n.clone(), true))
        .or_else(|| (!query.trim().is_empty()).then(|| (query.trim().to_string(), false)))
}

#[component]
pub fn Menus() -> Element {
    let Some(menu) = MENU.cloned() else { return rsx! {} };
    if menu.kind == MenuKind::Models {
        return rsx! { ModelPicker { menu: menu.clone() } };
    }
    let style = format!("left:{}px;top:{}px", menu.left, menu.top);
    let cls = format!("pop {}", menu.cls).trim().to_string();
    let seq = menu.seq;
    use_effect(use_reactive!(|seq| { let _ = seq; place_open(false); }));
    rsx! {
        div { key: "{menu.seq}", class: "{cls}", role: "menu", tabindex: "-1", style: "{style}",
            onkeydown: move |e: KeyboardEvent| if e.key() == Key::Escape { *MENU.write() = None; app::focus_input(); },
            for row in menu.rows.iter().cloned() {
                match row {
                    Row::Rule => rsx! { hr {} },
                    Row::Head(t) => rsx! { div { class: "sub", "{t}" } },
                    Row::Item(label, act, cls) => rsx! {
                        button { class: "{cls}", r#type: "button", role: "menuitem",
                            onclick: move |_| {
                                if act == Act::Settings("__add_project") {
                                    *MENU.write() = None;
                                    *DIALOG.write() = Some(Dialog::Text { title: "Add a project".into(), text: "The folder to work in, as a path on this machine.".into(),
                                                                          value: String::new(), action: "Add".into(), then: TextThen::AddProject });
                                } else if let Act::NewHere(p) = &act {
                                    *MENU.write() = None;
                                    *CWD.write() = if p.is_empty() { None } else { Some(p.clone()) };
                                    app::clear_session();
                                    app::overview_refresh();
                                } else {
                                    app::run_act(act.clone());
                                }
                            },
                            "{label}"
                        }
                    },
                }
            }
        }
    }
}

/// Close an open menu on a press outside it (the page's one listener, from `main.rs`).
pub fn press_outside(target: &web_sys::Element) {
    if MENU.read().is_none() {
        return;
    }
    if target.closest(".pop").ok().flatten().is_some() {
        return;
    }
    let anchor = MENU.read().as_ref().map(|m| m.anchor.clone()).unwrap_or_default();
    if let Some(a) = element(&anchor)
        && (a.contains(Some(target.unchecked_ref())) || a == *target) {
            return;
        }
    *MENU.write() = None;
}

#[component]
fn TextDialog(title: String, text: String, value: String, action: String, then: TextThen) -> Element {
    let mut v = use_signal(|| value.clone());
    let then2 = then.clone();
    rsx! {
        form { onsubmit: move |e| { e.prevent_default(); app::answer_text(then.clone(), Some(v.read().trim().to_string())); },
            h2 { "{title}" } p { "{text}" }
            input { r#type: "text", value: "{v}", autocomplete: "off", spellcheck: "false", autofocus: true, oninput: move |e| v.set(e.value()) }
            div { class: "row",
                button { class: "btn", r#type: "button", onclick: move |_| app::answer_text(then2.clone(), None), "Cancel" }
                button { class: "btn ink", r#type: "submit", "{action}" }
            }
        }
    }
}

#[component]
pub fn Dialogs() -> Element {
    let Some(d) = DIALOG.cloned() else { return rsx! {} };
    use_effect(move || {
        let _ = DIALOG.read().is_some();
        if let Some(el) = element("dialog").and_then(|e| e.dyn_into::<web_sys::HtmlDialogElement>().ok())
            && !el.open() {
                let _ = el.show_modal();
            }
    });
    let close = move |_| *DIALOG.write() = None;
    let cls = match &d {
        Dialog::Settings(_) => "settings",
        Dialog::RewindTo { .. } => "rewind-dialog",
        Dialog::Help => "help",
        _ => "",
    };
    let body = match d.clone() {
        Dialog::Confirm { title, text, action, danger, then } => rsx! {
            h2 { "{title}" } p { "{text}" }
            div { class: "row",
                button { class: "btn", onclick: close, "Cancel" }
                button { class: if danger { "btn danger" } else { "btn ink" }, onclick: move |_| app::confirmed(then.clone()), "{action}" }
            }
        },
        Dialog::Text { title, text, value, action, then } => rsx! { TextDialog { title, text, value, action, then } },
        Dialog::Choose { title, text, options } => rsx! {
            h2 { "{title}" }
            if !text.is_empty() { p { "{text}" } }
            div { class: "choices",
                for (label, detail, act) in options.into_iter() {
                    button { r#type: "button", onclick: move |_| { *DIALOG.write() = None; app::run_act(act.clone()); },
                        "{label}" if !detail.is_empty() { small { "{detail}" } }
                    }
                }
            }
        },
        Dialog::Trust { folder } => rsx! {
            h2 { "Do you trust the files in this folder?" }
            div {
                div { class: "trust-folder", title: "{folder}", Icon { name: "folder" } span { {app::short(&folder)} } }
                p { "Either way, commands run with your permissions: Emptyhand has no sandbox. Use a container for code you do not trust." }
            }
            div { class: "choices",
                button { r#type: "button", onclick: move |_| app::answer_trust(Some(true)), "Yes, I trust this folder" small { "Its AGENTS.md and project skills are loaded" } }
                button { r#type: "button", onclick: move |_| app::answer_trust(Some(false)), "No" small { "Its AGENTS.md and project skills are left out" } }
            }
        },
        Dialog::RewindTo { n, text, files, off, revert } => {
            let loading = files.is_none() && off.is_empty();
            let list = files.clone().unwrap_or_default();
            let conflicts = list.iter().filter(|f| f.get("conflict").and_then(Value::as_bool).unwrap_or(false)).count();
            let disabled = list.is_empty() || !off.is_empty();
            let status = if loading { "Loading changes…".to_string() } else if !off.is_empty() { off.clone() }
                else if conflicts > 0 { format!("{conflicts} file{} also changed after the agent edited {}, in the same places. Reverting replaces those changes; you can put them back afterwards.",
                                                if conflicts == 1 { "" } else { "s" }, if conflicts > 1 { "them" } else { "it" }) }
                else if list.is_empty() { "No file changes to revert.".into() } else { String::new() };
            let anyway = conflicts > 0 && revert && !disabled;
            let _ = text;
            rsx! {
                form { onsubmit: move |e| { e.prevent_default(); do_rewind(n, if revert && !disabled { "both" } else { "conversation" }, anyway); },
                    div { class: "rewind-header",
                        h2 { id: "rewind-title", "Confirm Undo" }
                        button { class: "icon rewind-close", r#type: "button", "aria-label": "Close", onclick: close, Icon { name: "close" } }
                    }
                    p { "The conversation will go back to before this message." }
                    label { class: "rewind-option",
                        input { r#type: "checkbox", name: "revert-files", checked: revert && !disabled, disabled: disabled,
                            onchange: move |e| { if let Some(Dialog::RewindTo { revert, .. }) = DIALOG.write().as_mut() { *revert = e.checked(); } } }
                        span { "Revert file changes" }
                    }
                    div { class: if revert { "rewind-files" } else { "rewind-files not-restoring" },
                        for f in list.iter() {
                            div { class: "rewind-file",
                                span { class: "rewind-file-icon", "aria-hidden": "true", dangerous_inner_html: "{md::file_icon(&s(f, \"path\"))}" }
                                span { class: "file-name", title: "{s(f, \"path\")}", {s(f, "path")} }
                                if f.get("conflict").and_then(Value::as_bool).unwrap_or(false) { span { class: "rewind-conflict", "Overwrites your changes" } }
                                else if f.get("kept").and_then(Value::as_bool).unwrap_or(false) { span { class: "rewind-kept", "Keeps your changes" } }
                                if s(f, "status") == "A" { span { class: "removed", "Delete" } }
                                else if s(f, "status") == "D" { span { class: "added", "Restore" } }
                                else { span { class: "added", "+{f.get(\"added\").and_then(Value::as_i64).unwrap_or(0)}" } span { class: "removed", "−{f.get(\"deleted\").and_then(Value::as_i64).unwrap_or(0)}" } }
                            }
                        }
                    }
                    p { class: "rewind-status", role: "status", hidden: status.is_empty(), "{status}" }
                    div { class: "row",
                        button { class: "btn", r#type: "button", onclick: close, "Cancel" }
                        button { class: if anyway { "btn rewind-confirm danger" } else { "btn rewind-confirm" }, r#type: "submit", disabled: loading && revert,
                            if anyway { "Revert anyway" } else { "Confirm" } kbd { "aria-hidden": "true", "↵" }
                        }
                    }
                }
            }
        }
        Dialog::Rewind => {
            let asked: Vec<(i64, String)> = LOG.read().entries.iter().filter_map(|e| match &e.kind { Kind::You { n: Some(n), text, queued: false, .. } => Some((*n, text.clone())), _ => None }).collect();
            rsx! {
                h2 { "Go back to before a message" }
                div { class: "choices",
                    for (n, text) in asked.into_iter().rev() {
                        button { r#type: "button", onclick: move |_| rewind_to(n), {text.lines().next().unwrap_or("").chars().take(120).collect::<String>()} }
                    }
                }
            }
        }
        Dialog::Help => rsx! {
            h2 { "Keys and commands" }
            div { class: "help-grid",
                for (k, d) in [("Enter", "send"), ("Shift+Enter", "new line"), ("Ctrl+Enter", "queue for after the running turn"), ("Esc", "stop the model"),
                               ("↑ ↓", "what you sent"), ("Ctrl+K", "search"), ("Ctrl+N", "new conversation"), ("Ctrl+B", "sidebar"), ("Ctrl+F", "find in the conversation"),
                               ("!command", "run in your shell, shared with the model"), ("!!command", "run in your shell, not shared")] {
                    kbd { "{k}" } span { "{d}" }
                }
                for (c, d) in app::COMMAND_LIST.iter() { kbd { "{c}" } span { "{d}" } }
            }
            div { class: "row", button { class: "btn ink", onclick: close, "Done" } }
        },
        Dialog::Settings(page) => rsx! { crate::settings::Settings { page } },
    };
    rsx! {
        dialog { id: "dialog", class: "{cls}", tabindex: "-1",
            oncancel: move |e| { e.prevent_default(); *DIALOG.write() = None; },
            {body}
        }
    }
}
