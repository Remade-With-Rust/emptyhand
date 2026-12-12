//! Claude through the Anthropic Messages API. The transcript is the `messages` list: assistant turns are kept exactly
//! as returned, thinking blocks and signatures included.
//!
//! Upstream drives the API through the official `anthropic` SDK; this is the same wire, written out: the SDK's
//! `POST /v1/messages?beta=true` with its body key order, its event stream assembled into a message the way the SDK
//! assembles it (block fields in its order), its error mapping (an `error` event is a status error with status 200),
//! and its Vertex AI form (the model in the path, `anthropic_version` in the body, a bearer token).

use emptyhand_api::py::{self, truthy};
use emptyhand_api::{ANTHROPIC, Call, Obj, Provider, Request, SendError, Value, Wire, json};

use crate::sse::SseReader;
use crate::util::{self, Posted, deployment};

/// `max_output_tokens` null = the model's maximum.
pub const MAX_TOKENS: i64 = 128000;
/// The API's limit per request, the top-level automatic breakpoint included.
pub const CACHE_BREAKPOINTS: usize = 4;
/// Models that take mid-conversation system messages; the others get harness notes as user text.
const SYSTEM_MESSAGES: &[&str] = &[
    "claude-opus-5-5",
    "claude-opus-5",
    "claude-opus-4-8",
    "claude-sonnet-5-5",
    "claude-haiku-5-5",
    "claude-fable-5-2",
    "claude-fable-5-1",
    "claude-fable-5",
    "claude-mythos",
];
const NO_ADAPTIVE_THINKING: &[&str] = &[
    "claude-haiku-4-5",
    "claude-sonnet-4-5",
    "claude-opus-4-5",
    "claude-opus-4-1",
    "claude-opus-4-0",
    "claude-sonnet-4-0",
    "claude-3",
];
const ANTHROPIC_VERSION: &str = "2023-06-01";
const VERTEX_VERSION: &str = "vertex-2023-10-16";

#[derive(Default)]
pub struct Anthropic;

/// Set `key` on a content block that is an object. A hostile stream can start a block that is a string or a number;
/// `block[key] = ..` would panic on one, so a delta to it is dropped (P8).
fn set_field(block: &mut Value, key: &str, v: Value) {
    if let Value::Object(m) = block {
        m.insert(key.into(), v);
    }
}

fn kind(v: &Value) -> Option<&str> {
    py::get(v, "type").and_then(Value::as_str)
}

/// The Claude model name inside a gateway's (my-gateway-claude-opus-5-5 -> claude-opus-5-5).
pub fn claude_name(model: &str) -> &str {
    model.find("claude-").map_or(model, |i| &model[i..])
}

/// Whether the model takes mid-conversation system messages.
pub fn takes_system(model: &str) -> bool {
    let name = claude_name(model).to_lowercase();
    if SYSTEM_MESSAGES.iter().any(|p| name.starts_with(p)) {
        return true;
    }
    // ^claude-(?:opus|sonnet|haiku|fable)-(?:[6-9]|\d{2,})
    for family in ["claude-opus-", "claude-sonnet-", "claude-haiku-", "claude-fable-"] {
        if let Some(rest) = name.strip_prefix(family) {
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            return digits.len() >= 2 || digits.chars().next().is_some_and(|c| ('6'..='9').contains(&c));
        }
    }
    false
}

fn old_model(model: &str) -> bool {
    let name = claude_name(model);
    NO_ADAPTIVE_THINKING.iter().any(|p| name.starts_with(p))
}

/// (media type, base64 data) from a data: URL.
pub fn data_url(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("data:")?;
    let (head, data) = rest.split_once(";base64,")?;
    Some((head.to_string(), data.to_string()))
}

/// A Vertex AI location address: (root, project, location).
fn vertex(base: &str) -> Option<(String, String, String)> {
    // (?P<root>https?://[^/]+/v1)/projects/(?P<project>[^/]+)/locations/(?P<location>[^/]+)/?  (fullmatch)
    let scheme_end = if base.starts_with("https://") {
        8
    } else if base.starts_with("http://") {
        7
    } else {
        return None;
    };
    let host_end = scheme_end + base[scheme_end..].find('/')?;
    if host_end == scheme_end {
        return None;
    }
    let rest = base[host_end..].strip_prefix("/v1/projects/")?;
    let (project, rest) = rest.split_once('/')?;
    let rest = rest.strip_prefix("locations/")?;
    let location = rest.strip_suffix('/').unwrap_or(rest);
    if project.is_empty() || location.is_empty() || location.contains('/') {
        return None;
    }
    Some((format!("{}/v1", &base[..host_end]), project.to_string(), location.to_string()))
}

/// A content block with its null fields left out.
fn clean_block(b: &Value) -> Value {
    match b {
        Value::Object(o) => {
            Value::Object(o.iter().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k.clone(), v.clone())).collect())
        }
        other => other.clone(),
    }
}

/// *items* with a prompt-cache breakpoint on the last content block of each item in *points*.
pub fn mark_cache_points(items: &[Value], points: &[usize]) -> Vec<Value> {
    let mut out = items.to_vec();
    for &i in points {
        if let Some(Value::Array(content)) = out.get_mut(i).and_then(|m| m.get_mut("content"))
            && let Some(Value::Object(last)) = content.last_mut()
        {
            last.insert("cache_control".into(), json!({"type": "ephemeral"}));
        }
    }
    out
}

impl Anthropic {
    /// Messages that get an explicit prompt-cache breakpoint: where each of the last three requests ended.
    pub fn cache_points(ends: &[usize], messages: &[Value]) -> Vec<usize> {
        let cacheable = |m: &Value| -> bool {
            let Some(Value::Array(c)) = m.get("content") else { return false };
            if !matches!(m.get("role").and_then(Value::as_str), Some("user" | "assistant")) || c.is_empty() {
                return false;
            }
            let last = &c[c.len() - 1];
            last.is_object()
                && !matches!(kind(last), Some("thinking" | "redacted_thinking"))
                && !(kind(last) == Some("text") && !truthy(last.get("text")))
                && last.get("cache_control").is_none()
        };
        let used: usize = messages
            .iter()
            .filter_map(|m| m.get("content").and_then(Value::as_array))
            .flat_map(|c| c.iter())
            .filter(|b| b.get("cache_control").is_some())
            .count();
        let mut sorted: Vec<usize> = ends.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        let mut points: Vec<usize> = Vec::new();
        for &end in sorted.iter().rev() {
            if points.len() as i64 >= CACHE_BREAKPOINTS as i64 - 1 - used as i64 {
                break;
            }
            let mut i = (end as i64 - 1).min(messages.len() as i64 - 2);
            while i >= 0 && !cacheable(&messages[i as usize]) {
                i -= 1;
            }
            if i >= 0 && !points.contains(&(i as usize)) {
                points.push(i as usize);
            }
        }
        points.sort_unstable();
        points
    }

    /// What of the transcript can go out: no thinking block without its signature, no redacted thinking without
    /// data, no empty text, no message left with no content.
    pub fn sendable(items: &[Value]) -> Vec<Value> {
        let ok = |b: &Value| -> bool {
            if !b.is_object() {
                return true;
            }
            match kind(b) {
                Some("thinking") => truthy(b.get("signature")),
                Some("redacted_thinking") => truthy(b.get("data")),
                Some("text") => truthy(b.get("text")),
                _ => true,
            }
        };
        let mut out = Vec::new();
        for m in items {
            match m.get("content") {
                Some(Value::Array(c)) => {
                    let kept: Vec<Value> = c.iter().filter(|b| ok(b)).cloned().collect();
                    if kept.is_empty() {
                        continue;
                    }
                    if kept.len() == c.len() {
                        out.push(m.clone());
                    } else {
                        let mut m = m.clone();
                        m["content"] = Value::Array(kept);
                        out.push(m);
                    }
                }
                c if !truthy(c) => {}
                _ => out.push(m.clone()),
            }
        }
        out
    }

    /// Consecutive user messages made only of tool results go out as one; the transcript keeps one per result.
    pub fn joined_results(messages: Vec<Value>) -> Vec<Value> {
        let results = |m: &Value| -> bool {
            m.get("role").and_then(Value::as_str) == Some("user")
                && m.get("content")
                    .and_then(Value::as_array)
                    .is_some_and(|c| !c.is_empty() && c.iter().all(|b| b.is_object() && kind(b) == Some("tool_result")))
        };
        let mut out: Vec<Value> = Vec::new();
        for m in messages {
            if let Some(prev) = out.last_mut()
                && results(&m)
                && results(prev)
            {
                let mut joined = prev.clone();
                if let (Some(Value::Array(a)), Some(Value::Array(b))) = (joined.get_mut("content"), m.get("content")) {
                    a.extend(b.iter().cloned());
                }
                *prev = joined;
                continue;
            }
            out.push(m);
        }
        out
    }

    pub fn tools(specs: &[Value]) -> Vec<Value> {
        specs
            .iter()
            .map(|t| {
                json!({"name": t["name"], "description": t["description"], "input_schema": t["parameters"],
                                    "eager_input_streaming": true})
            })
            .collect()
    }

    fn valid_image_source(source: Option<&Value>) -> bool {
        let Some(Value::Object(s)) = source else { return false };
        if s.get("type").and_then(Value::as_str) == Some("url") {
            return s.get("url").and_then(Value::as_str).is_some_and(|u| !u.is_empty());
        }
        s.get("type").and_then(Value::as_str) == Some("base64")
            && matches!(
                s.get("media_type").and_then(Value::as_str),
                Some("image/png" | "image/jpeg" | "image/gif" | "image/webp")
            )
            && s.get("data").and_then(Value::as_str).is_some_and(|d| !d.is_empty())
    }

    /// Resolve local image blocks only on the wire, so a bad attachment cannot poison later turns.
    pub fn materialize_images(items: &[Value], workdir: &str) -> Vec<Value> {
        fn image(block: &Value, workdir: &str) -> Value {
            if Anthropic::valid_image_source(block.get("source")) {
                return block.clone();
            }
            let cache = block.get("cache_control").cloned();
            let unavailable = |reason: String| {
                let mut b = json!({"type": "text", "text": format!("[harness] image not sent: {reason}")});
                if let Some(c) = &cache {
                    b["cache_control"] = c.clone();
                }
                b
            };
            let raw = match block.get("path") {
                Some(Value::String(s)) if !s.is_empty() => s.clone(),
                _ => return unavailable("missing or invalid source and no local image path.".into()),
            };
            if raw.contains('\0') {
                return unavailable("local image path contains a NUL byte.".into());
            }
            let shown = py_repr(&raw);
            let mut path = std::path::PathBuf::from(&raw);
            if let Some(rest) = raw.strip_prefix("~/")
                && let Some(home) = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            {
                path = std::path::PathBuf::from(home).join(rest);
            }
            if !path.is_absolute() {
                path = std::path::Path::new(workdir).join(path);
            }
            if !path.is_file() {
                return unavailable(format!("{shown} does not exist or is not a regular file."));
            }
            let data = match std::fs::read(&path) {
                Ok(d) => d,
                Err(e) => return unavailable(format!("could not read {shown}: {e}")),
            };
            let mime = crate::util::image_mime(&data[..data.len().min(12)]);
            if mime.is_empty() {
                return unavailable(format!("{shown} is not a supported PNG, JPEG, GIF or WEBP image."));
            }
            use base64::Engine;
            let mut b = json!({"type": "image", "source": {"type": "base64", "media_type": mime,
                               "data": base64::engine::general_purpose::STANDARD.encode(&data)}});
            if let Some(c) = cache {
                b["cache_control"] = c;
            }
            b
        }
        fn content(blocks: &[Value], workdir: &str) -> Vec<Value> {
            blocks
                .iter()
                .map(|b| {
                    if b.is_object() && kind(b) == Some("image") {
                        image(b, workdir)
                    } else if b.is_object()
                        && kind(b) == Some("tool_result")
                        && b.get("content").is_some_and(Value::is_array)
                    {
                        let mut b = b.clone();
                        let inner = content(b["content"].as_array().map_or(&[][..], Vec::as_slice), workdir);
                        b["content"] = Value::Array(inner);
                        b
                    } else {
                        b.clone()
                    }
                })
                .collect()
        }
        items
            .iter()
            .map(|m| match m.get("content") {
                Some(Value::Array(c)) => {
                    let mut m = m.clone();
                    m["content"] = Value::Array(content(c, workdir));
                    m
                }
                _ => m.clone(),
            })
            .collect()
    }

    /// The request parameters, in upstream's order (what the call trace records).
    pub fn params(req: &Request<'_>) -> Obj {
        let cfg = req.cfg;
        let model = py::str_of(cfg.get("model"));
        let old = old_model(&model);
        let max_tokens = cfg
            .get("max_output_tokens")
            .filter(|v| truthy(Some(v)))
            .and_then(py::int_of)
            .unwrap_or(if old { 64000 } else { MAX_TOKENS });
        let workdir = if truthy(cfg.get("workdir")) { py::str_of(cfg.get("workdir")) } else { "/app".into() };
        let messages = Self::materialize_images(&Self::joined_results(Self::sendable(req.items)), &workdir);
        let system = takes_system(&model);
        let n = messages.len();
        // A system message must precede an assistant message or end the list; one that does not, and every one on a
        // model that takes none, goes as user text on the wire.
        let messages: Vec<Value> = messages
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let is_system = m.get("role").and_then(Value::as_str) == Some("system");
                let placed =
                    system && (i + 1 == n || messages[i + 1].get("role").and_then(Value::as_str) == Some("assistant"));
                if is_system && !placed {
                    let mut m = m.clone();
                    m["role"] = json!("user");
                    m
                } else {
                    m.clone()
                }
            })
            .collect();
        let mut p = Obj::new();
        p.insert("model".into(), json!(deployment(cfg.get("model"), cfg.get("accounts"))));
        p.insert("max_tokens".into(), json!(max_tokens));
        p.insert("system".into(), json!(req.prompt));
        p.insert("messages".into(), Value::Array(messages));
        p.insert("tools".into(), Value::Array(Self::tools(req.tools)));
        p.insert("cache_control".into(), json!({"type": "ephemeral"}));
        let effort =
            if truthy(cfg.get("reasoning_effort")) { py::str_of(cfg.get("reasoning_effort")) } else { "medium".into() };
        if !old && (effort == "none" || effort == "off") {
            p.insert("thinking".into(), json!({"type": "disabled"}));
        } else if !old {
            let mut thinking = json!({"type": "adaptive"});
            if truthy(cfg.get("reasoning_summary")) {
                thinking["display"] = json!("summarized");
            }
            p.insert("thinking".into(), thinking);
            p.insert("output_config".into(), json!({"effort": effort}));
        }
        if cfg.get("parallel_tool_calls").is_some_and(|v| !v.is_null()) && !truthy(cfg.get("parallel_tool_calls")) {
            p.insert("tool_choice".into(), json!({"type": "auto", "disable_parallel_tool_use": true}));
        }
        p
    }

    /// The body as the SDK sends it: its parameter order, `stream` last.
    fn wire_body(params: &Obj, messages: Vec<Value>, google: bool) -> Value {
        const ORDER: &[&str] = &[
            "max_tokens",
            "messages",
            "model",
            "cache_control",
            "output_config",
            "system",
            "thinking",
            "tools",
            "tool_choice",
        ];
        let mut body = Obj::new();
        for k in ORDER {
            if *k == "messages" {
                body.insert("messages".into(), Value::Array(messages.clone()));
            } else if let Some(v) = params.get(*k) {
                body.insert((*k).into(), v.clone());
            }
        }
        body.insert("stream".into(), json!(true));
        if google {
            body.shift_remove("model");
            body.insert("anthropic_version".into(), json!(VERTEX_VERSION));
        }
        Value::Object(body)
    }

    /// Assemble the event stream into a message, as the SDK's MessageStream does, relaying display events.
    fn read_stream(r: &mut SseReader<'_>, wire: &mut dyn Wire) -> Result<Obj, SendError> {
        let mut msg = Obj::new();
        let mut blocks: Vec<Value> = Vec::new();
        let mut json_bufs: Vec<String> = Vec::new();
        let mut kinds: Vec<String> = Vec::new();
        let cancel = |wire: &dyn Wire| if wire.cancel().is_set() { Err(SendError::Cancelled) } else { Ok(()) };
        while let Some((event, data)) = r.next_event()? {
            let Ok(ev) = serde_json::from_str::<Value>(&data) else { continue };
            let t = event.unwrap_or_else(|| py::str_or_empty(ev.get("type")));
            match t.as_str() {
                "message_start" => {
                    if let Some(Value::Object(m)) = ev.get("message") {
                        msg = m.clone();
                    }
                }
                "content_block_start" => {
                    let block = ev.get("content_block").cloned().unwrap_or(Value::Null);
                    let k = py::str_or_empty(block.get("type"));
                    if k == "thinking" {
                        wire.on_stream("response.reasoning_summary_part.added", &json!({}))?;
                    }
                    kinds.push(k);
                    blocks.push(block);
                    json_bufs.push(String::new());
                }
                "content_block_delta" => {
                    let i = ev.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                    let d = ev.get("delta").cloned().unwrap_or(Value::Null);
                    if i < blocks.len() {
                        match kind(&d) {
                            Some("text_delta") => {
                                let add = py::str_or_empty(d.get("text"));
                                let cur = py::str_or_empty(blocks[i].get("text"));
                                set_field(&mut blocks[i], "text", json!(cur + &add));
                            }
                            Some("thinking_delta") => {
                                let add = py::str_or_empty(d.get("thinking"));
                                let cur = py::str_or_empty(blocks[i].get("thinking"));
                                set_field(&mut blocks[i], "thinking", json!(cur + &add));
                            }
                            Some("signature_delta") => set_field(
                                &mut blocks[i],
                                "signature",
                                d.get("signature").cloned().unwrap_or(Value::Null),
                            ),
                            Some("input_json_delta") => json_bufs[i].push_str(&py::str_or_empty(d.get("partial_json"))),
                            _ => {}
                        }
                    }
                    match kind(&d) {
                        Some("text_delta") => {
                            wire.on_stream("response.output_text.delta", &json!({"delta": d["text"]}))?
                        }
                        Some("thinking_delta") => {
                            wire.on_stream("response.reasoning_summary_text.delta", &json!({"delta": d["thinking"]}))?
                        }
                        _ => cancel(wire)?,
                    }
                }
                "content_block_stop" => {
                    let i = ev.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                    let thinking = kinds.get(i).is_some_and(|k| k == "thinking");
                    wire.on_stream(
                        if thinking { "response.reasoning_summary_part.done" } else { "response.output_item.done" },
                        &json!({}),
                    )?;
                }
                "message_delta" => {
                    if let Some(Value::Object(d)) = ev.get("delta") {
                        for (k, v) in d {
                            msg.insert(k.clone(), v.clone());
                        }
                    }
                    if let Some(Value::Object(u)) = ev.get("usage") {
                        let mut usage = msg.get("usage").and_then(Value::as_object).cloned().unwrap_or_default();
                        for (k, v) in u {
                            if !v.is_null() {
                                usage.insert(k.clone(), v.clone());
                            }
                        }
                        msg.insert("usage".into(), Value::Object(usage));
                    }
                    cancel(wire)?;
                }
                "message_stop" => {
                    wire.on_stream("response.completed", &json!({}))?;
                }
                "error" => {
                    // The SDK raises a status error for it, with the response's own status (200).
                    return Err(SendError::Http { status: 200, body: py::dumps(&ev, true), retry_after: None });
                }
                _ => cancel(wire)?,
            }
        }
        // Blocks in the SDK's field order, tool inputs parsed.
        let content: Vec<Value> = blocks
            .into_iter()
            .zip(json_bufs)
            .map(|(b, buf)| {
                let get = |k: &str| b.get(k).cloned().unwrap_or(Value::Null);
                match kind(&b) {
                    Some("text") => json!({"citations": get("citations"), "text": get("text"), "type": "text"}),
                    Some("thinking") => {
                        json!({"signature": get("signature"), "thinking": get("thinking"), "type": "thinking"})
                    }
                    Some("redacted_thinking") => json!({"data": get("data"), "type": "redacted_thinking"}),
                    Some("tool_use") => {
                        let input = if buf.is_empty() {
                            get("input")
                        } else {
                            serde_json::from_str::<Value>(&buf).unwrap_or_else(|_| json!({}))
                        };
                        json!({"id": get("id"), "input": input, "name": get("name"), "type": "tool_use"})
                    }
                    _ => b,
                }
            })
            .collect();
        msg.insert("content".into(), Value::Array(content));
        Ok(msg)
    }
}

/// Python `repr()` of a string, for the messages upstream builds with `{raw!r}`.
fn py_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::from(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

impl Provider for Anthropic {
    fn name(&self) -> &'static str {
        ANTHROPIC
    }

    fn api_base(&self) -> &'static str {
        "https://api.anthropic.com"
    }

    fn api_key_env(&self) -> &'static str {
        "ANTHROPIC_API_KEY"
    }

    fn image_part(&self) -> &'static str {
        "an image block"
    }

    fn user(&self, parts: Vec<Value>) -> Value {
        let content: Vec<Value> = parts
            .iter()
            .map(|p| {
                if kind(p) == Some("input_image")
                    && let Some((media, data)) = data_url(&py::str_or_empty(p.get("image_url")))
                {
                    return json!({"type": "image", "source": {"type": "base64", "media_type": media, "data": data}});
                }
                json!({"type": "text", "text": p.get("text").cloned().unwrap_or(json!(""))})
            })
            .collect();
        json!({"role": "user", "content": content})
    }

    fn note(&self, text: &str) -> Value {
        json!({"role": "user", "content": [{"type": "text", "text": text}]})
    }

    /// A mid-conversation system message where the model takes one: only after a user message (one right after a
    /// system message is merged into it). Anywhere else the note is user text.
    fn add_note(&self, items: &mut Vec<Value>, text: &str, model: &str) {
        let system = takes_system(model);
        let last_role = items.last().and_then(|l| l.get("role")).and_then(Value::as_str).map(str::to_string);
        if system
            && last_role.as_deref() == Some("system")
            && let Some(Value::String(c)) = items.last_mut().and_then(|l| l.get_mut("content"))
        {
            c.push('\n');
            c.push_str(text);
            return;
        }
        if system && last_role.as_deref() == Some("user") {
            items.push(json!({"role": "system", "content": text}));
        } else {
            items.push(self.note(text));
        }
    }

    fn tool_result(&self, call_id: &Value, output: &str) -> Value {
        json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": call_id, "content": output}]})
    }

    fn digest(&self, resp: &Obj, keep_reasoning: bool) -> (Vec<Value>, Vec<Call>, String) {
        let blocks: Vec<Value> = resp
            .get("output")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .filter(|b| keep_reasoning || !matches!(kind(b), Some("thinking" | "redacted_thinking")))
            .map(clean_block)
            .collect();
        let text: String =
            blocks.iter().filter(|b| kind(b) == Some("text")).map(|b| py::str_or_empty(b.get("text"))).collect();
        let cut = matches!(resp.get("stop_reason").and_then(Value::as_str), Some("max_tokens" | "refusal"));
        let calls = blocks
            .iter()
            .filter(|b| kind(b) == Some("tool_use"))
            .map(|b| Call {
                call_id: b.get("id").cloned().unwrap_or(Value::Null),
                name: b.get("name").cloned().unwrap_or(Value::Null),
                arguments: py::dumps(b.get("input").unwrap_or(&Value::Null), true),
                invalid: cut
                    .then(|| "the response was cut off before this call was complete; it was not run".to_string()),
            })
            .collect();
        let items = if blocks.is_empty() { Vec::new() } else { vec![json!({"role": "assistant", "content": blocks})] };
        (items, calls, text)
    }

    fn open_calls(&self, items: &[Value]) -> Vec<Value> {
        let blocks_of = |role: &str| -> Vec<Value> {
            items
                .iter()
                .filter(|i| i.get("role").and_then(Value::as_str) == Some(role))
                .filter_map(|i| i.get("content").and_then(Value::as_array))
                .flat_map(|c| c.iter().cloned())
                .collect()
        };
        let answered: Vec<Value> = blocks_of("user")
            .iter()
            .filter(|b| kind(b) == Some("tool_result"))
            .map(|b| b.get("tool_use_id").cloned().unwrap_or(Value::Null))
            .collect();
        blocks_of("assistant")
            .iter()
            .filter(|b| kind(b) == Some("tool_use"))
            .map(|b| b.get("id").cloned().unwrap_or(Value::Null))
            .filter(|id| !answered.contains(id))
            .collect()
    }

    /// Missing results go in a user message right after their assistant message.
    fn pair_calls(&self, items: &mut Vec<Value>, text: &str) -> usize {
        let missing = self.open_calls(items);
        let mut added = 0;
        let mut i = 0;
        while i < items.len() {
            let ids: Vec<Value> = if items[i].get("role").and_then(Value::as_str) == Some("assistant") {
                items[i]
                    .get("content")
                    .and_then(Value::as_array)
                    .map(|c| {
                        c.iter()
                            .filter(|b| b.is_object() && kind(b) == Some("tool_use"))
                            .map(|b| b.get("id").cloned().unwrap_or(Value::Null))
                            .collect()
                    })
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let blocks: Vec<Value> = ids
                .into_iter()
                .filter(|t| missing.contains(t))
                .map(|t| json!({"type": "tool_result", "tool_use_id": t, "content": text, "is_error": true}))
                .collect();
            if !blocks.is_empty() {
                added += blocks.len();
                items.insert(i + 1, json!({"role": "user", "content": blocks}));
                i += 1;
            }
            i += 1;
        }
        added
    }

    fn strip_images(&self, items: &mut [Value]) -> usize {
        fn clean(content: &[Value], removed: &mut usize) -> Vec<Value> {
            content
                .iter()
                .map(|b| {
                    if b.is_object() && kind(b) == Some("image") {
                        *removed += 1;
                        json!({"type": "text", "text": crate::responses::IMAGE_REMOVED})
                    } else if b.is_object()
                        && kind(b) == Some("tool_result")
                        && b.get("content").is_some_and(Value::is_array)
                    {
                        let mut b = b.clone();
                        let inner = clean(b["content"].as_array().map_or(&[][..], Vec::as_slice), removed);
                        b["content"] = Value::Array(inner);
                        b
                    } else {
                        b.clone()
                    }
                })
                .collect()
        }
        let mut removed = 0;
        for it in items.iter_mut() {
            if let Some(Value::Array(c)) = it.get("content") {
                let cleaned = clean(c, &mut removed);
                it["content"] = Value::Array(cleaned);
            }
        }
        removed
    }

    fn strip_reasoning(&self, items: &mut Vec<Value>) -> usize {
        let mut removed = 0;
        for it in items.iter_mut() {
            if it.get("role").and_then(Value::as_str) == Some("assistant")
                && let Some(Value::Array(c)) = it.get_mut("content")
            {
                let before = c.len();
                c.retain(|b| !(b.is_object() && matches!(kind(b), Some("thinking" | "redacted_thinking"))));
                removed += before - c.len();
            }
        }
        removed
    }

    fn send(
        &mut self,
        req: &Request<'_>,
        wire: &mut dyn Wire,
        token: Option<&str>,
        auth_kind: &str,
    ) -> Result<Obj, SendError> {
        let cfg = req.cfg;
        let Some(token) = token.filter(|t| !t.is_empty()) else {
            let env = if truthy(cfg.get("api_key_env")) {
                py::str_of(cfg.get("api_key_env"))
            } else {
                self.api_key_env().into()
            };
            return Err(SendError::Http {
                status: 401,
                retry_after: None,
                body: py::dumps(
                    &json!({"error": {"type": "authentication_error", "message": format!("set {env}")}}),
                    true,
                ),
            });
        };
        let base = if truthy(cfg.get("api_base")) { py::str_of(cfg.get("api_base")) } else { self.api_base().into() };
        let google = auth_kind == "google";
        let params = Self::params(req);
        let messages = params.get("messages").and_then(Value::as_array).cloned().unwrap_or_default();
        let ends = req.request_ends.borrow().clone();
        let points = Self::cache_points(&ends, &messages);
        // The call trace records the parameters and the breakpoints; the SDK's own serialization goes out.
        wire.sending(&Value::Object(params.clone()), "messages", if points.is_empty() { None } else { Some(&points) });
        let marked = if points.is_empty() { messages.clone() } else { mark_cache_points(&messages, &points) };
        let body = Self::wire_body(&params, marked, google);
        let mut headers = vec![
            ("Content-Type".to_string(), "application/json".to_string()),
            ("Accept".to_string(), "application/json".to_string()),
            ("anthropic-version".to_string(), ANTHROPIC_VERSION.to_string()),
        ];
        let url = if google {
            let Some((root, project, location)) = vertex(&base) else {
                return Err(SendError::Http {
                    status: 400,
                    retry_after: None,
                    body: py::dumps(
                        &json!({"error": {"message":
                    format!("{base} is not a Vertex AI address like https://aiplatform.googleapis.com/v1/projects/<project>/locations/global")}}),
                        true,
                    ),
                });
            };
            headers.push(("Authorization".into(), format!("Bearer {token}")));
            let model = deployment(cfg.get("model"), cfg.get("accounts"));
            format!(
                "{root}/projects/{project}/locations/{location}/publishers/anthropic/models/{model}:streamRawPredict"
            )
        } else {
            headers.push(("x-api-key".into(), token.to_string()));
            format!("{}/v1/messages?beta=true", base.trim_end_matches('/'))
        };
        let out = util::post(req, wire, &url, headers, &body, &mut |r, w| Self::read_stream(r, w));
        let data = match out {
            Ok(Posted::Stream(o)) => o,
            Ok(Posted::Json(v)) => v.as_object().cloned().unwrap_or_default(),
            // The SDK's status error carries the parsed body; upstream passes on json.dumps of it.
            Err(SendError::Http { status, body, retry_after }) => {
                let body = serde_json::from_str::<Value>(&body).map(|v| py::dumps(&v, true)).unwrap_or(body);
                return Err(SendError::Http { status, body, retry_after });
            }
            Err(e) => return Err(e),
        };
        if !truthy(data.get("stop_reason")) {
            if wire.cancel().is_set() {
                return Err(SendError::Cancelled);
            }
            return Err(SendError::StreamInterrupted("the stream ended before message_stop (no stop_reason)".into()));
        }
        {
            let mut ends = req.request_ends.borrow_mut();
            ends.push(messages.len());
            let n = ends.len();
            if n > 3 {
                ends.drain(..n - 3);
            }
        }
        let u = data.get("usage").and_then(Value::as_object).cloned().unwrap_or_default();
        let int = |k: &str| u.get(k).filter(|v| truthy(Some(v))).and_then(py::int_of).unwrap_or(0);
        let (read, written) = (int("cache_read_input_tokens"), int("cache_creation_input_tokens"));
        let stop = data.get("stop_reason").cloned().unwrap_or(Value::Null);
        let stop_s = stop.as_str().unwrap_or("");
        let mut details = json!({"reason": stop});
        if truthy(data.get("stop_details")) {
            details["stop_details"] = data["stop_details"].clone();
        }
        let mut out = Obj::new();
        out.insert("output".into(), data.get("content").filter(|c| truthy(Some(c))).cloned().unwrap_or(json!([])));
        out.insert("model".into(), data.get("model").cloned().unwrap_or(Value::Null));
        out.insert("stop_reason".into(), stop.clone());
        out.insert(
            "status".into(),
            json!(if matches!(stop_s, "max_tokens" | "model_context_window_exceeded") {
                "incomplete"
            } else {
                "completed"
            }),
        );
        out.insert(
            "incomplete_details".into(),
            if matches!(stop_s, "max_tokens" | "refusal" | "model_context_window_exceeded") {
                details
            } else {
                Value::Null
            },
        );
        out.insert(
            "refusal".into(),
            if stop_s == "refusal" {
                data.get("stop_details").filter(|d| truthy(Some(d))).cloned().unwrap_or(json!({"type": "refusal"}))
            } else {
                Value::Null
            },
        );
        out.insert("input_transformations".into(), data.get("input_transformations").cloned().unwrap_or(Value::Null));
        out.insert(
            "usage".into(),
            json!({"input_tokens": int("input_tokens") + read + written,
            "input_tokens_details": {"cached_tokens": read, "cache_write_tokens": written},
            "output_tokens": int("output_tokens"), "output_tokens_details": {"reasoning_tokens": 0}}),
        );
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_messages_by_model() {
        assert!(takes_system("claude-opus-5-5"));
        assert!(takes_system("gw-claude-sonnet-5-5"));
        assert!(takes_system("claude-opus-6"));
        assert!(takes_system("claude-haiku-10"));
        assert!(!takes_system("claude-haiku-4-5"));
        assert!(!takes_system("claude-sonnet-4-5"));
    }

    #[test]
    fn vertex_addresses() {
        assert_eq!(
            vertex("https://aiplatform.googleapis.com/v1/projects/my-p/locations/global"),
            Some(("https://aiplatform.googleapis.com/v1".into(), "my-p".into(), "global".into()))
        );
        assert_eq!(
            vertex("https://aiplatform.googleapis.com/v1/projects/my-p/locations/global/"),
            Some(("https://aiplatform.googleapis.com/v1".into(), "my-p".into(), "global".into()))
        );
        assert_eq!(vertex("https://api.anthropic.com"), None);
    }

    #[test]
    fn cache_points_where_requests_ended() {
        let m = |role: &str, t: &str| json!({"role": role, "content": [{"type": "text", "text": t}]});
        let msgs = vec![m("user", "a"), m("assistant", "b"), m("user", "c"), m("assistant", "d"), m("user", "e")];
        assert_eq!(Anthropic::cache_points(&[1, 3, 5], &msgs), vec![0, 2, 3]);
    }

    struct NullWire(emptyhand_api::Cancel);
    impl Wire for NullWire {
        fn sending(&mut self, _: &Value, _: &str, _: Option<&[usize]>) {}
        fn on_stream(&mut self, _: &str, _: &Value) -> Result<(), SendError> {
            Ok(())
        }
        fn started(&mut self) {}
        fn cancel(&self) -> &emptyhand_api::Cancel {
            &self.0
        }
        fn user_agent(&self) -> &str {
            "test"
        }
        fn no_stream_options(&self) -> bool {
            false
        }
        fn set_no_stream_options(&mut self) {}
    }

    /// P8, found by the fuzzer's stream tier (inputs 11, 221, 328): a block that starts as a string or a number, then
    /// gets deltas, used to panic on `block["text"] = ..`. The deltas are dropped; the stream still assembles.
    #[test]
    fn deltas_to_a_block_that_is_not_an_object_do_not_panic() {
        for block in ["\"x\"", "7", "null", "[1]"] {
            let body = format!(
                "event: message_start\ndata: {{\"type\":\"message_start\",\"message\":{{\"id\":\"m\",\"content\":[]}}}}\n\n\
                 event: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{block}}}\n\n\
                 event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":\"a\"}}}}\n\n\
                 event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"thinking_delta\",\"thinking\":\"b\"}}}}\n\n\
                 event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"signature_delta\",\"signature\":\"s\"}}}}\n\n\
                 event: content_block_stop\ndata: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
                 event: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n"
            );
            let mut lines = std::io::Cursor::new(body.into_bytes());
            let mut reader = SseReader::new(&mut lines);
            let mut wire = NullWire(emptyhand_api::Cancel::default());
            assert!(Anthropic::read_stream(&mut reader, &mut wire).is_ok(), "block {block}");
        }
    }
}
