//! The composer: the message, its `/` and `@` suggestions, Enter to send (Ctrl+Enter queues, Esc stops), ↑ and ↓
//! through what was sent, the model chip, and the line under it that says what the keys do now. Upstream's
//! composer half of `app.js`.

use dioxus::prelude::*;
use serde_json::Value;
use wasm_bindgen::JsCast;

use crate::api;
use crate::app::{self, s};
use crate::icons::Icon;
use crate::menus;
use crate::state::*;

thread_local! {
    static BACKLOG: std::cell::RefCell<(i64, String)> = const { std::cell::RefCell::new((-1, String::new())) };
}

fn textarea() -> Option<web_sys::HtmlTextAreaElement> {
    web_sys::window()?.document()?.get_element_by_id("input")?.dyn_into().ok()
}

/// The input grows with what is written in it, up to the stylesheet's limit.
pub fn grow() {
    spawn(async move {
        api::sleep_ms(0).await;
        if let Some(t) = textarea() {
            let st = t.style();
            let _ = st.set_property("height", "auto");
            let _ = st.set_property("height", &format!("{}px", t.scroll_height()));
        }
    });
}

fn caret() -> usize {
    textarea().and_then(|t| t.selection_start().ok().flatten()).map_or(0, |c| c as usize)
}

/// What typing "/" or "@" offers, for the text before the caret.
fn suggest() {
    let text = INPUT.cloned();
    let at = caret().min(text.encode_utf16().count());
    let before: String = String::from_utf16_lossy(&text.encode_utf16().take(at).collect::<Vec<u16>>());
    if before.starts_with('/') && before[1..].chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-') {
        let word = before.to_lowercase();
        let mut items: Vec<(String, String, bool)> = app::COMMAND_LIST.iter().filter(|(c, _)| c.starts_with(&word)).map(|(c, d)| (c.to_string(), d.to_string(), false)).collect();
        for c in COMMANDS.read().iter() {
            let key = format!("/{}", s(c, "name"));
            if key.starts_with(&word) {
                items.push((key, s(c, "description"), true));
            }
        }
        *POPUP.write() = Popup { items, at: 0, kind: "commands" };
        return;
    }
    let mention = before.rsplit_once('@').filter(|(head, tail)| (head.is_empty() || head.ends_with(char::is_whitespace)) && !tail.contains(char::is_whitespace));
    let workdir = STATE.read().as_ref().map(|st| s(st, "cwd")).filter(|c| !c.is_empty()).or_else(|| CWD.cloned());
    if let (Some((_, q)), Some(dir)) = (mention, workdir) {
        let q = q.to_string();
        spawn(async move {
            let got = api::get(&format!("/api/files?cwd={}&q={}", api::enc(&dir), api::enc(&q))).await.ok();
            let files: Vec<String> = got.and_then(|v| v.get("files").and_then(Value::as_array).cloned()).unwrap_or_default().iter()
                .filter_map(|f| f.as_str().map(String::from)).collect();
            *POPUP.write() = Popup { items: files.into_iter().map(|f| (f, String::new(), false)).collect(), at: 0, kind: "files" };
        });
        return;
    }
    POPUP.write().items.clear();
}

fn pick(i: usize) {
    let popup = POPUP.cloned();
    let Some((key, _, message)) = popup.items.get(i).cloned() else { return };
    POPUP.write().items.clear();
    let text = INPUT.cloned();
    let at = caret().min(text.encode_utf16().count());
    let u: Vec<u16> = text.encode_utf16().collect();
    let before = String::from_utf16_lossy(&u[..at]);
    let after = String::from_utf16_lossy(&u[at..]);
    if popup.kind == "commands" {
        if message {
            *INPUT.write() = format!("{key} {}", after.trim_start());
        } else {
            *INPUT.write() = after.trim_start().to_string();
            app::run_command(&key);
        }
    } else if let Some((head, _)) = before.rsplit_once('@') {
        *INPUT.write() = format!("{head}{key} {after}");
    }
    app::focus_input();
    grow();
}

fn history_step(up: bool) -> bool {
    let sent = LOG.read().sent.clone();
    if sent.is_empty() {
        return false;
    }
    BACKLOG.with(|b| {
        let mut b = b.borrow_mut();
        if b.0 < 0 {
            if !up {
                return false;
            }
            b.1 = INPUT.cloned();
        }
        let next = if up { (b.0 + 1).min(sent.len() as i64 - 1) } else { b.0 - 1 };
        b.0 = next;
        *INPUT.write() = if next < 0 { b.1.clone() } else { sent[sent.len() - 1 - next as usize].clone() };
        true
    })
}

fn on_key(e: KeyboardEvent) {
    let popup = !POPUP.read().items.is_empty();
    let key = e.key();
    let m = e.modifiers();
    if popup {
        let n = POPUP.read().items.len();
        match key {
            Key::ArrowDown | Key::ArrowUp => {
                e.prevent_default();
                let at = POPUP.read().at;
                POPUP.write().at = if key == Key::ArrowDown { (at + 1) % n } else { (at + n - 1) % n };
                return;
            }
            Key::Tab | Key::Enter if !m.shift() => {
                e.prevent_default();
                let at = POPUP.read().at;
                pick(at);
                return;
            }
            Key::Escape => {
                e.prevent_default();
                POPUP.write().items.clear();
                return;
            }
            _ => {}
        }
    }
    match key {
        Key::Enter if !m.shift() && !m.alt() => {
            e.prevent_default();
            BACKLOG.with(|b| b.borrow_mut().0 = -1);
            app::send(if m.ctrl() || m.meta() { "queue" } else { "steer" });
            grow();
        }
        Key::Escape => {
            if STATE.read().as_ref().is_some_and(|st| st.get("busy").and_then(Value::as_bool).unwrap_or(false)) || NOTICE.read().starts_with("Running ") {
                e.prevent_default();
                app::interrupt();
            }
        }
        Key::ArrowUp | Key::ArrowDown if !m.shift() => {
            let text = INPUT.cloned();
            let at = caret();
            let on_first = !text[..at.min(text.len())].contains('\n');
            let on_last = !text[at.min(text.len())..].contains('\n');
            if ((key == Key::ArrowUp && on_first) || (key == Key::ArrowDown && on_last)) && history_step(key == Key::ArrowUp) {
                e.prevent_default();
                grow();
            }
        }
        _ => {}
    }
}

#[component]
pub fn Composer() -> Element {
    let state = STATE.cloned();
    let busy = state.as_ref().and_then(|s| s.get("busy")).and_then(Value::as_bool).unwrap_or(false);
    let stopping = busy && state.as_ref().and_then(|s| s.get("stopping")).and_then(Value::as_bool).unwrap_or(false);
    let elsewhere = state.as_ref().and_then(|s| s.get("elsewhere")).and_then(Value::as_bool).unwrap_or(false);
    let steer = state.as_ref().and_then(|s| s.get("steer")).and_then(Value::as_bool).unwrap_or(false);
    let text = INPUT.cloned();
    let typed = !text.trim().is_empty();
    let stop = busy && !typed;
    let mut send_cls = String::from("round");
    if stop { send_cls.push_str(" stop"); }
    if stop && stopping { send_cls.push_str(" stopping"); }
    if !busy && !typed { send_cls.push_str(" empty"); }
    let send_title = if stop { if stopping { "Stopping…" } else { "Stop (Esc)" } } else if busy { "Steer (Enter)" }
                     else if elsewhere { "The model works on this session elsewhere; send once it is done" } else { "Send (Enter)" };
    let hint = if stopping { "Stopping…".to_string() } else if busy {
        if steer { "Enter steers · Ctrl+Enter queues · Esc stops".into() } else { "Enter sends for the next step · Ctrl+Enter queues · Esc stops".into() }
    } else if elsewhere { "Working in another Emptyhand window or terminal: followed here as it goes".into() } else { "Enter sends · Ctrl+Enter queues · Shift+Enter new line".into() };
    let (model, effort) = menus::model_now();
    let from_ready = state.is_some() || OVERVIEW.read().as_ref().is_some_and(|o| o.get("ready").and_then(Value::as_bool).unwrap_or(false));
    let offered = menus::efforts_for(&model);
    let account = state.as_ref().map(|st| s(st, "account")).unwrap_or_default();
    let chip_title = [model.clone(), "Model and reasoning effort".to_string(), account].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join("\n");
    let popup = POPUP.cloned();
    let notice_text = NOTICE.cloned();
    let waiting: Vec<Value> = state.as_ref().and_then(|st| st.get("queued_messages")).and_then(Value::as_array).cloned().unwrap_or_default();
    let composer_cls = if busy || elsewhere { "busy" } else { "" };
    rsx! {
        div { id: "dock",
            button { id: "latest", class: "chip", r#type: "button", hidden: true, onclick: move |_| menus::to_bottom(), "Back to latest ↓" }
            section { id: "outbox", "aria-label": "Waiting messages", hidden: waiting.is_empty(),
                for w in waiting.iter() {
                    div { class: "waiting",
                        span { class: "waiting-label", if s(w, "mode") == "queue" { "Queued" } else { "Waiting for the next step" } }
                        span { class: "waiting-text", {s(w, "text")} }
                        button { class: "icon", r#type: "button", title: "Take it back", "aria-label": "Take it back",
                            onclick: { let (t, q) = (s(w, "text"), s(w, "id")); move |_| {
                                let (t, q) = (t.clone(), q.clone());
                                if let Some(sid) = SESSION.cloned() {
                                    app::guard(async move {
                                        let r = api::post(&format!("/api/sessions/{sid}/unqueue"), serde_json::json!({"text": t, "queue_id": q})).await?;
                                        app::set_state(r.get("state").cloned());
                                        app::put_in_input(&t);
                                        Ok(())
                                    });
                                }
                            } },
                            Icon { name: "close" }
                        }
                    }
                }
            }
            div { id: "notice", hidden: notice_text.is_empty(),
                span { "{notice_text}" }
                button { class: "icon close", r#type: "button", "aria-label": "Dismiss", onclick: move |_| { notice(""); app::focus_input(); }, "✕" }
            }
            div { id: "popup", class: "menu", role: "listbox", "aria-label": "Suggestions", hidden: popup.items.is_empty(),
                for (i, (k, d, _)) in popup.items.iter().enumerate() {
                    button { class: if i == popup.at { "on" } else { "" }, r#type: "button", role: "option", "aria-selected": if i == popup.at { "true" } else { "false" },
                        onmousedown: move |e| { e.prevent_default(); pick(i); },
                        span { class: "k", "{k}" } span { class: "d", "{d}" }
                    }
                }
            }
            form { id: "composer", class: "{composer_cls}", autocomplete: "off", onsubmit: move |e| { e.prevent_default(); if stop { app::interrupt() } else { app::send("steer") } },
                div { id: "thumbs", hidden: true }
                div { id: "input-wrap",
                    textarea { id: "input", rows: "1", placeholder: "Ask anything, or describe a task", "aria-label": "Message to the model", autofocus: true,
                        value: "{text}",
                        oninput: move |e| { *INPUT.write() = e.value(); grow(); suggest(); },
                        onkeydown: on_key,
                        onblur: move |_| POPUP.write().items.clear(),
                    }
                    div { id: "next-question", role: "note", "aria-label": "Suggested next message", hidden: true,
                        span { id: "next-question-text" } kbd { "aria-hidden": "true", "Tab" }
                    }
                }
                div { class: "bar",
                    button { id: "attach", class: "icon", r#type: "button", title: "Add images or files (or paste, or drop them here)", "aria-label": "Attach images or files",
                        Icon { name: "plus" }
                    }
                    crate::drawer::BranchChip {}
                    span { class: "grow" }
                    button { id: "model", class: "chip", r#type: "button", title: "{chip_title}", hidden: !from_ready || model.is_empty(),
                        onclick: move |_| menus::open_models(),
                        span { class: "name", {menus::label_of(&model)} }
                        if !effort.is_empty() && !offered.is_empty() { span { class: "effort", {menus::effort_name(&effort, &offered)} } }
                        Icon { name: "down" }
                    }
                    button { id: "send", class: "{send_cls}", r#type: "submit", title: "{send_title}", "aria-label": if stop { "Stop" } else { "Send" },
                        disabled: stop && stopping,
                        if stop { Icon { name: "stop" } } else { Icon { name: "send" } }
                    }
                }
            }
            div { id: "hint", span { "{hint}" } }
        }
    }
}
