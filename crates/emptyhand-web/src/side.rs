//! The sidebar: the brand, New conversation, Search and Activity, then the pinned sessions, the conversations outside
//! a project and the projects with their sessions, and Settings at its foot. Upstream's `drawSessionLists`.

use dioxus::prelude::*;
use serde_json::Value;

use crate::app::{self, s, short};
use crate::icons::Icon;
use crate::state::*;

pub const SHOWN: usize = 6;

/// How long ago, as the sidebar says it: now, 5m, 3h, 2d, then a date.
pub fn when(ts: f64) -> String {
    let secs = (crate::api::now_ms() / 1000.0 - ts).max(0.0);
    if secs < 90.0 {
        "now".into()
    } else if secs < 3600.0 {
        format!("{}m", (secs / 60.0).round())
    } else if secs < 86400.0 {
        format!("{}h", (secs / 3600.0).round())
    } else if secs < 7.0 * 86400.0 {
        format!("{}d", (secs / 86400.0).round())
    } else {
        let d = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(ts * 1000.0));
        let opts = js_sys::Object::new();
        let _ = js_sys::Reflect::set(&opts, &"month".into(), &"short".into());
        let _ = js_sys::Reflect::set(&opts, &"day".into(), &"numeric".into());
        d.to_locale_date_string("default", &opts).as_string().unwrap_or_default()
    }
}

fn session_menu(id: &str, title: &str, row: &Value) -> Vec<Row> {
    let pinned = row.get("pinned").and_then(Value::as_bool).unwrap_or(false);
    let archived = row.get("archived").and_then(Value::as_bool).unwrap_or(false);
    let mut rows = vec![Row::Item("Rename".into(), Act::Rename(id.into(), title.into()), "")];
    if !archived {
        rows.push(Row::Item(if pinned { "Unpin".into() } else { "Pin to the top".into() }, Act::Flag(id.into(), "pinned", !pinned), ""));
    }
    rows.push(Row::Item(if archived { "Unarchive".into() } else { "Archive".into() }, Act::Flag(id.into(), "archived", !archived), ""));
    rows.push(Row::Item("Export…".into(), Act::ExportMenu(id.into()), ""));
    rows.push(Row::Rule);
    rows.push(Row::Item("Delete".into(), Act::Delete(id.into(), title.into()), "danger"));
    rows
}

pub fn menu_of_session(id: &str, title: &str, row: &Value, anchor: &str) {
    crate::menus::pop(anchor, session_menu(id, title, row), "", MenuKind::Rows);
}

#[component]
fn SessionRow(row: Value, meta: String) -> Element {
    let id = s(&row, "id");
    let title = s(&row, "title");
    let current = SESSION.read().as_deref() == Some(id.as_str());
    let busy = row.get("busy").and_then(Value::as_bool).unwrap_or(false);
    let pinned = row.get("pinned").and_then(Value::as_bool).unwrap_or(false);
    let archived = row.get("archived").and_then(Value::as_bool).unwrap_or(false);
    let mut cls = String::from("row");
    if current { cls.push_str(" current"); }
    if busy { cls.push_str(" busy"); }
    if pinned { cls.push_str(" pinned"); }
    let shown = if title.is_empty() { "(no title)".to_string() } else { title.clone() };
    let meta = if archived { format!("archived · {meta}") } else { meta };
    let menu_key = format!("session:{id}");
    let (id1, id2, t2, r2, key2) = (id.clone(), id.clone(), title.clone(), row.clone(), menu_key.clone());
    let (id3, t3, r3, key3) = (id.clone(), title.clone(), row.clone(), menu_key.clone());
    let delay = format!("animation-delay: -{}s", (crate::api::now_ms() % 5200.0) / 1000.0);
    rsx! {
        div { class: "{cls}", role: "button", tabindex: "0", title: "{title}", "aria-current": if current { "page" } else { "false" },
            onclick: move |_| app::run_act(Act::Open(id1.clone())),
            oncontextmenu: move |e| { e.prevent_default(); menu_of_session(&id3, &t3, &r3, &key3); },
            onkeydown: move |e: KeyboardEvent| if e.key() == Key::Enter { app::run_act(Act::Open(id2.clone())) },
            if busy { span { class: "dot working", style: "{delay}", title: "working", role: "img", "aria-label": "working" } }
            span { class: "name", if pinned { Icon { name: "pin" } } "{shown}" }
            span { class: "meta", "{meta}" }
            button { class: "icon x", r#type: "button", "aria-label": "Menu of {shown}", "data-menu": "{menu_key}", id: "{menu_key}",
                onclick: move |e| { e.stop_propagation(); menu_of_session(&id, &t2, &r2, &key2); },
                Icon { name: "more" }
            }
        }
    }
}

#[component]
fn Sessions(group: Value) -> Element {
    let sessions: Vec<Value> = group.get("sessions").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut ordered = sessions.clone();
    ordered.sort_by_key(|r| (!r.get("busy").and_then(Value::as_bool).unwrap_or(false), !r.get("pinned").and_then(Value::as_bool).unwrap_or(false)));
    let current = SESSION.cloned();
    let at = ordered.iter().position(|r| current.as_deref() == Some(s(r, "id").as_str())).map_or(0, |i| i + 1);
    let count = SHOWN.max(at);
    let total = group.get("count").and_then(Value::as_u64).unwrap_or(sessions.len() as u64) as usize;
    let none_text = if group.get("path").is_none_or(Value::is_null) { "conversations" } else { "sessions" };
    let archived = group.get("archived").and_then(Value::as_u64).unwrap_or(0);
    rsx! {
        for r in ordered.iter().take(count) {
            SessionRow { key: "{s(r, \"id\")}", row: r.clone(), meta: when(r.get("updated").and_then(Value::as_f64).unwrap_or(0.0)) }
        }
        if sessions.is_empty() {
            div { class: "none", if archived > 0 { "Only archived {none_text}" } else { "No {none_text} yet" } }
        }
        if total > count.min(ordered.len()) && ordered.len() > count {
            button { class: "all", r#type: "button", "Show {total - count} more" }
        }
    }
}

#[component]
fn Project(p: Value) -> Element {
    let path = s(&p, "path");
    let name = s(&p, "name");
    let open = !FOLDED.read().contains(&path);
    let here = CWD.read().as_deref() == Some(path.as_str());
    let missing = p.get("missing").and_then(Value::as_bool).unwrap_or(false);
    let cls = format!("proj{}{}", if open { " open" } else { "" }, if here { " here" } else { "" });
    let (path1, path2, path3, path4) = (path.clone(), path.clone(), path.clone(), path.clone());
    let archived = p.get("archived").and_then(Value::as_u64).unwrap_or(0);
    let name2 = name.clone();
    let menu_key = format!("project:{path}");
    let menu_key2 = menu_key.clone();
    let title = format!("{}{}", short(&path), if missing { " (this folder is gone)" } else { "" });
    let working = p.get("sessions").and_then(Value::as_array).map_or(0, |a| a.iter().filter(|r| r.get("busy").and_then(Value::as_bool).unwrap_or(false)).count());
    let fold = move |_| {
        let mut f = FOLDED.write();
        if !f.remove(&path1) {
            f.insert(path1.clone());
        }
    };
    rsx! {
        section { class: "{cls}",
            div { class: "proj-head", role: "button", tabindex: "0", title: "{title}", onclick: fold,
                Icon { name: if open { "folderOpen" } else { "folder" }, class: "fold-mark" }
                span { class: "name", "{name}" }
                if !open && working > 0 { span { class: "dot working", title: "{working} working", role: "img" } }
                span { class: "tools",
                    button { class: "icon", r#type: "button", title: "Project menu", "aria-label": "Project menu", "data-menu": "{menu_key}", id: "{menu_key}",
                        onclick: move |e| {
                            e.stop_propagation();
                            let mut rows = Vec::new();
                            if !missing { rows.push(Row::Item("New conversation here".into(), Act::NewHere(path2.clone()), "")); }
                            rows.push(Row::Item("Copy its path".into(), Act::CopyText(path2.clone(), "path".into()), ""));
                            if archived > 0 { rows.push(Row::Item(format!("Archived sessions ({archived})…"), Act::Archived(Some(path2.clone()), name2.clone()), "")); }
                            rows.push(Row::Rule);
                            rows.push(Row::Item("Remove from the sidebar".into(), Act::RemoveProject(path2.clone()), ""));
                            crate::menus::pop(&menu_key2, rows, "", MenuKind::Rows);
                        },
                        Icon { name: "more" }
                    }
                    if !missing {
                        button { class: "icon", r#type: "button", title: "New conversation in {name}", "aria-label": "New conversation in {name}",
                            onclick: move |e| { e.stop_propagation(); app::run_act(Act::NewHere(path3.clone())); },
                            Icon { name: "plus" }
                        }
                    }
                }
            }
            if open { Sessions { group: p.clone() } }
        }
        {let _ = &path4; rsx!{}}
    }
}

#[component]
pub fn Side() -> Element {
    let ov = OVERVIEW.cloned();
    let filter = FILTER.cloned();
    let q = filter.trim().to_lowercase();
    let pinned: Vec<Value> = ov.as_ref().and_then(|o| o.get("pinned")).and_then(Value::as_array).cloned().unwrap_or_default();
    let loose = ov.as_ref().and_then(|o| o.get("no_project")).cloned();
    let none = loose.as_ref().is_none_or(|l| l.get("sessions").and_then(Value::as_array).is_none_or(Vec::is_empty) && l.get("archived").and_then(Value::as_u64).unwrap_or(0) == 0);
    let projects: Vec<Value> = ov.as_ref().and_then(|o| o.get("projects")).and_then(Value::as_array).cloned().unwrap_or_default();
    let busy_count = projects.iter().chain(loose.iter()).flat_map(|p| p.get("sessions").and_then(Value::as_array).cloned().unwrap_or_default())
        .filter(|r| r.get("busy").and_then(Value::as_bool).unwrap_or(false)).count();
    let new_current = SESSION.read().is_none();
    let hits: Vec<Value> = if q.is_empty() { Vec::new() } else {
        projects.iter().chain(loose.iter()).flat_map(|p| p.get("sessions").and_then(Value::as_array).cloned().unwrap_or_default())
            .filter(|r| s(r, "title").to_lowercase().contains(&q) || s(r, "project").to_lowercase().contains(&q)).collect()
    };
    let searching = !q.is_empty();
    rsx! {
        aside { id: "side", "aria-label": "Sessions",
            div { class: "drag" }
            div { class: "brand",
                span { class: "logo",
                    img { class: "on-light", src: "logo-on-light.svg", alt: "Emptyhand" }
                    img { class: "on-dark", src: "logo-on-dark.svg", alt: "Emptyhand" }
                }
                span { class: "brand-tools",
                    button { id: "hide-side", class: "icon", r#type: "button", "aria-label": "Hide the sidebar", title: "Hide the sidebar (Ctrl+B)",
                        onclick: move |_| { if crate::side_over() { *NAV.write() = false; } else { let v = *NOSIDE.read(); *NOSIDE.write() = !v; } },
                        Icon { name: "side" }
                    }
                }
            }
            nav { class: "primary-nav", "aria-label": "Navigation",
                button { id: "new", class: "new", r#type: "button", "aria-current": if new_current { "page" } else { "false" },
                    onclick: move |_| { *NAV.write() = false; app::clear_session(); },
                    Icon { name: "plus" } span { "New conversation" } kbd { "data-key": "N", "Ctrl+N" }
                }
                button { id: "quick", class: "nav-action", r#type: "button", title: "Sessions, projects and actions (Ctrl+K)", "aria-label": "Quick switcher",
                    onclick: move |_| crate::menus::quick(),
                    Icon { name: "search" } span { "Search" } kbd { "Ctrl+K" }
                }
                button { id: "inbox", class: if busy_count > 0 { "nav-action live" } else { "nav-action quiet-nav" }, r#type: "button",
                    title: "Activity: running, failed and unread conversations", "aria-label": "Activity",
                    onclick: move |_| crate::menus::activity(),
                    crate::icons::ActivityGlyph { live: busy_count > 0 } span { "Activity" }
                    span { class: "badge", hidden: busy_count == 0, if busy_count > 0 { "{busy_count}" } }
                }
            }
            label { class: "find", hidden: !searching,
                span { class: "sr", "Search sessions" }
                input { id: "find", r#type: "search", placeholder: "Search sessions", autocomplete: "off", spellcheck: "false", value: "{filter}",
                    oninput: move |e| *FILTER.write() = e.value() }
            }
            nav { id: "sessions", "aria-label": "Sessions",
                section { id: "pinned", "aria-labelledby": "pinned-heading", hidden: searching || pinned.is_empty(),
                    div { class: "side-head", h2 { id: "pinned-heading", "Pinned" } }
                    div { id: "pinned-list",
                        for r in pinned.iter() { SessionRow { key: "p{s(r, \"id\")}", row: r.clone(), meta: s(r, "project") } }
                    }
                }
                section { id: "conversations", "aria-labelledby": "conversations-heading", hidden: searching || none,
                    div { class: "side-head", h2 { id: "conversations-heading", "Conversations" }
                        span { class: "side-tools",
                            button { id: "new-conversation", class: "icon", r#type: "button", title: "New conversation without a project", "aria-label": "New conversation",
                                onclick: move |_| { *CWD.write() = None; app::clear_session(); app::overview_refresh(); },
                                Icon { name: "plus" }
                            }
                        }
                    }
                    div { id: "conversation-list", if let Some(l) = loose.clone() { if !none { Sessions { group: l } } } }
                }
                section { id: "projects", "aria-labelledby": "projects-heading", hidden: searching,
                    div { class: "side-head", h2 { id: "projects-heading", "Projects" }
                        span { class: "side-tools",
                            button { id: "add-project", class: "icon", r#type: "button", title: "Add a project: a folder to work in", "aria-label": "Add a project",
                                onclick: move |_| *DIALOG.write() = Some(Dialog::Text { title: "Add a project".into(), text: "The folder to work in, as a path on this machine.".into(),
                                                                                        value: String::new(), action: "Add".into(), then: TextThen::AddProject }),
                                Icon { name: "plus" }
                            }
                        }
                    }
                    div { id: "project-list",
                        for p in projects.iter() { Project { key: "{s(p, \"path\")}", p: p.clone() } }
                        if projects.is_empty() { div { class: "none", "No projects yet" } }
                    }
                }
                div { id: "session-search", hidden: !searching,
                    for r in hits.iter() { SessionRow { key: "h{s(r, \"id\")}", row: r.clone(), meta: s(r, "project") } }
                    if searching && hits.is_empty() { div { class: "empty", "No session matches." } }
                }
            }
            footer { class: "side-foot",
                button { id: "settings", class: "quiet", r#type: "button", onclick: move |_| app::run_act(Act::Settings("defaults")),
                    Icon { name: "gear" } span { "Settings" }
                }
                span { id: "service-wrap", hidden: ov.as_ref().is_none_or(|o| s(o, "service").is_empty()),
                    button { id: "service", class: "quiet", r#type: "button", title: "The service this conversation uses",
                        onclick: move |_| app::run_act(Act::Settings("account")),
                        span { class: "name", {STATE.read().as_ref().map(|st| s(st, "service")).filter(|x| !x.is_empty()).or_else(|| ov.as_ref().map(|o| s(o, "service"))).unwrap_or_default()} }
                    }
                }
                span { id: "about" }
            }
        }
    }
}
