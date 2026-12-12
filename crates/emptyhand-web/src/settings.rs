//! Settings: one window of pages, as upstream's `openSettings` lays them out (a caption and the sections on the left,
//! the page's title, what it is for, and its cards on the right).

use dioxus::prelude::*;
use serde_json::{Value, json};

use crate::api;
use crate::app::{self, s, short};
use crate::icons::Icon;
use crate::state::*;

const PAGES: &[(&str, &str, &str)] = &[
    ("defaults", "General", "How conversations behave, and when Emptyhand asks for your attention."),
    ("appearance", "Appearance", "Theme, type and spacing. The theme follows you to every window."),
    ("shortcuts", "Shortcuts", "Keys for what you do most."),
    ("account", "Models", "The model new conversations use, and how Emptyhand reaches it. Open conversations keep theirs."),
    ("context", "Context", "What happens when a long conversation outgrows the model's context window."),
    ("mcp", "MCP servers", "Tools from MCP servers. The model reaches them from bash with emptyhand mcp."),
    ("skills", "Skills", "Instructions you keep for particular kinds of task, read by the model when one matches."),
    ("usage", "Usage", "What your conversations cost, estimated from the tokens they used."),
    ("workspaces", "Workspaces", "Folders Emptyhand made so a conversation could work apart from your checkout."),
    ("trash", "Trash", "Deleted conversations, with their history, until you delete them for good."),
    ("about", "About", ""),
];

fn group(id: &str) -> Option<&'static str> {
    match id {
        "mcp" => Some("Tools"),
        "usage" => Some("Data"),
        "about" => Some("Emptyhand"),
        _ => None,
    }
}

fn set_value(key: &'static str, value: Value) {
    app::guard(async move {
        let data = api::post("/api/settings", json!({"key": key, "value": value})).await?;
        if key == "web_theme" {
            app::apply_theme(&s(&data["values"], "web_theme"));
        }
        *SETTINGS.write() = Some(data);
        let _ = app::load_overview().await;
        Ok(())
    });
}

fn card(title: &str, detail: &str, control: Element) -> Element {
    rsx! { div { class: "card", div { class: "what", b { "{title}" } if !detail.is_empty() { span { "{detail}" } } } {control} } }
}

/// An on/off choice, drawn as the system draws one.
#[component]
fn Switch(on: bool, label: String, onchange: EventHandler<bool>) -> Element {
    rsx! {
        button { class: "switch", r#type: "button", role: "switch", "aria-checked": if on { "true" } else { "false" }, "aria-label": "{label}",
            onclick: move |_| onchange.call(!on) }
    }
}

#[component]
fn General(values: Value) -> Element {
    let mut scope = use_signal(|| if SESSION.read().is_some() { "current" } else { "defaults" });
    let state = STATE.cloned();
    let current = *scope.read() == "current" && state.is_some();
    let progress = if current {
        let st = state.clone().unwrap_or(json!({}));
        st.get("pending").and_then(|p| p.get("progress_updates")).or_else(|| st.get("progress_updates")).and_then(Value::as_bool).unwrap_or(true)
    } else {
        values.get("progress_updates").and_then(Value::as_bool).unwrap_or(true)
    };
    let editor = crate::api::storage().and_then(|s| s.get_item("emptyhand.editor").ok().flatten()).unwrap_or_else(|| "code".into());
    let notify = values.get("notify").and_then(Value::as_str) == Some("system");
    rsx! {
        h3 { "Conversation" }
        div { class: "card progress-setting",
            div { class: "what", b { "Progress updates" } span { "Brief updates before tools, at key findings and when work goes quiet. On by default." } }
            Switch { on: progress, label: "Progress updates", onchange: move |on: bool| {
                if current {
                    if let Some(sid) = SESSION.cloned() {
                        app::guard(async move {
                            let r = api::post(&format!("/api/sessions/{sid}/config"), json!({"key": "progress_updates", "value": on})).await?;
                            let busy = r.get("state").and_then(|s| s.get("busy")).and_then(Value::as_bool).unwrap_or(false);
                            app::set_state(r.get("state").cloned());
                            toast(if busy { "Applies after the current turn" } else { "Progress updates saved" }, None);
                            Ok(())
                        });
                    }
                } else {
                    set_value("progress_updates", json!(on));
                }
            } }
        }
        if state.is_some() {
            div { class: "card progress-scope",
                div { class: "what", b { "Apply progress updates to" } }
                select { "aria-label": "Apply progress updates to", value: "{scope}",
                    onchange: move |e| scope.set(if e.value() == "current" { "current" } else { "defaults" }),
                    option { value: "current", "This conversation and new ones" }
                    option { value: "defaults", "New conversations" }
                }
            }
        }
        div { class: "card",
            div { class: "what", b { "Open files in" } span { "The editor that Open in editor uses" } }
            select { "aria-label": "Open files in", value: "{editor}",
                onchange: move |e| { if let Some(s) = crate::api::storage() { let _ = s.set_item("emptyhand.editor", &e.value()); } },
                option { value: "code", "VS Code" } option { value: "cursor", "Cursor" } option { value: "windsurf", "Windsurf" } option { value: "zed", "Zed" }
            }
        }
        h3 { "Notifications" }
        div { class: "card",
            div { class: "what", b { "When a reply is ready" } span { "A notification, while you are in another window or conversation" } }
            Switch { on: notify, label: "Notify when a reply is ready", onchange: move |on: bool| set_value("notify", if on { json!("system") } else { Value::Null }) }
        }
    }
}

#[component]
fn Seg(options: Vec<(String, String)>, current: String, key_name: &'static str) -> Element {
    rsx! {
        div { class: "seg",
            for (value, label) in options.into_iter() {
                button { class: if value == current { "on" } else { "" }, r#type: "button",
                    onclick: move |_| set_value(key_name, if value.is_empty() { Value::Null } else { json!(value) }), "{label}" }
            }
        }
    }
}

const LOCAL: &[(&str, &str, &str, &str)] = &[
    ("ollama", "Ollama", "Runs on this computer", "http://localhost:11434/v1"),
    ("lmstudio", "LM Studio", "Runs on this computer", "http://localhost:1234/v1"),
    ("llamacpp", "llama-server", "Runs on this computer", "http://127.0.0.1:8080/v1"),
    ("custom", "Custom compatible service", "Any compatible endpoint", ""),
];

/// Models, as upstream lays it out: what new conversations use, then the services to connect one of. Emptyhand keeps
/// one active configuration (as the terminal does) rather than upstream's list of saved connections.
#[component]
fn Account(data: Value) -> Element {
    let mut adding = use_signal(|| None::<String>);
    let creds: Vec<Value> = data.get("credentials").and_then(Value::as_array).cloned().unwrap_or_default()
        .into_iter().filter(|c| !c.get("stub").and_then(Value::as_bool).unwrap_or(false)).collect();
    let model = s(&data, "model");
    let current = s(&data, "current");
    let ready = data.get("connection_credential").and_then(|c| c.get("ready")).and_then(Value::as_bool).unwrap_or(false);
    let name = creds.iter().find(|c| s(c, "id") == current).map(|c| s(c, "name")).unwrap_or_else(|| "Current connection".into());
    let tone = if ready { "ok" } else { "warn" };
    let status = format!("{name} · {}", if ready { "Ready" } else { "Needs an API key" });
    let initial = name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_else(|| "?".into());
    let picking = adding.read().clone();
    rsx! {
        div { class: "models-hero",
            span { class: "svc-mark large", "aria-hidden": "true", span { class: "initial", "{initial}" } }
            div { class: "what",
                span { class: "eyebrow", "New conversations use" }
                b { class: "raw", title: "{model}", {crate::menus::label_of(&model)} }
                span { class: "status {tone}", "{status}" }
            }
        }
        if let Some(id) = picking {
            Connect { id, creds: creds.clone(), on_back: move |_| adding.set(None) }
        } else {
            div { class: "section-head", h3 { "Add a connection" } span { class: "section-tools" } }
            p { class: "lede", "Choose the service you have an account with." }
            div { class: "service-grid",
                for c in creds.iter() {
                    button { class: "service-tile", r#type: "button", "data-service": "{s(c, \"id\")}",
                        onclick: { let id = s(c, "id"); move |_| adding.set(Some(id.clone())) },
                        span { class: "svc-mark svc-{s(c, \"id\")}", "aria-hidden": "true", span { class: "initial", {s(c, "name").chars().next().map(|x| x.to_string()).unwrap_or_default()} } }
                        span { class: "words", b { {s(c, "name")} } span { if c.get("present").and_then(Value::as_bool).unwrap_or(false) { "API key · saved" } else { "API key" } } }
                    }
                }
                for (id, label, hint, _) in LOCAL.iter() {
                    button { class: "service-tile", r#type: "button", "data-service": "{id}", onclick: move |_| adding.set(Some(id.to_string())),
                        span { class: "svc-mark svc-{id}", "aria-hidden": "true", span { class: "initial", {label.chars().next().map(|x| x.to_string()).unwrap_or_default()} } }
                        span { class: "words", b { "{label}" } span { "{hint}" } }
                    }
                }
            }
            p { class: "lede", "Signing in with a ChatGPT or Copilot plan is not available in Emptyhand: use an API key, or a model on this computer." }
        }
    }
}

#[component]
fn Connect(id: String, creds: Vec<Value>, on_back: EventHandler<()>) -> Element {
    let mut key = use_signal(String::new);
    let local = LOCAL.iter().find(|(l, _, _, _)| *l == id).copied();
    let mut address = use_signal(|| local.map(|l| l.3.to_string()).unwrap_or_default());
    let mut model = use_signal(String::new);
    let mut as_default = use_signal(|| true);
    let name = match local { Some(l) => l.1.to_string(), None => creds.iter().find(|c| s(c, "id") == id).map(|c| s(c, "name")).unwrap_or_default() };
    let title = if id == "custom" { "Connect a compatible service".to_string() } else { format!("Connect {name}") };
    let save = { let id = id.clone(); move |_| {
        let (id, k, a, m, d) = (id.clone(), key.read().trim().to_string(), address.read().trim().to_string(), model.read().trim().to_string(), *as_default.read());
        app::guard(async move {
            if local.is_some() {
                if a.is_empty() || m.is_empty() {
                    return Err(api::ApiError { message: "Give the address and the model's name.".into(), code: String::new(), status: 400, data: Value::Null });
                }
                let mut values = json!({"provider": "openai-chat", "api_base": a, "model": m});
                if k.is_empty() { values["auth"] = json!("none"); values["api_key_env"] = Value::Null; } else {
                    api::post("/api/workbench/endpoint-key", json!({"name": "CUSTOM_API_KEY", "key": k})).await?;
                    values["auth"] = json!("api_key");
                    values["api_key_env"] = json!("CUSTOM_API_KEY");
                }
                api::post("/api/workbench/advanced", json!({"values": values})).await?;
            } else {
                api::post("/api/login", json!({"service": id, "key": k, "default": d})).await?;
            }
            let fresh = api::get(&app::with_cwd("/api/settings")).await?;
            *SETTINGS.write() = Some(fresh);
            let _ = app::load_overview().await;
            toast("connected", None);
            Ok(())
        });
    } };
    rsx! {
        button { class: "btn quiet-btn back-link", r#type: "button", onclick: move |_| on_back.call(()), Icon { name: "back" } "Other services" }
        div { class: "section-head", h3 { "{title}" } span { class: "section-tools", button { class: "btn quiet-btn", r#type: "button", onclick: move |_| on_back.call(()), "Cancel" } } }
        if local.is_some() {
            {card("Address", if id == "custom" { "The service's API address, usually ending in /v1." } else { "Where it runs on this computer." },
                  rsx! { input { r#type: "url", value: "{address}", placeholder: "http://localhost…", spellcheck: "false", oninput: move |e| address.set(e.value()) } })}
            {card("Model", "Its name as the service lists it", rsx! { input { r#type: "text", value: "{model}", spellcheck: "false", oninput: move |e| model.set(e.value()) } })}
            if id == "custom" {
                {card("API key", "Leave empty for a service that needs none.", rsx! { input { r#type: "password", value: "{key}", placeholder: "Paste your API key", oninput: move |e| key.set(e.value()) } })}
            }
        } else {
            {card("API key", "", rsx! { input { r#type: "password", value: "{key}", placeholder: "Paste your API key", autocomplete: "off", oninput: move |e| key.set(e.value()) } })}
            {card("Use for new conversations", "", rsx! { Switch { on: *as_default.read(), label: "Use for new conversations", onchange: move |on: bool| as_default.set(on) } })}
        }
        div { class: "settings-actions",
            span { class: "note", if local.is_some() { "New conversations use this." } else { "Kept encrypted under Emptyhand's home." } }
            button { class: "btn ink", r#type: "button", onclick: save, "Save" }
        }
    }
}

#[component]
fn Listing(path: String, kind: &'static str) -> Element {
    let mut data = use_signal(|| Value::Null);
    let p = path.clone();
    use_future(move || { let p = p.clone(); async move { if let Ok(v) = api::get(&p).await { data.set(v); } } });
    let items: Vec<Value> = data.read().get("items").and_then(Value::as_array).cloned().unwrap_or_default();
    rsx! {
        if items.is_empty() { div { class: "card empty", if kind == "trash" { "The trash is empty." } else if kind == "workspaces" { "No workspaces." } else { "Nothing yet." } } }
        for it in items.iter() {
            match kind {
                "usage" => card(&if s(it, "title").is_empty() { "(no title)".into() } else { s(it, "title") },
                                &format!("{} · {} in / {} out", s(it, "model"), it.get("input").and_then(Value::as_i64).unwrap_or(0), it.get("output").and_then(Value::as_i64).unwrap_or(0)),
                                rsx! { span { class: "cost", {format!("${:.2}", it.get("cost").and_then(Value::as_f64).unwrap_or(0.0))} } }),
                "trash" => card(&if s(it, "title").is_empty() { s(it, "id") } else { s(it, "title") }, &short(&s(it, "cwd")),
                                rsx! { button { class: "btn", r#type: "button", onclick: { let id = s(it, "id"); move |_| { *DIALOG.write() = None; app::run_act(Act::Restore(id.clone())); } }, "Restore" } }),
                _ => card(&s(it, "id"), &short(&s(it, "path")), rsx! {}),
            }
        }
    }
}

#[component]
pub fn Settings(page: String) -> Element {
    let mut tab = use_signal(|| page.clone());
    let data = SETTINGS.cloned();
    let t = tab.read().clone();
    let (title, detail) = PAGES.iter().find(|(id, _, _)| *id == t).map(|(_, a, b)| (a.to_string(), b.to_string())).unwrap_or_default();
    let values = data.as_ref().and_then(|d| d.get("values")).cloned().unwrap_or(json!({}));
    let pane = match (t.as_str(), &data) {
        (_, None) => rsx! { p { class: "lede", "Loading…" } },
        ("defaults", Some(_)) => rsx! { General { values: values.clone() } },
        ("appearance", Some(_)) => rsx! {
            {card("Theme", "", rsx! {
                Seg { options: vec![("system".into(), "System".into()), ("light".into(), "Light".into()), ("dark".into(), "Dark".into())],
                      current: values.get("web_theme").and_then(Value::as_str).unwrap_or("dark").to_string(), key_name: "web_theme" } })}
        },
        ("shortcuts", Some(_)) => rsx! {
            for (k, d) in [("Ctrl+N", "New conversation"), ("Ctrl+K", "Search sessions, projects and actions"), ("Ctrl+B", "Show or hide the sidebar"),
                           ("Ctrl+F", "Find in the conversation"), ("Ctrl+Enter", "Queue a message for after the running turn"), ("Esc", "Stop the model")] {
                {card(d, "", rsx! { kbd { "{k}" } })}
            }
        },
        ("account", Some(d)) => rsx! { Account { data: d.clone() } },
        ("context", Some(_)) => rsx! {
            p { class: "lede", "The model manages its own context by editing transcript.json, as the prompt tells it to. When a request no longer fits, Emptyhand summarises the conversation so far (compaction), as upstream does; set compaction in config.json to change how." }
        },
        ("mcp", Some(d)) => {
            let servers: Vec<Value> = d.get("mcp").and_then(Value::as_array).cloned().unwrap_or_default();
            rsx! {
                h3 { "Servers" }
                if servers.is_empty() { div { class: "card empty", "No MCP servers yet." } }
                for sv in servers.iter() {
                    {card(&s(sv, "name"), &s(sv, "target"), rsx! { button { class: "btn danger", r#type: "button", onclick: { let n = s(sv, "name"); move |_| { let n = n.clone(); app::guard(async move {
                        let d = api::post("/api/mcp", json!({"name": n, "remove": true})).await?; *SETTINGS.write() = Some(d); Ok(()) }) } }, "Remove" } })}
                }
                McpForm {}
            }
        }
        ("skills", Some(d)) => {
            let skills: Vec<Value> = d.get("skills").and_then(Value::as_array).cloned().unwrap_or_default();
            rsx! {
                if skills.is_empty() { div { class: "card empty", "No skills yet: a folder with a SKILL.md under ~/.emptyhand/skills is one." } }
                for sk in skills.iter() { {card(&s(sk, "name"), &if s(sk, "description").is_empty() { short(&s(sk, "path")) } else { s(sk, "description") }, rsx! {})} }
                h3 { "Instructions for every conversation" }
                {card("AGENTS.md", &d.get("instructions").and_then(Value::as_str).map(|p| format!("{}, given to the model at the start of every conversation", short(p))).unwrap_or_else(|| "None yet: ~/.emptyhand/AGENTS.md".into()), rsx! {})}
            }
        }
        ("usage", Some(_)) => rsx! { Listing { path: "/api/workbench/usage".to_string(), kind: "usage" } },
        ("workspaces", Some(_)) => rsx! { Listing { path: "/api/workbench/workspaces".to_string(), kind: "workspaces" } },
        ("trash", Some(_)) => rsx! { Listing { path: "/api/workbench/trash".to_string(), kind: "trash" } },
        ("about", Some(d)) => {
            let paths = d.get("paths").cloned().unwrap_or(json!({}));
            rsx! {
                div { class: "about-hero",
                    img { src: "favicon.svg", alt: "" }
                    div { b { "Emptyhand {s(d, \"version\")}" } span { "One loop, one bash tool, and a transcript the model edits itself." } }
                }
                h3 { "Where things are" }
                {card("Home", &short(&s(d, "home")), rsx! {})}
                {card("Settings", &short(&s(&paths, "config")), rsx! {})}
                {card("Sessions", &short(&s(&paths, "sessions")), rsx! {})}
                p { class: "lede", "The terminal has the same conversations: emptyhand -c continues the latest one in a folder. Emptyhand is a port of Freehand to Rust (MIT)." }
            }
        }
        _ => rsx! {},
    };
    rsx! {
        button { class: "icon settings-close", r#type: "button", "aria-label": "Close settings", title: "Close (Esc)", onclick: move |_| *DIALOG.write() = None, Icon { name: "close" } }
        div { class: "tabs",
            nav { "aria-label": "Settings sections",
                div { class: "settings-caption", "Settings" }
                for (id, label, _) in PAGES.iter() {
                    if let Some(g) = group(id) { h3 { class: "settings-group", "{g}" } }
                    button { class: if *id == t { "on" } else { "" }, r#type: "button", "data-tab": "{id}", onclick: move |_| tab.set(id.to_string()), "{label}" }
                }
            }
            div { class: "settings-page",
                header { class: "page-head", h2 { "{title}" } if !detail.is_empty() { p { "{detail}" } } }
                div { class: "pane", {pane} }
            }
        }
    }
}

#[component]
fn McpForm() -> Element {
    let mut name = use_signal(String::new);
    let mut target = use_signal(String::new);
    let mut pairs = use_signal(String::new);
    rsx! {
        h3 { "Add a server" }
        form { onsubmit: move |e| {
                e.prevent_default();
                let (n, t, p) = (name.read().clone(), target.read().clone(), pairs.read().clone());
                let body = if t.starts_with("http://") || t.starts_with("https://") { json!({"name": n, "url": t, "pairs_line": p}) }
                           else { json!({"name": n, "command_line": t, "pairs_line": p}) };
                app::guard(async move {
                    let d = api::post("/api/mcp", body).await?;
                    *SETTINGS.write() = Some(d);
                    name.set(String::new());
                    target.set(String::new());
                    pairs.set(String::new());
                    Ok(())
                });
            },
            label { class: "wb-field", span { "Name" } input { value: "{name}", oninput: move |e| name.set(e.value()) } }
            label { class: "wb-field", span { "Command or address" small { "npx -y @modelcontextprotocol/server-filesystem ~ · or https://…" } } input { value: "{target}", oninput: move |e| target.set(e.value()) } }
            label { class: "wb-field", span { "Environment or headers" small { "NAME=value, one or more" } } input { value: "{pairs}", oninput: move |e| pairs.set(e.value()) } }
            div { class: "row settings-actions", button { class: "btn ink", r#type: "submit", "Add server" } }
        }
    }
}
