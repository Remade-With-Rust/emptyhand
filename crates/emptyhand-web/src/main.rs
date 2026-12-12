//! Emptyhand's page, for the browser (`emptyhand web`) and the desktop app: a port of Freehand's `web/` to Dioxus. The
//! markup keeps upstream's ids and classes, so its stylesheets (MIT, in `public/`) draw it as upstream's page is drawn.

mod api;
mod app;
mod composer;
mod drawer;
mod icons;
mod log;
mod md;
mod menus;
mod re;
mod settings;
mod side;
mod state;
mod welcome;

use dioxus::prelude::*;
use dioxus::web::WebEventExt;
use futures_util::StreamExt;
use serde_json::Value;
use wasm_bindgen::JsCast;

use icons::Icon;
use state::*;

fn main() {
    // a release build aborts on a panic: what it said goes to the console first, for a report
    std::panic::set_hook(Box::new(|info| web_sys::console::error_1(&format!("emptyhand: {info}").into())));
    api::init_token();
    dioxus::launch(App);
}

/// The sidebar lies over the page (a narrow window) rather than beside it.
pub fn side_over() -> bool {
    let w = web_sys::window().and_then(|w| w.inner_width().ok()).and_then(|v| v.as_f64()).unwrap_or(1280.0);
    w <= 1000.0 || (DRAWER.read().is_some() && w <= 1320.0)
}

fn toggle_side() {
    if side_over() {
        let v = *NAV.read();
        *NAV.write() = !v;
    } else {
        let v = *NOSIDE.read();
        *NOSIDE.write() = !v;
        if let Some(s) = api::storage() {
            let _ = s.set_item("noside", if v { "false" } else { "true" });
        }
    }
}

fn global_key(e: KeyboardEvent) {
    let m = e.modifiers();
    let ctrl = m.ctrl() || m.meta();
    match e.key() {
        Key::Character(c) if ctrl && !m.alt() => match c.to_lowercase().as_str() {
            "k" => {
                e.prevent_default();
                menus::quick();
            }
            "b" => {
                e.prevent_default();
                toggle_side();
            }
            "n" if !m.shift() => {
                e.prevent_default();
                app::clear_session();
            }
            "o" if m.shift() => {
                e.prevent_default();
                app::clear_session();
            }
            "f" => {
                if SESSION.read().is_some() {
                    e.prevent_default();
                    let v = FIND.read().is_some();
                    *FIND.write() = if v { None } else { Some(String::new()) };
                }
            }
            _ => {}
        },
        Key::Escape => {
            if MENU.read().is_some() {
                *MENU.write() = None;
                app::focus_input();
            } else if FIND.read().is_some() {
                *FIND.write() = None;
            } else if *NAV.read() {
                *NAV.write() = false;
            }
        }
        _ => {}
    }
}

/// A first line as a title, as the server makes one: ended at a word, with an ellipsis.
fn clip_title(text: &str) -> String {
    let line = text.trim().lines().next().unwrap_or("").to_string();
    if line.chars().count() <= 80 {
        return line;
    }
    let cut: String = line.chars().take(79).collect();
    let cut = match cut.rfind(' ') { Some(sp) if cut[..sp].chars().count() > 40 => cut[..sp].to_string(), _ => cut };
    format!("{}…", cut.trim_end_matches([' ', ',', '.', ';', ':', '!', '?', '-']))
}

#[component]
fn Header() -> Element {
    let state = STATE.cloned();
    // a session not named yet goes by its first message, ended at a word, until the server's name comes
    let first = LOG.read().entries.iter().find_map(|e| match &e.kind { Kind::You { text, queued: false, .. } => Some(clip_title(text)), _ => None });
    let title = state.as_ref().map(|st| app::s(st, "title")).filter(|t| !t.is_empty())
        .or(if state.is_some() { first } else { None }).unwrap_or_else(|| "New conversation".into());
    let crumb = state.as_ref().map(|st| match st.get("project") {
        Some(Value::Null) => "No project".to_string(),
        Some(p) => app::base_name(p.as_str().unwrap_or("")),
        None => app::base_name(&app::s(st, "cwd")),
    }).unwrap_or_default();
    let cwd = state.as_ref().map(|st| app::s(st, "cwd")).unwrap_or_default();
    let archived = state.as_ref().and_then(|st| st.get("archived")).and_then(Value::as_bool).unwrap_or(false);
    let open = DRAWER.read().is_some();
    let noside = *NOSIDE.read() && !side_over();
    let has_place = SESSION.read().is_some() || CWD.read().is_some();
    let sid = SESSION.cloned();
    let panel_title = if open { "Hide the side panel (Ctrl+Alt+B)" } else { "Show the side panel: changes, files, Git, preview (Ctrl+Alt+B)" };
    rsx! {
        header { id: "head",
            button { id: "menu", class: "icon", r#type: "button", "aria-label": if noside { "Show the sidebar" } else { "Sessions" },
                title: if noside { "Show the sidebar (Ctrl+B)" } else { "Sessions" }, onclick: move |_| toggle_side(), Icon { name: "menu" } }
            div { class: "head-context",
                span { id: "crumb", title: "{cwd}", "{crumb}" }
                h1 { id: "title", class: if archived { "archived" } else { "" }, title: "Rename (Enter or F2)", tabindex: "0",
                    onclick: { let sid = sid.clone(); let t = title.clone(); move |_| if let Some(id) = sid.clone() { app::run_act(Act::Rename(id, t.clone())) } },
                    "{title}" }
            }
            div { class: "head-tools",
                button { id: "more", class: "icon", r#type: "button", title: "Session menu", "aria-label": "Session menu", "aria-haspopup": "menu", disabled: state.is_none(),
                    onclick: move |_| {
                        if let (Some(id), Some(st)) = (SESSION.cloned(), STATE.cloned()) {
                            let mut rows = vec![Row::Item("Rename".into(), Act::Rename(id.clone(), app::s(&st, "title")), "")];
                            let pinned = st.get("pinned").and_then(Value::as_bool).unwrap_or(false);
                            let archived = st.get("archived").and_then(Value::as_bool).unwrap_or(false);
                            if !archived { rows.push(Row::Item(if pinned { "Unpin".into() } else { "Pin to the top".into() }, Act::Flag(id.clone(), "pinned", !pinned), "")); }
                            rows.push(Row::Item(if archived { "Unarchive".into() } else { "Archive".into() }, Act::Flag(id.clone(), "archived", !archived), ""));
                            rows.push(Row::Item("More actions…".into(), Act::MoreActions(id.clone()), ""));
                            rows.push(Row::Rule);
                            rows.push(Row::Item("Delete".into(), Act::Delete(id.clone(), app::s(&st, "title")), "danger"));
                            menus::pop("more", rows, "", MenuKind::Rows);
                        }
                    },
                    Icon { name: "moreVertical" }
                }
                button { id: "workspace-menu", class: "icon workspace-menu", r#type: "button", title: "Workspace overview", "aria-label": "Workspace overview",
                    "aria-haspopup": "menu", "data-menu": "workspace", disabled: !has_place,
                    onclick: move |_| {
                        let mut rows = vec![Row::Item("Files".into(), Act::Panel("files"), "")];
                        if SESSION.read().is_some() { rows.push(Row::Item("Changes".into(), Act::Panel("changes"), "")); }
                        rows.push(Row::Item("Terminal".into(), Act::Terminal, ""));
                        if SESSION.read().is_some() { rows.push(Row::Rule); rows.push(Row::Item("Open the Git panel".into(), Act::Panel("git"), "")); }
                        menus::pop("workspace-menu", rows, "workspace-overview", MenuKind::Rows);
                    },
                    Icon { name: "overview" }
                }
                button { class: "icon panel-toggle", r#type: "button", title: "{panel_title}", "aria-label": "{panel_title}", "aria-pressed": if open { "true" } else { "false" },
                    onclick: move |_| { if DRAWER.read().is_some() { *DRAWER.write() = None } else if SESSION.read().is_some() { drawer::open("changes") } else { drawer::open("files") } },
                    Icon { name: "panel" }
                }
            }
        }
    }
}

#[component]
fn FindBar() -> Element {
    let Some(q) = FIND.cloned() else { return rsx! {} };
    let count = if q.is_empty() { String::new() } else {
        let n: usize = LOG.read().entries.iter().map(|e| match &e.kind {
            Kind::Say { raw, .. } => raw.to_lowercase().matches(&q.to_lowercase()).count(),
            Kind::You { text, .. } => text.to_lowercase().matches(&q.to_lowercase()).count(),
            _ => 0,
        }).sum();
        format!("{n} found")
    };
    rsx! {
        div { id: "findbar", role: "search",
            input { id: "findtext", r#type: "search", placeholder: "Find in this conversation", "aria-label": "Find in this conversation", autocomplete: "off",
                spellcheck: "false", autofocus: true, value: "{q}", oninput: move |e| *FIND.write() = Some(e.value()) }
            span { id: "findcount", "{count}" }
            button { id: "findprev", class: "icon", r#type: "button", "aria-label": "Previous match", "↑" }
            button { id: "findnext", class: "icon", r#type: "button", "aria-label": "Next match", "↓" }
            button { id: "findclose", class: "icon", r#type: "button", "aria-label": "Close", onclick: move |_| *FIND.write() = None, "✕" }
        }
    }
}

#[component]
fn Toasts() -> Element {
    let toasts = TOASTS.cloned();
    rsx! {
        div { id: "toasts", "aria-live": "polite",
            for t in toasts.into_iter() {
                div { key: "{t.id}", class: "toast",
                    span { class: "toast-message", "{t.text}" }
                    if let Some((label, act)) = t.action.clone() {
                        button { r#type: "button", onclick: move |_| { TOASTS.write().retain(|x| x.id != t.id); app::run_act(act.clone()); }, "{label}" }
                    }
                }
            }
        }
    }
}

#[component]
fn App() -> Element {
    let events = use_coroutine(|mut rx: UnboundedReceiver<(u64, Value)>| async move {
        while let Some((load, ev)) = rx.next().await {
            app::handle_event(load, ev);
        }
    });
    use_hook(|| app::set_events(events.tx()));
    use_future(move || async move {
        *NOSIDE.write() = api::storage().and_then(|s| s.get_item("noside").ok().flatten()).is_some_and(|v| v == "true");
        if let Err(e) = app::load_overview().await {
            notice(e.message);
        }
        let hash = web_sys::window().and_then(|w| w.location().hash().ok()).unwrap_or_default();
        let id = hash.trim_start_matches('#').to_string();
        if !id.is_empty()
            && let Err(e) = app::open_session(id).await {
                notice(e.message);
            }
        app::focus_input();
    });
    use_future(move || async move {
        loop {
            api::sleep_ms(1000).await;
            let n = *TICK.read();
            *TICK.write() = n + 1;
        }
    });
    use_future(move || async move {
        loop {
            api::sleep_ms(5000).await;
            let _ = app::load_overview().await;
        }
    });
    let mut cls = String::new();
    if *NOSIDE.read() { cls.push_str(" noside"); }
    if *NAV.read() { cls.push_str(" nav"); }
    if DRAWER.read().is_some() { cls.push_str(" drawer"); }
    let cls = cls.trim().to_string();
    rsx! {
        div { id: "app", class: "{cls}", onkeydown: global_key,
            onmousedown: move |e: MouseEvent| {
                if let Some(t) = e.as_web_event().target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) {
                    menus::press_outside(&t);
                }
            },
            side::Side {}
            main {
                Header {}
                FindBar {}
                log::Conversation {}
                div { id: "announce", class: "sr", role: "status", "aria-live": "polite" }
                composer::Composer {}
            }
            div { id: "scrim", onclick: move |_| { if *NAV.read() { *NAV.write() = false } else { *DRAWER.write() = None } } }
            drawer::Side {}
            menus::Menus {}
        }
        menus::Dialogs {}
        Toasts {}
        input { id: "file", r#type: "file", multiple: true, hidden: true }
    }
}
