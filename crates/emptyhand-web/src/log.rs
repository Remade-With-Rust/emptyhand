//! The conversation, drawn from the list of entries the session's events make (`state::Log`), folded as upstream's
//! `foldRun`/`foldTurn` fold it: a finished turn's commands and context edits (and what the model said before its
//! answer) go into one "Worked for …" line above the answer; while the model works they gather under its live line.
//! Replies are Markdown (`md.rs`), set as markup; their buttons answer one delegated click (`on_click`).

use dioxus::prelude::*;
use dioxus::web::WebEventExt;
use serde_json::Value;
use wasm_bindgen::JsCast;

use crate::app::{self, s};
use crate::icons::{self, Icon};
use crate::md;
use crate::state::*;

pub fn duration(secs: f64) -> String {
    let s = secs.round() as i64;
    if s >= 3600 { format!("{}h {}m", s / 3600, (s % 3600) / 60) } else if s >= 60 { format!("{}m {}s", s / 60, s % 60) } else { format!("{s}s") }
}

pub fn clock_time(ms: f64) -> String {
    let d = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(ms));
    let opts = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&opts, &"hour".into(), &"2-digit".into());
    let _ = js_sys::Reflect::set(&opts, &"minute".into(), &"2-digit".into());
    let today = js_sys::Date::new_0();
    if d.to_date_string() == today.to_date_string() {
        d.to_locale_time_string_with_options("default", &opts).as_string().unwrap_or_default()
    } else {
        let _ = js_sys::Reflect::set(&opts, &"month".into(), &"short".into());
        let _ = js_sys::Reflect::set(&opts, &"day".into(), &"numeric".into());
        d.to_locale_string("default", &opts).as_string().unwrap_or_default()
    }
}

fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

fn is_work(e: &Entry) -> bool {
    match &e.kind {
        Kind::Tool { shell, .. } => shell.is_none(),
        Kind::Ctx { cls, .. } => *cls == "own" || *cls == "live",
        Kind::Note { cls, .. } => *cls == "note viewed" || *cls == "note logline",
        _ => false,
    }
}

fn plain_note(e: &Entry) -> bool {
    matches!(&e.kind, Kind::Note { cls, .. } if *cls != "note viewed" && *cls != "note logline")
}

fn is_say(e: &Entry) -> bool {
    matches!(&e.kind, Kind::Say { .. })
}

/// What is drawn, in order.
enum Node<'a> {
    One(&'a Entry),
    Group(Vec<&'a Entry>),
    Turn { live: bool, took: f64, items: Vec<Node<'a>> },
    Answer { say: &'a Entry, n: Option<i64>, ended: f64, changed: Option<&'a Entry> },
}

/// Commands in a row are one box of steps.
fn grouped<'a>(items: Vec<&'a Entry>) -> Vec<Node<'a>> {
    let mut out: Vec<Node<'a>> = Vec::new();
    for e in items {
        if matches!(e.kind, Kind::Tool { .. }) {
            if let Some(Node::Group(g)) = out.last_mut()
                && g.last().is_some_and(|l| l.group == e.group) {
                    g.push(e);
                    continue;
                }
            out.push(Node::Group(vec![e]));
        } else {
            out.push(Node::One(e));
        }
    }
    out
}

/// One stretch of a finished turn: its work folded into a line, what stays in sight after it.
fn fold_run<'a>(all: &[&'a Entry], took: f64, out: &mut Vec<Node<'a>>) -> Vec<&'a Entry> {
    let work = all.iter().rposition(|e| is_work(e));
    let answer = all.iter().rposition(|e| is_say(e));
    let end = match (work, answer) {
        (None, _) => 0,
        (Some(w), Some(a)) if a > w => a,
        (Some(w), _) => w + 1,
    };
    let inside: Vec<&Entry> = all[..end].iter().filter(|e| !plain_note(e)).copied().collect();
    let rest: Vec<&Entry> = all.iter().filter(|e| !inside.iter().any(|i| i.id == e.id)).copied().collect();
    if !inside.is_empty() {
        out.push(Node::Turn { live: false, took, items: grouped(inside) });
    }
    rest
}

fn layout<'a>(entries: &'a [Entry], busy: bool) -> Vec<Node<'a>> {
    let mut out: Vec<Node<'a>> = Vec::new();
    let starts: Vec<usize> = entries.iter().enumerate().filter(|(_, e)| matches!(&e.kind, Kind::You { queued: false, .. })).map(|(i, _)| i).collect();
    let first = starts.first().copied().unwrap_or(entries.len());
    out.extend(grouped(entries[..first].iter().collect()));
    for (k, &at) in starts.iter().enumerate() {
        let next = starts.get(k + 1).copied().unwrap_or(entries.len());
        let you = &entries[at];
        let Kind::You { n, ended, .. } = &you.kind else { continue };
        out.push(Node::One(you));
        let tail: Vec<&Entry> = entries[at + 1..next].iter().collect();
        let live = busy && k + 1 == starts.len();
        if live {
            let (work, shown): (Vec<&Entry>, Vec<&Entry>) = tail.into_iter().partition(|e| is_work(e));
            out.extend(grouped(shown));
            out.push(Node::Turn { live: true, took: 0.0, items: grouped(work) });
            continue;
        }
        // the turn folds in a stretch on each side of a message sent while the model worked
        let mut stretches: Vec<(Option<&Entry>, Vec<&Entry>)> = vec![(None, Vec::new())];
        for e in tail {
            if matches!(&e.kind, Kind::You { queued: true, .. }) {
                stretches.push((Some(e), Vec::new()));
            } else if let Some((_, v)) = stretches.last_mut() {
                v.push(e);
            }
        }
        let count = stretches.len();
        let mut last_rest: Vec<&Entry> = Vec::new();
        for (i, (queued, items)) in stretches.into_iter().enumerate() {
            if let Some(q) = queued {
                out.push(Node::One(q));
            }
            let start = queued.map_or(you.at, |q| q.at);
            let end = if i + 1 < count { 0.0 } else { *ended };
            let took = if end > start { (end - start) / 1000.0 } else { 0.0 };
            let rest = fold_run(&items, took, &mut out);
            if i + 1 == count {
                last_rest = rest;
            } else {
                out.extend(grouped(rest));
            }
        }
        // the turn's answer is what it said last, if nothing came after it but notes
        let answer = last_rest.iter().rposition(|e| is_say(e));
        for (i, e) in last_rest.iter().enumerate() {
            if Some(i) == answer {
                let changed = last_rest.get(i + 1).filter(|n| matches!(n.kind, Kind::Files { .. })).copied();
                out.push(Node::Answer { say: e, n: *n, ended: *ended, changed });
            } else if answer.is_some_and(|a| i == a + 1) && matches!(e.kind, Kind::Files { .. }) {
                continue; // drawn inside the answer, above its copy and time
            } else {
                out.push(Node::One(e));
            }
        }
    }
    out
}

fn files_chip_html(files: &Value, commit: &str, to: &str) -> String {
    let list = files.as_array().cloned().unwrap_or_default();
    let added: i64 = list.iter().map(|f| f.get("added").and_then(Value::as_i64).unwrap_or(0)).sum();
    let deleted: i64 = list.iter().map(|f| f.get("deleted").and_then(Value::as_i64).unwrap_or(0)).sum();
    format!("<button type=\"button\" class=\"chip files\" data-act=\"changes\" data-commit=\"{}\" data-to=\"{}\">{}<span>{} changed</span><span class=\"plus\">+{added}</span><span class=\"minus\">−{deleted}</span></button>",
            md::esc(commit), md::esc(to), icons::html("pencil"), plural(list.len(), "file"))
}

fn say_html(raw: &str, foot: Option<(Option<i64>, f64)>, changed: Option<&Entry>) -> String {
    let mut html = format!("<button type=\"button\" class=\"copy-all act\" title=\"Copy reply\" aria-label=\"Copy reply\" data-act=\"copy-say\">{}</button>",
                           icons::html("copy"));
    html.push_str(&md::markdown(raw));
    if let Some(Entry { kind: Kind::Files { files, commit, to }, .. }) = changed {
        html.push_str(&format!("<div class=\"note changed\">{}</div>", files_chip_html(files, commit, to)));
    }
    if let Some((n, ended)) = foot {
        html.push_str("<div class=\"foot\">");
        html.push_str(&format!("<button type=\"button\" class=\"act\" title=\"Copy\" aria-label=\"Copy\" data-act=\"copy-say\">{}</button>", icons::html("copy")));
        if let Some(n) = n.filter(|n| *n >= 0) {
            html.push_str(&format!("<button type=\"button\" class=\"act\" title=\"Branch in new chat\" aria-label=\"Branch in new chat\" data-act=\"branch\" data-n=\"{n}\">{}</button>",
                                   icons::html("branch")));
        }
        if ended > 0.0 {
            html.push_str(&format!("<time>{}</time>", md::esc(&clock_time(ended))));
        }
        html.push_str("</div>");
    }
    html
}

#[component]
fn Step(entry: Entry) -> Element {
    let Kind::Tool { name, args, output, status, ok, running, stopped, shell } = entry.kind.clone() else { return rsx! {} };
    let description = if name == "bash" { tool_description(&args) } else { String::new() };
    let command = args.get("command").map(|c| c.as_str().map(String::from).unwrap_or_else(|| c.to_string())).unwrap_or_default();
    let mut cls = String::from("step");
    if running {
        cls.push_str(" running");
    }
    if stopped {
        cls.push_str(" stopped");
    }
    if ok == Some(false) && !stopped {
        cls.push_str(" failed");
    }
    if shell.is_some() {
        cls.push_str(" shell");
    }
    let tick = *TICK.read();
    let _ = tick;
    let status = if running {
        let started = LOG.read().tool_started;
        if started > 0.0 { format!("running · {}", duration((crate::api::now_ms() - started) / 1000.0)) } else { "running".into() }
    } else { status };
    let open = (description.is_empty() && running) || ok == Some(false) || shell.is_some();
    let other = if name == "bash" { String::new() } else { format!("{name} {args}") };
    rsx! {
        details { class: "{cls}", "data-kind": "tool", open: open,
            summary { title: "{description}",
                if !description.is_empty() {
                    span { class: "cmd description", "{description}" }
                } else if name == "bash" {
                    span { class: "cmd", Icon { name: "prompt" }, "{command}" }
                } else {
                    span { class: "cmd", "{other}" }
                }
                span { class: "status", "{status}" }
            }
            if !description.is_empty() {
                pre { class: "raw-command", tabindex: "0", "aria-label": "Bash command", "{command}" }
            }
            pre { class: "tool-output", tabindex: "0", "aria-label": "Command output", "{output}" }
            if let Some(shared) = shell {
                div { class: "shared", if shared { "The model sees this with your next message" } else { "Not shared with the model" } }
            }
        }
    }
}

fn render_node(node: &Node) -> Element {
    match node {
        Node::One(e) => render_entry(e),
        Node::Group(steps) => {
            let mine = steps.iter().any(|e| matches!(&e.kind, Kind::Tool { shell: Some(_), .. }));
            let cls = if mine { "work cmds mine plain" } else { "work cmds" };
            let key = steps[0].id;
            rsx! {
                details { key: "g{key}", class: "{cls}", open: true,
                    summary {}
                    for e in steps.iter() {
                        Step { key: "{e.id}", entry: (*e).clone() }
                    }
                }
            }
        }
        Node::Turn { live, took, items } => {
            let failed = items.iter().map(|n| match n { Node::Group(g) => g.iter().filter(|e| matches!(&e.kind, Kind::Tool { ok: Some(false), stopped: false, .. })).count(), _ => 0 }).sum::<usize>();
            let stopped = items.iter().map(|n| match n { Node::Group(g) => g.iter().filter(|e| matches!(&e.kind, Kind::Tool { stopped: true, .. })).count(), _ => 0 }).sum::<usize>();
            let state = STATE.cloned();
            let stopping = state.as_ref().and_then(|s| s.get("stopping")).and_then(Value::as_bool).unwrap_or(false);
            let (label, described, took_text) = if *live {
                let log = LOG.read();
                let _ = *TICK.read();
                let t = if log.turn_start > 0.0 { duration((crate::api::now_ms() - log.turn_start) / 1000.0) } else { String::new() };
                (log.live_label(stopping), log.described() && !stopping, t)
            } else {
                (if *took >= 1.0 { format!("Worked for {}", duration(*took)) } else { "Worked".into() }, false, String::new())
            };
            let first = items.first().map(|n| match n { Node::One(e) | Node::Answer { say: e, .. } => e.id, Node::Group(g) => g[0].id, Node::Turn { .. } => 0 }).unwrap_or(0);
            let cls = if *live { "turn live" } else { "turn" };
            let label_cls = if *live { if described { "shimmer model-status" } else { "shimmer" } } else { "" };
            rsx! {
                details { key: "t{first}{live}", class: "{cls}",
                    summary {
                        span { class: "{label_cls}", "data-label": "{label}", "{label}" }
                        if failed > 0 && !*live { span { class: "n", "{failed} failed" } }
                        if stopped > 0 { span { class: "n", "{stopped} stopped" } }
                        if *live { span { class: "took", "{took_text}" } }
                    }
                    div { class: "body", tabindex: "0", role: "region", "aria-label": "Work details",
                        for n in items.iter() { {render_node(n)} }
                    }
                }
            }
        }
        Node::Answer { say, n, ended, changed } => {
            let Kind::Say { raw, cls } = &say.kind else { return rsx! {} };
            let html = say_html(raw, Some((*n, *ended)), *changed);
            let id = say.id;
            rsx! { div { key: "{id}", class: "{cls} final", "data-id": "{id}", dangerous_inner_html: "{html}" } }
        }
    }
}

fn render_entry(e: &Entry) -> Element {
    let id = e.id;
    match &e.kind {
        Kind::You { text, n, queued, pictures, pics, images, .. } => {
            let cls = if *queued { "you queued" } else { "you" };
            let (text, n, pictures, pics) = (text.clone(), *n, pictures.clone(), pics.clone());
            let sid = SESSION.cloned().unwrap_or_default();
            let ticket = app::ticket();
            let copy_text = text.clone();
            let images = *images;
            rsx! {
                div { key: "{id}", class: "{cls}", "data-n": n.map(|n| n.to_string()).unwrap_or_default(),
                    if *queued { span { class: "tag", "Sent while the model worked" } }
                    span { class: "text", "{text}" }
                    if !pics.is_empty() {
                        div { class: "pics", for url in pics.iter() { img { src: "{url}", alt: "attached image" } } }
                    } else if !pictures.is_empty() {
                        div { class: "pics", for name in pictures.iter() { img { src: "/api/sessions/{sid}/images/{name}?ticket={ticket}", alt: "attached image", loading: "lazy" } } }
                    } else if images > 0 {
                        span { class: "tag", "{images} image(s) attached" }
                    }
                    div { class: "acts",
                        button { class: "act ", r#type: "button", title: "Copy", "aria-label": "Copy",
                            onclick: move |_| app::copy(copy_text.clone(), "message copied"), Icon { name: "copy" } }
                        if let Some(n) = n {
                            button { class: "act back", r#type: "button", title: "Go back to before this message", "aria-label": "Go back to before this message",
                                onclick: move |_| crate::menus::rewind_to(n), Icon { name: "rewind" } }
                        }
                    }
                }
            }
        }
        Kind::Say { raw, cls } => {
            let html = say_html(raw, None, None);
            rsx! { div { key: "{id}", class: "{cls}", "data-id": "{id}", dangerous_inner_html: "{html}" } }
        }
        Kind::Tool { .. } => rsx! { Step { key: "{id}", entry: e.clone() } },
        Kind::Note { text, cls } => rsx! { div { key: "{id}", class: "{cls}", "{text}" } },
        Kind::Ctx { what, note, cls } => {
            let c = format!("ctx {cls}");
            let shimmer = if *cls == "live" { "shimmer" } else { "" };
            rsx! { div { key: "{id}", class: "{c}", span { class: "what", span { class: "{shimmer}", "{what}" } if !note.is_empty() { span { class: "n", "{note}" } } } } }
        }
        Kind::Files { files, commit, to } => {
            let html = files_chip_html(files, commit, to);
            rsx! { div { key: "{id}", class: "note", dangerous_inner_html: "{html}" } }
        }
        Kind::Receipt { text, err, again } => {
            let cls = if *err { "receipt err" } else { "receipt " };
            let again = again.clone();
            rsx! {
                div { key: "{id}", class: "{cls}", "{text}",
                    if let Some((n, asked)) = again {
                        button { class: "link again", r#type: "button", title: "Rewind the conversation to before your last message and send it again",
                            onclick: move |_| crate::menus::try_again(n, asked.clone()), "Try again" }
                    }
                }
            }
        }
    }
}

/// The page's one click handler for markup it did not build as elements: copy and wrap buttons of code, a reply's
/// copy and branch, a "files changed" chip, a file link.
fn on_click(evt: MouseEvent) {
    let web = evt.as_web_event();
    let Some(target) = web.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) else { return };
    let closest = |sel: &str| target.closest(sel).ok().flatten();
    if let Some(b) = closest("[data-copy]") {
        let text = b.closest(".code").ok().flatten().and_then(|c| c.query_selector("code").ok().flatten()).and_then(|c| c.text_content()).unwrap_or_default();
        app::copy(text, "code copied");
        return;
    }
    if let Some(b) = closest("[data-wrap]") {
        if let Some(code) = b.closest(".code").ok().flatten() {
            let on = code.class_list().toggle("wrap").unwrap_or(false);
            let _ = b.set_attribute("aria-pressed", if on { "true" } else { "false" });
        }
        return;
    }
    if let Some(b) = closest("[data-act]") {
        let act = b.get_attribute("data-act").unwrap_or_default();
        match act.as_str() {
            "copy-say" => {
                let id: u64 = b.closest("[data-id]").ok().flatten().and_then(|n| n.get_attribute("data-id")).and_then(|v| v.parse().ok()).unwrap_or(0);
                let raw = LOG.read().entries.iter().find(|e| e.id == id).and_then(|e| match &e.kind { Kind::Say { raw, .. } => Some(raw.clone()), _ => None });
                if let Some(r) = raw {
                    app::copy(r, "reply copied");
                }
            }
            "branch" => {
                if let Some(n) = b.get_attribute("data-n").and_then(|v| v.parse().ok()) {
                    app::run_act(Act::Branch(n));
                }
            }
            "changes" => {
                let (commit, to) = (b.get_attribute("data-commit").unwrap_or_default(), b.get_attribute("data-to").unwrap_or_default());
                crate::drawer::show_changes(commit, to);
            }
            _ => {}
        }
        return;
    }
    if let Some(b) = closest("[data-file]") {
        evt.prevent_default();
        let path = b.get_attribute("data-file").unwrap_or_default();
        crate::drawer::preview(path);
    }
}

#[component]
pub fn Conversation() -> Element {
    let (entries, retry) = { let log = LOG.read(); (log.entries.clone(), log.retry.clone()) };
    let busy = atwork(STATE.read().as_ref());
    let session = SESSION.cloned();
    let nodes = layout(&entries, busy);
    let empty = entries.is_empty();
    use_effect(move || {
        let _ = LOG.read().entries.len();
        let _ = LOG.read().next;
        crate::menus::scroll_log();
    });
    rsx! {
        div { id: "log", onclick: on_click, onscroll: move |_| crate::menus::follow_scroll(),
            if session.is_none() || empty && !busy {
                if session.is_none() { crate::welcome::Welcome {} }
            }
            for n in nodes.iter() { {render_node(n)} }
            if let Some(r) = retry {
                div { class: "retry-status",
                    div { class: "retry-title",
                        span { class: "retry-label", role: "status", {retry_label(&r)} }
                        span { class: "retry-count", {retry_count(&r)} }
                        span { class: "retry-countdown", "Retrying now" }
                        button { class: "link", r#type: "button", onclick: move |_| app::interrupt(), "Stop" }
                    }
                    div { class: "diagnostic", {retry_reason(&r)} }
                }
            }
        }
    }
}

fn retry_label(r: &Value) -> String {
    if r.get("waiting_for_network").and_then(Value::as_bool).unwrap_or(false) { "Waiting for network".into() }
    else if s(r, "layer") == "request" { "Retrying request".into() }
    else if s(r, "layer") == "empty" { "Retrying empty reply".into() }
    else { "Reconnecting".into() }
}

fn retry_count(r: &Value) -> String {
    match r.get("max_retries").and_then(Value::as_i64) {
        Some(m) => format!(" {}/{m}", r.get("attempt").and_then(Value::as_i64).unwrap_or(1)),
        None => String::new(),
    }
}

fn retry_reason(r: &Value) -> String {
    let reason = r.get("status").and_then(Value::as_i64).map(|st| format!("HTTP {st}")).unwrap_or_else(|| s(r, "reason"));
    let detail = s(r, "detail");
    if !detail.is_empty() && detail != reason { format!("{reason}: {detail}") } else { reason }
}
