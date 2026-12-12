//! A session's history from its journal: the timeline the resume replay and the exports are drawn from, and the
//! Markdown and HTML exports. A port of Freehand's `export.py` and `session.export_markdown` (v0.1.5).
//!
//! The journal records everything that happened, including what the model later cut from its own context. Attached
//! images are stored in the session's `images/` directory in the order they were sent; each user entry says how many
//! it carried.

use std::path::{Path, PathBuf};

use emptyhand_api::{Obj, Value, json, py};

use crate::info;

pub const MAX_OUTPUT_LINES: usize = 400;
/// Before 0.1 the journal kept this many characters of a reply.
const OLD_TEXT_CUT: usize = 4000;

/// The journal's entries, skipping lines that are not JSON objects.
pub fn journal(d: &Path) -> Vec<Obj> {
    let Ok(text) = std::fs::read_to_string(d.join("log").join("journal.jsonl")) else { return Vec::new() };
    text.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).filter_map(|v| v.as_object().cloned()).collect()
}

/// A tool call's arguments from the journal. Before 0.1 the journal kept only the first 3000 characters of their JSON;
/// such a call is found whole in transcript.json when it is still there (`known`), otherwise its first string value is
/// read as far as it goes (`_partial`).
pub fn args(raw: &str, known: &Obj) -> Obj {
    let src = if raw.is_empty() { "{}" } else { raw };
    if let Ok(v) = serde_json::from_str::<Value>(src) {
        return v.as_object().cloned().unwrap_or_default();
    }
    if let Some(Value::Object(o)) = known.get(raw) {
        return o.clone();
    }
    if let Some(rest) = raw.strip_prefix("{\"") {
        let key: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
        if !key.is_empty()
            && let Some(body) = rest[key.len()..].strip_prefix("\": \"")
        {
            let chars: Vec<char> = body.chars().collect();
            for cut in 0..8 {
                if cut > chars.len() {
                    break;
                }
                let s: String = chars[..chars.len() - cut].iter().collect();
                if let Ok(Value::String(v)) = serde_json::from_str::<Value>(&format!("\"{s}\"")) {
                    let mut o = Obj::new();
                    o.insert(key.clone(), json!(v));
                    o.insert("_partial".into(), json!(true));
                    return o;
                }
            }
        }
    }
    let mut o = Obj::new();
    o.insert("_truncated".into(), json!(raw));
    o
}

/// A message as the person wrote it: without the project context put before the first one.
pub fn user_text(text: &str) -> String {
    let text = match text.strip_prefix("<context>") {
        Some(_) => text.split_once("</context>").map(|(_, rest)| rest).unwrap_or(""),
        None => text,
    };
    text.trim().to_string()
}

/// Tool calls and replies still in transcript.json, keyed the way the old journal cut them, to restore them.
fn known_calls(d: &Path) -> Obj {
    let mut out = Obj::new();
    let Ok(raw) = std::fs::read(d.join("transcript.json")) else { return out };
    let Ok(data) = serde_json::from_slice::<Value>(&raw) else { return out };
    let items = match &data {
        Value::Object(o) => o.get("items").and_then(Value::as_array).cloned().unwrap_or_default(),
        Value::Array(a) => a.clone(),
        _ => Vec::new(),
    };
    for it in items.iter().filter_map(Value::as_object) {
        if it.get("role").and_then(Value::as_str) == Some("assistant")
            && let Some(parts) = it.get("content").and_then(Value::as_array)
        {
            let text: String =
                parts.iter().filter_map(Value::as_object).map(|c| py::str_or_empty(c.get("text"))).collect();
            if text.chars().count() > OLD_TEXT_CUT {
                out.insert(format!("text:{}", py::take_chars(&text, OLD_TEXT_CUT)), json!(text));
            }
        }
        if let Some(Value::String(a)) = it.get("arguments")
            && let Ok(v @ Value::Object(_)) = serde_json::from_str::<Value>(a)
        {
            out.insert(py::take_chars(&py::dumps(&v, true), 3000).to_string(), v);
        }
    }
    out
}

fn pick(ev: &Obj, keys: &[&str]) -> Obj {
    keys.iter().map(|k| ((*k).to_string(), ev.get(*k).cloned().unwrap_or(Value::Null))).collect()
}

fn entry(v: Value) -> Obj {
    match v {
        Value::Object(o) => o,
        _ => Obj::new(),
    }
}

/// Entries: user, shared, assistant, reasoning, bash, apply_patch, view_image, finish, edit, interrupt, refusal,
/// changes, step, turn_end. A rewind takes back everything from the message it went back before.
pub fn timeline(d: &Path) -> Vec<Obj> {
    let mut out: Vec<Obj> = Vec::new();
    for e in raw_timeline(d) {
        if e.get("kind").and_then(Value::as_str) != Some("rewind") {
            out.push(e);
            continue;
        }
        let starts: Vec<usize> = out
            .iter()
            .enumerate()
            .filter(|(_, x)| x.get("kind").and_then(Value::as_str) == Some("user") && !py::truthy(x.get("queued")))
            .map(|(i, _)| i)
            .collect();
        let n = e.get("users").and_then(py::int_of).unwrap_or(0).max(0) as usize;
        let from = if n < starts.len() { starts[n] } else { out.len() };
        out.truncate(from);
    }
    out
}

fn raw_timeline(d: &Path) -> Vec<Obj> {
    let mut out = Vec::new();
    let mut pending: Option<Obj> = None;
    let known = known_calls(d);
    for ev in journal(d) {
        let kind = py::str_of(ev.get("kind"));
        let kind = kind.as_str();
        if matches!(kind, "user" | "interrupt" | "assistant" | "rewind")
            && let Some(mut p) = pending.take()
        {
            p.insert("stopped".into(), json!(kind == "interrupt"));
            out.push(p);
        }
        match kind {
            "user" => {
                let text = py::str_of(ev.get("text").or(Some(&json!(""))));
                if py::truthy(ev.get("context_only")) {
                    out.push(entry(json!({"kind": "shared", "text": text})));
                } else {
                    out.push(entry(json!({"kind": "user", "text": user_text(&text), "queued": py::truthy(ev.get("queued")),
                                          "images": ev.get("images").and_then(py::int_of).unwrap_or(0),
                                          "ts": ev.get("ts").cloned().unwrap_or(Value::Null)})));
                }
            }
            "assistant" => {
                let text = py::str_of(ev.get("text").or(Some(&json!(""))));
                let cut = text.chars().count() == OLD_TEXT_CUT;
                let whole = if cut { known.get(&format!("text:{text}")).and_then(Value::as_str).map(str::to_string) } else { None };
                out.push(entry(json!({"kind": "assistant", "partial": cut && whole.is_none(),
                                      "text": whole.unwrap_or(text), "ts": ev.get("ts").cloned().unwrap_or(Value::Null)})));
                // key order as upstream: kind, text, partial, ts
                if let Some(last) = out.last_mut() {
                    let partial = last.shift_remove("partial").unwrap_or(Value::Null);
                    let ts = last.shift_remove("ts").unwrap_or(Value::Null);
                    last.insert("partial".into(), partial);
                    last.insert("ts".into(), ts);
                }
            }
            "tool_call" => {
                if let Some(p) = pending.take() {
                    out.push(p);
                }
                let a = args(&py::str_or_empty(ev.get("args")), &known);
                if ev.get("tool").and_then(Value::as_str) == Some("finish") {
                    out.push(entry(json!({"kind": "finish", "summary": py::str_of(a.get("summary").or(Some(&json!("")))),
                                          "partial": py::truthy(a.get("_partial")),
                                          "ts": ev.get("ts").cloned().unwrap_or(Value::Null)})));
                } else {
                    pending = Some(entry(json!({"kind": py::str_of(ev.get("tool")), "args": a, "result": null})));
                }
            }
            "tool_result" => {
                let same = pending.as_ref().is_some_and(|p| p.get("kind") == ev.get("tool").or(Some(&Value::Null)));
                if same && let Some(mut p) = pending.take() {
                    p.insert("result".into(), Value::Object(ev.clone()));
                    out.push(p);
                }
            }
            "transcript_edit" => {
                let mut e = Obj::new();
                e.insert("kind".into(), json!("edit"));
                e.insert("you".into(), json!(ev.get("when").and_then(Value::as_str) == Some("between turns")));
                for (to, from) in [("before", "items_before"), ("after", "items_after"), ("tokens_before", "tokens_before"),
                                   ("tokens_after_est", "tokens_after_est"), ("images_before", "images_before"),
                                   ("images_after", "images_after"), ("viewed", "viewed")] {
                    e.insert(to.into(), ev.get(from).cloned().unwrap_or(Value::Null));
                }
                out.push(e);
            }
            "compaction" | "compaction_failed" => {
                let mut e = Obj::new();
                e.insert("kind".into(), json!(kind));
                e.extend(pick(&ev, &["tokens_before", "estimated_tokens_after", "error", "archive"]));
                out.push(e);
            }
            "interrupt" => out.push(entry(json!({"kind": "interrupt", "ts": ev.get("ts").cloned().unwrap_or(Value::Null)}))),
            "reasoning" => out.push(entry(json!({"kind": "reasoning", "text": py::str_of(ev.get("text").or(Some(&json!("")))),
                                                 "ts": ev.get("ts").cloned().unwrap_or(Value::Null)}))),
            "changes" => out.push(entry(json!({"kind": "changes",
                                               "files": if py::truthy(ev.get("files")) { ev["files"].clone() } else { json!([]) },
                                               "commit": ev.get("commit").cloned().unwrap_or(Value::Null),
                                               "to": ev.get("to").cloned().unwrap_or(Value::Null)}))),
            "rewind" => out.push(entry(json!({"kind": "rewind", "users": ev.get("users").cloned().unwrap_or(Value::Null)}))),
            "refusal" => out.push(entry(json!({"kind": "refusal", "details": ev.get("details").cloned().unwrap_or(Value::Null)}))),
            "turn_end" => out.push(entry(json!({"kind": "turn_end", "status": ev.get("status").cloned().unwrap_or(Value::Null),
                                                "summary": ev.get("summary").cloned().unwrap_or(json!("")),
                                                "ts": ev.get("ts").cloned().unwrap_or(Value::Null)}))),
            "model_call" => {
                let mut e = Obj::new();
                e.insert("kind".into(), json!("step"));
                e.extend(pick(&ev, &["model", "input_tokens", "cached_tokens", "output_tokens"]));
                out.push(e);
            }
            _ => {}
        }
    }
    if let Some(p) = pending {
        out.push(p);
    }
    out
}

fn read_lossy(path: &Path) -> Option<String> {
    std::fs::read(path).ok().map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// Python `text.split("\n", 1)[-1]`.
fn after_first_line(text: &str) -> &str {
    text.split_once('\n').map_or(text, |(_, rest)| rest)
}

/// A command's output file as the journal names it, read only when it resolves inside session `d`'s `log/outputs`
/// (F-07): an imported journal can name any file, and the export or the replay would show it. Resolving follows
/// links, so a link in `outputs` to a file elsewhere is refused too.
pub fn read_output(d: &Path, named: &str) -> Option<String> {
    let base = std::fs::canonicalize(d.join("log").join("outputs")).ok()?;
    let path = std::fs::canonicalize(named).ok()?;
    if path.starts_with(&base) { read_lossy(&path) } else { None }
}

/// The command's full output from its output file in session `d`, without the "$ command" line the file starts with.
pub fn bash_output(d: &Path, e: &Obj) -> String {
    let result = e.get("result").and_then(Value::as_object).cloned().unwrap_or_default();
    let Some(text) = read_output(d, &py::str_of(result.get("output"))) else { return String::new() };
    match e.get("args").and_then(|a| a.get("command")).and_then(Value::as_str) {
        Some(command) => {
            let prefix = format!("$ {command}\n");
            match text.strip_prefix(&prefix) {
                Some(rest) => rest.to_string(),
                None => after_first_line(&text).to_string(),
            }
        }
        None => after_first_line(&text).to_string(),
    }
}

pub fn stored_images(d: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(d.join("images")) else { return Vec::new() };
    let mut v: Vec<PathBuf> = rd.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    v.sort();
    v
}

/// Keep an attached image with the session, numbered in the order images were sent.
pub fn store_image(d: &Path, data: &[u8]) -> std::io::Result<PathBuf> {
    let folder = d.join("images");
    std::fs::create_dir_all(&folder)?;
    let ext = match emptyhand_providers::image_mime(data) {
        "image/png" => ".png",
        "image/jpeg" => ".jpg",
        "image/gif" => ".gif",
        "image/webp" => ".webp",
        _ => ".bin",
    };
    let mut number = std::fs::read_dir(&folder)?
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            e.path()
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|s| s.parse::<u64>().ok())
        })
        .max()
        .unwrap_or(0)
        + 1;
    loop {
        let path = folder.join(format!("{number:04}{ext}"));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => {
                use std::io::Write;
                f.write_all(data)?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => number += 1,
            Err(e) => return Err(e),
        }
    }
}

// ---- the notes the interface shows for context events (ui.py) ---------------------------------------------------- //

/// `f"{n / 1e6:.1f}M"`, `"…K"`, or the number.
pub fn kfmt(n: f64) -> String {
    if n >= 1e6 {
        format!("{:.1}M", n / 1e6)
    } else if n >= 1e3 {
        format!("{:.1}K", n / 1e3)
    } else {
        format!("{}", n.trunc() as i64)
    }
}

pub fn compaction_note(data: &Obj) -> String {
    if py::truthy(data.get("error")) {
        return format!("Context compaction skipped: {}", py::str_of(data.get("error")));
    }
    let head = if py::truthy(data.get("fallback")) {
        "Context nearly full, compacted as a fallback"
    } else {
        "Context compacted"
    };
    let int = |k: &str| data.get(k).filter(|v| py::truthy(Some(v))).and_then(py::int_of).unwrap_or(0);
    format!(
        "{head}: {} → ~{} tokens; original transcript archived",
        py::commas(int("tokens_before")),
        py::commas(int("estimated_tokens_after"))
    )
}

/// What a context edit did, in tokens ("48.2K → ≈9.6K tokens (-80%)"), or in items before any usage was reported.
pub fn edit_note(data: &Obj) -> String {
    let t0 = data.get("tokens_before").filter(|v| py::truthy(Some(v))).and_then(py::int_of).unwrap_or(0);
    let t1 = data.get("tokens_after_est").filter(|v| !v.is_null()).and_then(py::float_of);
    let mut note = match t1 {
        Some(t1) if t0 != 0 => {
            format!("{} → ≈{} tokens ({:+.0}%)", kfmt(t0 as f64), kfmt(t1), 100.0 * (t1 - t0 as f64) / t0 as f64)
        }
        _ => format!("{} → {} items", py::str_of(data.get("before")), py::str_of(data.get("after"))),
    };
    let int = |k: &str| data.get(k).filter(|v| py::truthy(Some(v))).and_then(py::int_of).unwrap_or(0);
    let images = int("images_after") - int("images_before");
    if images != 0 {
        note.push_str(&format!(" · {images:+} image{}", if images.abs() != 1 { "s" } else { "" }));
    }
    note
}

/// The images a model put into its context to view them: "2 images · 1400×954, 1400×954".
pub fn viewed_note(viewed: &[Value]) -> String {
    let sizes: Vec<String> = viewed
        .iter()
        .map(|v| {
            if py::truthy(v.get("w")) {
                format!("{}×{}", py::str_of(v.get("w")), py::str_of(v.get("h")))
            } else {
                format!("{} KB", py::str_of(v.get("kb").or(Some(&json!(0)))))
            }
        })
        .collect();
    let mut shown = sizes.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
    if sizes.len() > 3 {
        shown.push_str(&format!(", +{}", sizes.len() - 3));
    }
    format!("{} image{} · {shown}", viewed.len(), if viewed.len() != 1 { "s" } else { "" })
}

// ---- Markdown -------------------------------------------------------------------------------------------------- //

fn config_of(d: &Path) -> Obj {
    std::fs::read(d.join("config.json"))
        .ok()
        .and_then(|r| serde_json::from_slice::<Value>(&r).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

fn clip_lines(body: Vec<String>, max: usize) -> Vec<String> {
    if body.len() <= max {
        return body;
    }
    // Python: body[: max // 2] + [...] + body[-max // 2:], and -max // 2 rounds toward minus infinity
    let head = max / 2;
    let tail = max.div_ceil(2);
    let mut out: Vec<String> = body[..head].to_vec();
    out.push(format!("… {} lines …", body.len() - max));
    out.extend_from_slice(&body[body.len() - tail..]);
    out
}

/// Python `str.splitlines()` for the line ends a command's output has.
fn splitlines(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut it = text.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\n' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}' => {
                out.push(std::mem::take(&mut cur))
            }
            '\r' => {
                if it.peek() == Some(&'\n') {
                    it.next();
                }
                out.push(std::mem::take(&mut cur));
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// The whole session as Markdown, from its journal: every message, command, output, patch and context edit,
/// including what the model later removed from its own context.
pub fn export_markdown(d: &Path, max_output_lines: usize) -> String {
    let s = info(d).unwrap_or_default();
    let meta = s.get("meta").and_then(Value::as_object).cloned().unwrap_or_default();
    let cfg = config_of(d);
    let name = d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let title = if py::truthy(s.get("title")) { py::str_of(s.get("title")) } else { name.clone() };
    let provider = cfg.get("provider").map_or_else(|| "openai-responses".to_string(), |v| py::str_of(Some(v)));
    let mut out: Vec<String> = vec![
        format!("# {title}"),
        String::new(),
        format!(
            "Emptyhand session `{name}` · {} · {provider} {} · started {}",
            py::str_of(s.get("cwd")),
            py::str_of(cfg.get("model")),
            py::str_of(s.get("created"))
        ),
        String::new(),
    ];
    let fence = "````";
    let mut open_console = false;
    let known = known_calls(d);
    for ev in journal(d) {
        let kind = py::str_of(ev.get("kind"));
        if open_console && matches!(kind.as_str(), "user" | "assistant" | "tool_call" | "transcript_edit" | "interrupt")
        {
            out.extend([fence.to_string(), String::new()]);
            open_console = false;
        }
        match kind.as_str() {
            "user" if !py::truthy(ev.get("context_only")) => {
                let text = user_text(&py::str_of(ev.get("text").or(Some(&json!("")))));
                let head = format!(
                    "## You{}",
                    if py::truthy(ev.get("queued")) { " (queued while the model worked)" } else { "" }
                );
                out.extend([head, String::new(), text, String::new()]);
            }
            "user" => out.extend([
                "## You (shared)".to_string(),
                String::new(),
                format!("{fence}text"),
                py::str_of(ev.get("text").or(Some(&json!("")))),
                fence.to_string(),
                String::new(),
            ]),
            "assistant" if py::truthy(ev.get("text")) => {
                out.extend(["## Model".to_string(), String::new(), py::str_of(ev.get("text")), String::new()]);
            }
            "tool_call" => {
                let a = args(&py::str_or_empty(ev.get("args")), &known);
                match ev.get("tool").and_then(Value::as_str) {
                    Some("bash") => {
                        out.extend([
                            format!("{fence}console"),
                            format!("$ {}", py::str_of(a.get("command").or(Some(&json!(""))))),
                        ]);
                        open_console = true;
                    }
                    Some("apply_patch") => out.extend([
                        format!("{fence}diff"),
                        py::str_of(a.get("patch").or(Some(&json!("")))).trim().to_string(),
                        fence.to_string(),
                        String::new(),
                    ]),
                    Some("finish") => out.extend([
                        format!("**Finished:** {}", py::str_of(a.get("summary").or(Some(&json!(""))))),
                        String::new(),
                    ]),
                    _ => out.extend([
                        format!("`{}` {}", py::str_of(ev.get("tool")), py::dumps(&Value::Object(a), true)),
                        String::new(),
                    ]),
                }
            }
            "tool_result" if ev.get("tool").and_then(Value::as_str) == Some("bash") => {
                if !open_console {
                    out.push(format!("{fence}console"));
                }
                let text = read_output(d, &py::str_of(ev.get("output")))
                    .map(|t| after_first_line(&t).to_string())
                    .unwrap_or_default();
                let body = clip_lines(splitlines(text.trim_end_matches('\n')), max_output_lines);
                let status = if py::truthy(ev.get("killed")) {
                    "killed (timeout)".to_string()
                } else {
                    format!("exit {}", py::str_of(ev.get("exit_code")))
                };
                out.extend(body);
                out.extend([
                    format!("[{status}, {}s]", py::str_of(ev.get("duration_s"))),
                    fence.to_string(),
                    String::new(),
                ]);
                open_console = false;
            }
            "transcript_edit" if py::truthy(ev.get("viewed")) => {
                let viewed = ev.get("viewed").and_then(Value::as_array).cloned().unwrap_or_default();
                out.extend([format!("> ◉ The model viewed {}", viewed_note(&viewed)), String::new()]);
            }
            "transcript_edit" => {
                let who = if ev.get("when").and_then(Value::as_str) == Some("between turns") {
                    "You edited"
                } else {
                    "The model edited"
                };
                let mut data = ev.clone();
                data.insert("before".into(), ev.get("items_before").cloned().unwrap_or(Value::Null));
                data.insert("after".into(), ev.get("items_after").cloned().unwrap_or(Value::Null));
                out.extend([format!("> ↺ {who} the context: {}", edit_note(&data)), String::new()]);
            }
            "interrupt" => out.extend(["> ⏹ interrupted".to_string(), String::new()]),
            _ => {}
        }
    }
    if open_console {
        out.extend([fence.to_string(), String::new()]);
    }
    if !meta.is_empty() {
        let num = |k: &str| meta.get(k).and_then(py::float_of).unwrap_or(0.0);
        let inp = num("input_tokens");
        let cached = if inp != 0.0 { 100.0 * num("cached_tokens") / inp } else { 0.0 };
        let cost = if meta.get("cost_known").is_none_or(|v| py::truthy(Some(v))) {
            format!("${:.2} at API prices", num("cost_usd"))
        } else {
            "cost unknown".into()
        };
        out.extend([
            "---".to_string(),
            String::new(),
            format!(
                "{} model calls · {} tool calls · input {} tokens ({cached:.0}% cached) · output {} · {cost}",
                py::str_of(meta.get("model_calls").or(Some(&json!(0)))),
                py::str_of(meta.get("tool_calls").or(Some(&json!(0)))),
                py::commas(inp as i64),
                py::commas(num("output_tokens") as i64)
            ),
            String::new(),
        ]);
    }
    out.join("\n")
}

// ---- HTML ------------------------------------------------------------------------------------------------------ //

const CSS: &str = include_str!("export.css");

fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            c => out.push(c),
        }
    }
    out
}

/// CommonMark with tables and strikethrough; raw HTML in the text is shown as text, never passed through.
/// Links keep only web and mail addresses (a `javascript:` or `file:` link becomes `#`); an image from anywhere but
/// the page itself becomes a link to it, so opening a saved export fetches nothing.
fn md(text: &str) -> String {
    use pulldown_cmark::{CowStr, Event, Options, Parser, Tag, TagEnd, html};
    fn safe(url: &str) -> bool {
        let u = url.trim().to_ascii_lowercase();
        u.starts_with("https://") || u.starts_with("http://") || u.starts_with("mailto:") || u.starts_with('#')
    }
    let parser = Parser::new_ext(text, Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH).map(|ev| match ev {
        Event::Html(h) | Event::InlineHtml(h) => Event::Text(h),
        Event::Start(Tag::Link { link_type, dest_url, title, id }) => {
            let dest_url = if safe(&dest_url) { dest_url } else { CowStr::Borrowed("#") };
            Event::Start(Tag::Link { link_type, dest_url, title, id })
        }
        Event::Start(Tag::Image { link_type, dest_url, title, id }) => {
            let dest_url = if safe(&dest_url) { dest_url } else { CowStr::Borrowed("#") };
            Event::Start(Tag::Link { link_type, dest_url, title, id })
        }
        Event::End(TagEnd::Image) => Event::End(TagEnd::Link),
        other => other,
    });
    let mut out = String::new();
    html::push_html(&mut out, parser);
    out
}

fn img(path: &Path) -> String {
    use base64::Engine;
    let Ok(data) = std::fs::read(path) else { return String::new() };
    let mime = emptyhand_providers::image_mime(&data);
    if mime.is_empty() || data.len() > 8_000_000 {
        return String::new();
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    format!(
        "<img class=\"att\" alt=\"{}\" src=\"data:{mime};base64,{}\">",
        esc(&name),
        base64::engine::general_purpose::STANDARD.encode(&data)
    )
}

fn tool(cls: &str, name: &str, arg: &str, side: &str, body: &str) -> String {
    format!(
        "<details class=\"tool {cls}\"><summary><span class=\"dot\">●</span><span class=\"name\">{}</span>\
             <span class=\"arg\">{}</span><span class=\"side\">{}</span></summary><div class=\"body\">{body}</div></details>",
        esc(name),
        esc(arg),
        esc(side)
    )
}

fn diff(patch: &str) -> String {
    let rows: String = patch
        .lines()
        .filter(|l| *l != "*** Begin Patch" && *l != "*** End Patch")
        .map(|line| {
            let cls = if line.starts_with("***") || line.starts_with("@@") {
                "f"
            } else if line.starts_with('+') {
                "a"
            } else if line.starts_with('-') {
                "d"
            } else {
                ""
            };
            format!("<div class=\"{cls}\">{}</div>", if line.is_empty() { " ".to_string() } else { esc(line) })
        })
        .collect();
    format!("<div class=\"diff\">{rows}</div>")
}

/// The session as one self-contained web page.
pub fn export_html(d: &Path) -> String {
    let s = info(d).unwrap_or_default();
    let meta = s.get("meta").and_then(Value::as_object).cloned().unwrap_or_default();
    let cfg = config_of(d);
    let name = d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let title = if py::truthy(s.get("title")) { py::str_of(s.get("title")) } else { name.clone() };
    let mut images = stored_images(d).into_iter();
    let cwd = PathBuf::from(if py::truthy(s.get("cwd")) { py::str_of(s.get("cwd")) } else { "/".into() });
    let rel = |path: &str| -> String {
        let p = Path::new(path);
        match p.strip_prefix(&cwd) {
            Ok(r) if p.is_absolute() => r.to_string_lossy().replace('\\', "/"),
            _ => path.to_string(),
        }
    };
    let mut out: Vec<String> = Vec::new();
    for e in timeline(d) {
        let k = py::str_of(e.get("kind"));
        let ev_args = e.get("args").and_then(Value::as_object).cloned().unwrap_or_default();
        let r = e.get("result").and_then(Value::as_object).cloned();
        match k.as_str() {
            "user" => {
                let n = e.get("images").and_then(py::int_of).unwrap_or(0).max(0) as usize;
                let pics: String = (0..n).filter_map(|_| images.next()).map(|p| img(&p)).collect();
                let label =
                    format!("You{}", if py::truthy(e.get("queued")) { " · sent while the model worked" } else { "" });
                out.push(format!(
                    "<div class=\"entry\"><div class=\"label\">{label}</div><div class=\"you\">{}</div>{pics}</div>",
                    esc(&py::str_of(e.get("text")))
                ));
            }
            "shared" => out.push(format!(
                "<div class=\"entry\"><div class=\"label\">You · shared output</div><pre class=\"out\">{}</pre></div>",
                esc(&py::str_of(e.get("text")))
            )),
            "assistant" => out.push(format!("<div class=\"entry reply\">{}</div>", md(&py::str_of(e.get("text"))))),
            "bash" => {
                let command = py::str_or_empty(
                    ev_args.get("command").filter(|v| py::truthy(Some(v))).or(ev_args.get("_truncated")),
                );
                let ok =
                    r.as_ref().is_some_and(|r| r.get("exit_code") == Some(&json!(0)) && !py::truthy(r.get("killed")));
                let side = match &r {
                    Some(r) => {
                        let head = if py::truthy(r.get("killed")) {
                            "killed (timeout)".to_string()
                        } else {
                            format!("exit {}", py::str_of(r.get("exit_code")))
                        };
                        let dur = r
                            .get("duration_s")
                            .filter(|v| !v.is_null())
                            .map(|v| format!(" · {}s", py::str_of(Some(v))))
                            .unwrap_or_default();
                        head + &dur
                    }
                    None => "interrupted".into(),
                };
                let mut lines = splitlines(bash_output(d, &e).trim_end_matches('\n'));
                if lines.len() > MAX_OUTPUT_LINES {
                    let half = MAX_OUTPUT_LINES / 2;
                    let n = lines.len();
                    let mut v = lines[..half].to_vec();
                    v.push(format!("… {} lines …", n - MAX_OUTPUT_LINES));
                    v.extend_from_slice(&lines[n - half..]);
                    lines = v;
                }
                let body = format!(
                    "<pre class=\"out\"><code>$ {}</code></pre>{}",
                    esc(&command),
                    if lines.is_empty() {
                        String::new()
                    } else {
                        format!("<pre class=\"out\">{}</pre>", esc(&lines.join("\n")))
                    }
                );
                let first = command.lines().next().unwrap_or("");
                out.push(format!(
                    "<div class=\"entry\">{}</div>",
                    tool(if ok { "" } else { "bad" }, "Bash", first, &side, &body)
                ));
            }
            "apply_patch" => {
                let r = r.unwrap_or_default();
                let patch = py::str_or_empty(
                    ev_args.get("patch").filter(|v| py::truthy(Some(v))).or(ev_args.get("_truncated")),
                );
                let files: Vec<String> = match r.get("files").and_then(Value::as_array).filter(|a| !a.is_empty()) {
                    Some(f) => f.iter().map(|v| py::str_of(Some(v))).collect(),
                    None => patch
                        .lines()
                        .filter(|l| {
                            l.starts_with("*** Update File:")
                                || l.starts_with("*** Add File:")
                                || l.starts_with("*** Delete File:")
                        })
                        .filter_map(|l| l.split_once(':').map(|(_, f)| f.trim().to_string()))
                        .collect(),
                };
                let adds = patch.lines().filter(|l| l.starts_with('+')).count();
                let dels = patch.lines().filter(|l| l.starts_with('-')).count();
                let ok = r.get("ok") != Some(&json!(false));
                let body = diff(&patch)
                    + &if ok {
                        String::new()
                    } else {
                        format!("<pre class=\"out\">{}</pre>", esc(&py::str_or_empty(r.get("error"))))
                    };
                let names: Vec<String> = files.iter().map(|f| rel(f)).collect();
                out.push(format!(
                    "<div class=\"entry\">{}</div>",
                    tool(if ok { "" } else { "bad" }, "Edit", &names.join(", "), &format!("+{adds} −{dels}"), &body)
                ));
            }
            "view_image" => {
                let r = r.unwrap_or_default();
                let path = py::str_or_empty(r.get("path").filter(|v| py::truthy(Some(v))).or(ev_args.get("path")));
                let ok = r.get("ok") != Some(&json!(false));
                let body = if ok { img(Path::new(&path)) } else { String::new() };
                out.push(format!(
                    "<div class=\"entry\">{}</div>",
                    tool(if ok { "" } else { "bad" }, "View", &rel(&path), "", &body)
                ));
            }
            "finish" => {
                let cut = if py::truthy(e.get("partial")) {
                    "<p class=\"note\">… the rest of this reply was not kept in the log</p>"
                } else {
                    ""
                };
                out.push(format!("<div class=\"entry done reply\">{}{cut}</div>", md(&py::str_of(e.get("summary")))));
            }
            "edit" if py::truthy(e.get("viewed")) => {
                let viewed = e.get("viewed").and_then(Value::as_array).cloned().unwrap_or_default();
                out.push(format!("<div class=\"entry\">{}</div>", tool("", "View", &viewed_note(&viewed), "", "")));
            }
            "edit" => {
                let who =
                    if py::truthy(e.get("you")) { "You edited the context" } else { "The model edited its context" };
                out.push(format!("<div class=\"note\">✂ {who}: {}</div>", esc(&edit_note(&e))));
            }
            "compaction" | "compaction_failed" => {
                out.push(format!("<div class=\"note\">{}</div>", esc(&compaction_note(&e))))
            }
            "interrupt" => out.push("<div class=\"note\">Interrupted</div>".into()),
            "refusal" => out.push("<div class=\"note\">The model declined to continue</div>".into()),
            _ => {}
        }
    }
    let mut stats: Vec<(String, String)> = Vec::new();
    if !meta.is_empty() {
        let num = |k: &str| meta.get(k).and_then(py::float_of).unwrap_or(0.0);
        let inp = num("input_tokens");
        let cached = if inp != 0.0 { format!("{:.0}%", 100.0 * num("cached_tokens") / inp) } else { "–".into() };
        let chatgpt = meta.get("auth").and_then(Value::as_str) == Some("chatgpt");
        let cost = if meta.get("cost_known").is_none_or(|v| py::truthy(Some(v))) {
            format!("{}${:.2}", if chatgpt { "≈" } else { "" }, num("cost_usd"))
        } else {
            "unknown".into()
        };
        stats = vec![
            ("Model calls".into(), py::str_of(meta.get("model_calls").or(Some(&json!(0))))),
            ("Tool calls".into(), py::str_of(meta.get("tool_calls").or(Some(&json!(0))))),
            ("Input tokens".into(), py::commas(inp as i64)),
            ("Cached".into(), cached),
            ("Output tokens".into(), py::commas(num("output_tokens") as i64)),
            (if chatgpt { "Cost at API prices" } else { "Cost" }.into(), cost),
            ("Context edits".into(), py::str_of(meta.get("transcript_edits").or(Some(&json!(0))))),
        ];
    }
    let started: String = py::str_or_empty(s.get("created")).replace('T', " ").chars().take(16).collect();
    let head = format!(
        "<header><h1>{}</h1><div class=\"meta\">{} · {} · {} · started {}</div></header><div class=\"stats\">{}</div>",
        esc(&title),
        esc(&py::str_or_empty(cfg.get("model"))),
        esc(&py::str_or_empty(cfg.get("reasoning_effort"))),
        esc(&py::str_or_empty(s.get("cwd"))),
        esc(&started),
        stats.iter().map(|(k, v)| format!("<div class=\"stat\"><b>{}</b>{}</div>", esc(v), esc(k))).collect::<String>()
    );
    let when = jiff::ZonedDateTime::now().strftime("%Y-%m-%d %H:%M").to_string();
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
             <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
             <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src data:; style-src 'unsafe-inline'\">\
             <title>{} · Emptyhand</title><style>{CSS}</style></head><body><main>{head}{}\
             <footer>Exported from Emptyhand {} on {when} · session {}</footer></main></body></html>\n",
        esc(&title),
        out.join("\n"),
        emptyhand_core::VERSION,
        esc(&name)
    )
}

#[cfg(test)]
mod tests {
    use super::md;

    /// F-04 of docs/security: a saved export opened from disk runs no link scheme but the web's and fetches nothing.
    #[test]
    fn links_keep_web_addresses_and_images_fetch_nothing() {
        let out = md(
            "[a](javascript:alert(1)) [b](https://example.com/x) [c](file:///etc/passwd) ![beacon](https://t.example/p.gif)",
        );
        assert!(!out.contains("javascript:"), "{out}");
        assert!(!out.contains("file:"), "{out}");
        assert!(out.contains("href=\"https://example.com/x\""), "{out}");
        assert!(!out.contains("<img"), "a remote image becomes a link: {out}");
        assert!(out.contains("href=\"https://t.example/p.gif\""), "{out}");
        assert!(md("<script>x</script>").contains("&lt;script&gt;"), "raw HTML stays text");
    }
}
