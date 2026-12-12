//! The side panel (upstream's drawer and panels): what the files changed since the last message, the model's context
//! item by item, the working folder's files, the Git panel, a file's preview, and integrated terminals. Plus the
//! branch chip under the message.

use dioxus::prelude::*;
use serde_json::{Value, json};

use crate::api::{self, enc};
use crate::app::{self, s};
use crate::icons::Icon;
use crate::md;
use crate::state::*;

fn plural(n: usize, w: &str) -> String {
    format!("{n} {w}{}", if n == 1 { "" } else { "s" })
}

fn since(label: &str) -> String {
    if label.is_empty() { "since your last message".into() } else { format!("since “{}”", if label.chars().count() > 60 { format!("{}…", label.chars().take(59).collect::<String>()) } else { label.to_string() }) }
}

pub fn show_changes(commit: String, to: String) {
    let Some(sid) = SESSION.cloned() else { return };
    app::guard(async move {
        let mut q = format!("/api/sessions/{sid}/changes");
        if !commit.is_empty() {
            q.push_str(&format!("?commit={commit}"));
            if !to.is_empty() {
                q.push_str(&format!("&to={to}"));
            }
        }
        let mut data = api::get(&q).await?;
        data["_commit"] = json!(commit);
        *DRAWER.write() = Some(Drawer::Changes(data));
        Ok(())
    });
}

pub fn preview(path: String) {
    let Some(sid) = SESSION.cloned() else { toast("Open a session to use this file.", None); return };
    app::guard(async move {
        let mut data = api::get(&format!("/api/sessions/{sid}/file-preview?path={}", enc(&path))).await?;
        data["_path"] = json!(path);
        *DRAWER.write() = Some(Drawer::Preview(data));
        Ok(())
    });
}

fn place() -> Option<String> {
    if let Some(sid) = SESSION.cloned() {
        return Some(format!("session={}", enc(&sid)));
    }
    CWD.cloned().map(|c| format!("folder={}", enc(&c)))
}

/// Open a panel of the drawer by name: changes, files, git, context, terminal.
pub fn open(which: &str) {
    match which {
        "changes" => show_changes(String::new(), String::new()),
        "context" => app::run_act(Act::Context),
        "files" => files(String::new()),
        "git" => {
            let Some(p) = place() else { return };
            app::guard(async move {
                let data = api::get(&format!("/api/workbench/git?{p}")).await?;
                *DRAWER.write() = Some(Drawer::Git(data));
                Ok(())
            });
        }
        "terminal" => {
            if SESSION.read().is_none() {
                toast("Open or create a conversation first.", None);
                return;
            }
            *DRAWER.write() = Some(Drawer::Terminal);
        }
        _ => {}
    }
}

pub fn files(path: String) {
    let Some(sid) = SESSION.cloned() else { toast("Open or create a conversation first.", None); return };
    app::guard(async move {
        let data = api::get(&format!("/api/workbench/files?session={}&path={}", enc(&sid), enc(&path))).await?;
        *DRAWER.write() = Some(Drawer::Files(data));
        Ok(())
    });
}

#[component]
pub fn BranchChip() -> Element {
    let mut summary = use_signal(|| Value::Null);
    let key = format!("{:?}{:?}{}", SESSION.read(), CWD.read(), atwork(STATE.read().as_ref()));
    use_effect(use_reactive!(|key| {
        let _ = key;
        let p = place();
        spawn(async move {
            let got = match p { Some(p) => api::get(&format!("/api/workbench/git-summary?{p}&pr=0")).await.unwrap_or(Value::Null), None => Value::Null };
            summary.set(got);
        });
    }));
    let s_ = summary.read().clone();
    if !s_.get("repo").and_then(Value::as_bool).unwrap_or(false) {
        return rsx! {};
    }
    let branch = s(&s_, "branch");
    let worktree = s_.get("worktree").and_then(Value::as_bool).unwrap_or(false);
    let label = format!("{}{}", if branch.is_empty() { "detached".to_string() } else { branch }, if worktree { " · worktree" } else { "" });
    rsx! {
        button { class: if worktree { "chip branch worktree" } else { "chip branch" }, r#type: "button", "aria-haspopup": "dialog",
            title: if worktree { "A worktree" } else { "The branch the work is on" },
            onclick: move |_| open("git"),
            Icon { name: "gitbranch" } span { "{label}" } Icon { name: "down" }
        }
    }
}

fn empty(glyph: &'static str, title: &str, detail: &str) -> Element {
    rsx! {
        div { class: "panel-empty",
            span { class: "mark", Icon { name: glyph } }
            h3 { "{title}" }
            if !detail.is_empty() { p { "{detail}" } }
        }
    }
}

fn changes_body(data: &Value) -> Element {
    let commit = s(data, "_commit");
    let files: Vec<Value> = data.get("files").and_then(Value::as_array).cloned().unwrap_or_default();
    if !s(data, "off").is_empty() {
        return empty("pencil", "Changes are not tracked here", &s(data, "off"));
    }
    if files.is_empty() {
        let detail = format!("No file has changed{}", if commit.is_empty() { format!(" {}. What the model edits shows up here, to review before you keep it.", since(&s(data, "label"))) } else { " in that turn.".into() });
        return empty("pencil", if commit.is_empty() { "No changes yet" } else { "Nothing changed" }, &detail);
    }
    let added: i64 = files.iter().map(|f| f.get("added").and_then(Value::as_i64).unwrap_or(0)).sum();
    let deleted: i64 = files.iter().map(|f| f.get("deleted").and_then(Value::as_i64).unwrap_or(0)).sum();
    let busy = atwork(STATE.read().as_ref());
    let split = pref("emptyhand.diffSplit");
    let wrap = pref("emptyhand.diffWrap");
    let html = md::diff_html_with(&s(data, "patch"), split, Some(commit.is_empty() && !busy));
    let label = s(data, "label");
    let tail = if commit.is_empty() { format!(" {}", since(&label)) } else { " in that turn".into() };
    rsx! {
        div { class: "d-summary",
            p { class: "lede", "{plural(files.len(), \"file\")} · " span { class: "plus", "+{added}" } " " span { class: "minus", "−{deleted}" } "{tail}" }
            if commit.is_empty() && !busy {
                button { class: "btn undo-these", r#type: "button", title: "Put every file back as it was {since(&label)}", onclick: move |_| app::run_act(Act::Undo), "Undo these" }
            }
        }
        if files.len() > 1 {
            div { class: "d-list",
                for f in files.iter() {
                    button { r#type: "button", "data-path": "{s(f, \"path\")}",
                        span { class: "st {s(f, \"status\")}", {match s(f, "status").as_str() { "A" => "Added".to_string(), "M" => "Changed".into(), "D" => "Removed".into(), o => o.to_string() }} }
                        span { class: "path", "\u{200e}{s(f, \"path\")}" }
                        span { class: "plus", "+{f.get(\"added\").and_then(Value::as_i64).unwrap_or(0)}" }
                        span { class: "minus", "−{f.get(\"deleted\").and_then(Value::as_i64).unwrap_or(0)}" }
                    }
                }
            }
        }
        div { class: if wrap { "diff wrap" } else { "diff" }, onclick: on_diff_click, dangerous_inner_html: "{html}" }
    }
}

fn pref(key: &str) -> bool {
    api::storage().and_then(|s| s.get_item(key).ok().flatten()).is_some_and(|v| v == "true")
}

fn toggle_pref(key: &str) {
    let on = pref(key);
    if let Some(s) = api::storage() {
        let _ = s.set_item(key, if on { "false" } else { "true" });
    }
    let d = DRAWER.cloned();
    *DRAWER.write() = d; // drawn again with the new choice
}

/// A diff's own buttons: a file's feedback and revert, and a line number (feedback on that line).
fn on_diff_click(evt: MouseEvent) {
    use dioxus::web::WebEventExt;
    use wasm_bindgen::JsCast;
    let Some(target) = evt.as_web_event().target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) else { return };
    if let Some(num) = target.closest(".d-num").ok().flatten() {
        let path = num.closest(".d-file").ok().flatten().and_then(|f| f.get_attribute("data-path")).unwrap_or_default();
        let line = num.get_attribute("data-line").unwrap_or_default();
        let text = num.parent_element().and_then(|p| p.query_selector(".d-text").ok().flatten()).and_then(|t| t.text_content()).unwrap_or_default();
        feedback(format!("{path}:{line}"), text);
        return;
    }
    if let Some(b) = target.closest("[data-act]").ok().flatten() {
        let path = b.get_attribute("data-path").unwrap_or_default();
        match b.get_attribute("data-act").as_deref() {
            Some("feedback") => feedback(path, String::new()),
            Some("revert") => revert(path),
            _ => {}
        }
    }
}

fn feedback(reference: String, quote: String) {
    *DIALOG.write() = Some(Dialog::Text { title: "Review feedback".into(), text: "Describe the change you want. It will be added to your draft, not sent automatically.".into(),
                                          value: String::new(), action: "OK".into(), then: TextThen::Feedback(reference, quote.chars().take(4000).collect()) });
}

fn revert(path: String) {
    let Some(sid) = SESSION.cloned() else { return };
    app::guard(async move {
        let done = api::post(&format!("/api/sessions/{sid}/revert-files"), json!({"paths": [path]})).await?;
        let n = done.get("files").and_then(Value::as_array).map_or(0, Vec::len);
        toast(if n == 0 { "nothing to put back".to_string() } else { format!("{} put back", plural(n, "file")) }, None);
        show_changes(String::new(), String::new());
        Ok(())
    });
}

fn context_body(data: &Value) -> Element {
    let items: Vec<Value> = data.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
    let tokens = data.get("tokens").and_then(Value::as_i64).unwrap_or(0);
    let window = data.get("window").and_then(Value::as_i64);
    rsx! {
        p { class: "lede", {format!("{} items · {} tokens{}", items.len(), tokens, window.map(|w| format!(" of {w}")).unwrap_or_default())} }
        p { class: "path", {s(data, "path")} }
        div { class: "ctx-items",
            for it in items.iter() {
                div { class: "ctx-item {s(it, \"kind\")}",
                    span { class: "kind", {s(it, "kind")} }
                    span { class: "preview", {s(it, "preview")} }
                    span { class: "tokens", {format!("{}", it.get("tokens").and_then(Value::as_i64).unwrap_or(0))} }
                }
            }
        }
    }
}

fn files_body(data: &Value) -> Element {
    let items: Vec<Value> = data.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
    let root = s(data, "root");
    let folder = s(data, "folder");
    let up = if folder != root { std::path::Path::new(&folder).parent().map(|p| p.to_string_lossy().into_owned()) } else { None };
    let rel = |p: &str| p.strip_prefix(&root).unwrap_or(p).trim_start_matches(['/', '\\']).to_string();
    rsx! {
        div { class: "file-tree",
            if let Some(u) = up {
                button { class: "file-row up", r#type: "button", onclick: { let r = rel(&u); move |_| files(r.clone()) }, Icon { name: "back" } span { ".." } }
            }
            for it in items.iter() {
                if it.get("directory").and_then(Value::as_bool).unwrap_or(false) {
                    button { class: "file-row dir", r#type: "button", onclick: { let r = rel(&s(it, "path")); move |_| files(r.clone()) },
                        Icon { name: "folder" } span { class: "file-name", {s(it, "name")} }
                    }
                } else {
                    button { class: "file-row", r#type: "button", onclick: { let p = s(it, "path"); move |_| preview(p.clone()) },
                        span { dangerous_inner_html: "{md::file_icon(&s(it, \"name\"))}" } span { class: "file-name", {s(it, "name")} }
                    }
                }
            }
        }
    }
}

fn git_body(data: &Value) -> Element {
    let files: Vec<Value> = data.get("files").and_then(Value::as_array).cloned().unwrap_or_default();
    let log: Vec<String> = s(data, "log").lines().map(String::from).collect();
    rsx! {
        div { class: "git-panel",
            p { class: "lede", Icon { name: "gitbranch" } " " {s(data, "branch")} if !s(data, "upstream").is_empty() { " → " {s(data, "upstream")} } }
            h3 { "Changes" }
            if files.is_empty() { p { class: "empty", "Nothing to commit." } }
            div { class: "git-files",
                for f in files.iter() {
                    div { class: "git-file", span { class: "st", {format!("{}{}", s(f, "index"), s(f, "worktree"))} } span { class: "path", {s(f, "path")} } }
                }
            }
            h3 { "History" }
            div { class: "git-log",
                for l in log.iter() {
                    div { class: "commit", {l.split('\t').collect::<Vec<_>>().first().cloned().unwrap_or("").to_string()} " " {l.split('\t').nth(3).unwrap_or("").to_string()} }
                }
            }
        }
    }
}

fn preview_body(data: &Value) -> Element {
    let kind = s(data, "kind");
    let path = s(data, "_path");
    let sid = SESSION.cloned().unwrap_or_default();
    let ticket = app::ticket();
    match kind.as_str() {
        "image" => rsx! { div { class: "image-preview", img { src: "/api/sessions/{sid}/file?path={enc(&path)}&ticket={enc(&ticket)}", alt: "{path}" } } },
        "pdf" => rsx! { iframe { class: "pdf-preview", src: "/api/sessions/{sid}/pdf?path={enc(&path)}&ticket={enc(&ticket)}" } },
        "csv" => {
            let rows: Vec<Value> = data.get("rows").and_then(Value::as_array).cloned().unwrap_or_default();
            rsx! {
                div { class: "table", table {
                    for (i, r) in rows.iter().enumerate() {
                        tr { for c in r.as_array().cloned().unwrap_or_default().iter() {
                            if i == 0 { th { {c.as_str().unwrap_or("").to_string()} } } else { td { {c.as_str().unwrap_or("").to_string()} } }
                        } }
                    }
                } }
            }
        }
        _ => {
            let text = s(data, "text");
            let ext = path.rsplit('.').next().unwrap_or("").to_string();
            let html = if ext == "md" || ext == "markdown" { md::markdown(&text) } else { md::code_block(&text, &ext) };
            rsx! { div { class: if ext == "md" { "say file-text" } else { "file-text" }, dangerous_inner_html: "{html}" } }
        }
    }
}

#[component]
fn Terminal() -> Element {
    let mut term = use_signal(|| Value::Null);
    let mut cursor = use_signal(|| 0usize);
    let mut line = use_signal(String::new);
    use_future(move || async move {
        let Some(sid) = SESSION.cloned() else { return };
        match api::post("/api/workbench/terminal", json!({"session": sid, "action": "start"})).await {
            Ok(t) => term.set(t),
            Err(e) => { notice(e.message); return; }
        }
        loop {
            api::sleep_ms(300).await;
            let id = s(&term.read(), "id");
            if id.is_empty() || DRAWER.read().as_ref() != Some(&Drawer::Terminal) {
                if !id.is_empty() {
                    let _ = api::post("/api/workbench/terminal", json!({"session": sid, "action": "close", "id": id})).await;
                }
                return;
            }
            let got = api::get(&format!("/api/workbench/terminals?session={}&id={}&after={}", enc(&sid), id, cursor())).await;
            if let Ok(v) = got
                && let Some(item) = v.get("items").and_then(|i| i.get(0)) {
                    let add = s(item, "output");
                    let mut t = term.read().clone();
                    let mut out = s(&t, "screen");
                    out.push_str(&strip_ansi(&add));
                    let n = out.chars().count();
                    if n > 200_000 {
                        out = out.chars().skip(n - 200_000).collect();
                    }
                    t["screen"] = json!(out);
                    term.set(t);
                    cursor.set(item.get("cursor").and_then(Value::as_u64).unwrap_or(0) as usize);
                    crate::menus::scroll_terminal();
                }
        }
    });
    let screen = s(&term.read(), "screen");
    rsx! {
        div { class: "termdock",
            pre { class: "terminal-screen", id: "terminal-screen", "{screen}" }
            form { class: "terminal-input", onsubmit: move |e| {
                    e.prevent_default();
                    let text = format!("{}\r", line.read());
                    line.set(String::new());
                    let id = s(&term.read(), "id");
                    if let Some(sid) = SESSION.cloned() {
                        app::guard(async move { api::post("/api/workbench/terminal", json!({"session": sid, "action": "input", "id": id, "text": text})).await.map(|_| ()) });
                    }
                },
                span { class: "prompt", "$" }
                input { r#type: "text", value: "{line}", spellcheck: "false", autocomplete: "off", "aria-label": "Terminal input", oninput: move |e| line.set(e.value()) }
            }
        }
    }
}

/// A terminal's output without its escape sequences (colours, cursor moves): read as lines of text.
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            match chars.peek() {
                Some('[') => {
                    chars.next();
                    while let Some(&n) = chars.peek() {
                        chars.next();
                        if ('@'..='~').contains(&n) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(n) = chars.next() {
                        if n == '\u{7}' {
                            break;
                        }
                        if n == '\u{1b}' {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {
                    chars.next();
                }
            }
        } else if c == '\r' {
            if chars.peek() != Some(&'\n') {
                // a line drawn again from its start: what came before on it is gone
                if let Some(at) = out.rfind('\n') { out.truncate(at + 1) } else { out.clear() }
            }
        } else if c != '\u{7}' {
            out.push(c);
        }
    }
    out
}

#[component]
pub fn Side() -> Element {
    let d = DRAWER.cloned();
    let (title, body) = match &d {
        None => (String::new(), rsx! {}),
        Some(Drawer::Changes(v)) => ("Changes".into(), changes_body(v)),
        Some(Drawer::Context(v)) => ("Context".into(), context_body(v)),
        Some(Drawer::Files(v)) => ("Files".into(), files_body(v)),
        Some(Drawer::Git(v)) => ("Git".into(), git_body(v)),
        Some(Drawer::Preview(v)) => (s(v, "name"), preview_body(v)),
        Some(Drawer::Terminal) => ("Terminal".into(), rsx! { Terminal {} }),
    };
    // the tab says what the panel shows, in its title's place; a document opened from the list goes back to it
    let active = match &d {
        Some(Drawer::Changes(_)) => "changes",
        Some(Drawer::Files(_)) => "files",
        Some(Drawer::Git(_)) => "git",
        _ => "",
    };
    let tabbed = !active.is_empty();
    let preview = matches!(d, Some(Drawer::Preview(_)));
    let mut cls = String::new();
    if preview { cls.push_str("document-preview"); }
    if tabbed { cls.push_str(" tabbed"); }
    let changes = matches!(d, Some(Drawer::Changes(_)));
    let (split, wrap) = (pref("emptyhand.diffSplit"), pref("emptyhand.diffWrap"));
    rsx! {
        aside { id: "drawer", class: "{cls.trim()}", hidden: d.is_none(), "aria-label": "Details",
            header {
                button { class: "icon drawer-back", r#type: "button", title: "Files", "aria-label": "Files", hidden: !preview, onclick: move |_| open("files"), Icon { name: "back" } }
                nav { class: "drawer-tabs", "aria-label": "Side panel", hidden: !tabbed,
                    for (key, label) in [("changes", "Changes"), ("files", "Files"), ("git", "Git")] {
                        button { class: if key == active { "on" } else { "" }, r#type: "button", "data-panel": "{key}", "aria-current": if key == active { "true" } else { "false" },
                            onclick: move |_| open(key), "{label}" }
                    }
                }
                h2 { id: "drawer-title", if !tabbed { "{title}" } }
                span { id: "drawer-tools",
                    if changes {
                        button { class: if split { "icon on" } else { "icon" }, r#type: "button", title: "Side by side", "aria-label": "Side by side", "aria-pressed": if split { "true" } else { "false" },
                            onclick: move |_| toggle_pref("emptyhand.diffSplit"), Icon { name: "columns" } }
                        button { class: if wrap { "icon on" } else { "icon" }, r#type: "button", title: "Wrap long lines", "aria-label": "Wrap long lines", "aria-pressed": if wrap { "true" } else { "false" },
                            onclick: move |_| toggle_pref("emptyhand.diffWrap"), Icon { name: "wrap" } }
                    }
                }
                button { id: "drawer-close", class: "icon", r#type: "button", "aria-label": "Close", onclick: move |_| *DRAWER.write() = None, Icon { name: "close" } }
            }
            div { id: "drawer-body", {body} }
        }
    }
}
