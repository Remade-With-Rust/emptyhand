//! OpenAI-compatible Chat Completions (OpenRouter, Gemini, DeepSeek, Kimi, Qwen, vLLM, llama.cpp, Ollama, ...). The
//! transcript is the `messages` list without the system message, which comes from prompt.md.

use std::collections::BTreeMap;

use emptyhand_api::py::{self, truthy};
use emptyhand_api::{CHAT, Call, Obj, Provider, Request, SendError, Value, Wire, json, re};
use sha2::{Digest, Sha256};

use crate::responses::IMAGE_REMOVED;
use crate::sse::SseReader;
use crate::util::{self, Posted, check_json_reply, deployment, error_body, plain, text_of};

#[derive(Default)]
pub struct Chat;

const INTERLEAVED_HOSTS: &[&str] = &[
    "deepseek.com",
    "moonshot.ai",
    "moonshot.cn",
    "kimi.ai",
    "kimi.com",
    "bigmodel.cn",
    "z.ai",
    "minimax.io",
    "minimax.cn",
    "minimaxi.com",
    "aliyuncs.com",
    "qwencloud.com",
];
const MISTRAL_MODELS: &[&str] = &["mistral", "codestral", "devstral", "ministral", "pixtral"];
const REASONING_KEYS: &[&str] = &["reasoning_content", "reasoning", "reasoning_details"];

fn ends_any(host: &str, list: &[&str]) -> bool {
    list.iter().any(|h| host.ends_with(h))
}

fn starts_any(s: &str, list: &[&str]) -> bool {
    list.iter().any(|p| s.starts_with(p))
}

/// (host, model lowercased, slug) of a config.
pub fn target(api_base: Option<&Value>, model: Option<&Value>) -> (String, String, String) {
    let base = py::str_or_empty(api_base);
    let host = crate::http::Url::parse(&base).map(|u| u.host.to_ascii_lowercase()).unwrap_or_default();
    let raw = py::str_or_empty(model).to_lowercase();
    let slug = raw.rsplit('/').next().unwrap_or("").split('@').next().unwrap_or("").to_string();
    (host, raw, slug)
}

/// (send_reasoning, fill_empty_on_tool_calls).
fn sends_reasoning(setting: Option<&Value>, host: &str, slug: &str, items: &[Value]) -> (bool, bool) {
    let interleaved = ends_any(host, INTERLEAVED_HOSTS)
        || re!(r"^(?:deepseek-(?:reasoner|r\d|v3\.2|v[4-9]|flash)|kimi-k[2-9]|glm-(?:4\.[5-9]|[5-9])|minimax-m[2-9]|qwen[3-9]|qwq)", true).is_match(slug)
        || items.iter().any(|i| truthy(py::get(i, "reasoning_details")));
    let fill_empty =
        ends_any(host, &["deepseek.com", "moonshot.ai", "moonshot.cn", "kimi.ai", "kimi.com", "bigmodel.cn", "z.ai"])
            || re!(r"^(?:deepseek-(?:reasoner|r\d|v[4-9])|kimi-k[2-9]|glm-)").is_match(slug);
    let on = matches!(setting, Some(Value::Bool(true)))
        || matches!(setting.and_then(Value::as_str), Some("on" | "true" | "always"));
    let off = matches!(setting, Some(Value::Bool(false)))
        || matches!(setting.and_then(Value::as_str), Some("off" | "false" | "never"));
    if on {
        return (true, fill_empty);
    }
    if off {
        return (false, false);
    }
    (interleaved || host.contains("openrouter.ai"), fill_empty)
}

/// The provider's field names for an effort level, without changing the level. `request_extra` overrides these.
pub fn effort_fields(effort: Option<&Value>, host: &str, slug: &str) -> Obj {
    let mut out = Obj::new();
    if !truthy(effort) {
        return out;
    }
    let eff = py::str_of(effort);
    let off = eff == "none" || eff == "off";
    let mut put = |k: &str, v: Value| {
        out.insert(k.into(), v);
    };
    let thinking = |t: &str| json!({"type": t});
    if host.contains("openrouter.ai") {
        put("reasoning", json!({"effort": if off { "none".to_string() } else { eff.clone() }}));
    } else if host.ends_with(".mistral.ai") && slug.starts_with("deepseek-v4") {
        put("reasoning_effort", json!(if off { "none".to_string() } else { eff.clone() }));
    } else if host.ends_with("deepseek.com") || starts_any(slug, &["deepseek-reasoner", "deepseek-v3.2", "deepseek-v4"])
    {
        if off {
            put("thinking", thinking("disabled"));
        } else {
            put("thinking", thinking("enabled"));
            if starts_any(slug, &["deepseek-v4", "deepseek-flash"]) {
                put("reasoning_effort", json!(eff));
            }
        }
    } else if ends_any(host, &["moonshot.ai", "moonshot.cn", "kimi.ai", "kimi.com"])
        || starts_any(slug, &["kimi-k2", "kimi-k3"])
    {
        if slug.starts_with("kimi-k3") {
            if !off {
                put("reasoning_effort", json!(eff));
            }
        } else if slug.starts_with("kimi-k2.7") {
            put("thinking", thinking("enabled"));
        } else if starts_any(slug, &["kimi-k2.5", "kimi-k2.6"]) {
            put("thinking", thinking(if off { "disabled" } else { "enabled" }));
        }
    } else if ends_any(host, &["bigmodel.cn", "z.ai"]) || starts_any(slug, &["glm-4.5", "glm-4.6", "glm-4.7", "glm-5"])
    {
        if re!(r"^glm-(?:5\.[3-9]|[6-9])").is_match(slug) {
            put("thinking", thinking("enabled"));
            if !off {
                put("reasoning_effort", json!(eff));
            }
        } else if slug.starts_with("glm-5.2") && !off {
            put("thinking", thinking("enabled"));
            put("reasoning_effort", json!(eff));
        } else {
            put("thinking", thinking(if off { "disabled" } else { "enabled" }));
        }
    } else if slug == "minimax-m4" && matches!(host, "api.minimax.io" | "api.minimax.cn" | "api.minimaxi.com") {
        if matches!(eff.as_str(), "low" | "medium" | "high" | "xhigh" | "max") {
            put("reasoning_effort", json!(eff));
        }
    } else if ends_any(host, &["minimax.io", "minimax.cn", "minimaxi.com"])
        || starts_any(slug, &["minimax-m2", "minimax-m3"])
    {
        if slug.starts_with("minimax-m3.1") {
            if !off {
                put("reasoning_effort", json!(eff));
            }
        } else if slug.starts_with("minimax-m3") {
            put("thinking", thinking(if off { "disabled" } else { "adaptive" }));
        }
    } else if ends_any(host, &["aliyuncs.com", "qwencloud.com"]) {
        if off {
            put("enable_thinking", json!(false));
        } else {
            put("enable_thinking", json!(true));
            if starts_any(slug, &["qwen3.8", "qwen4"]) {
                put("reasoning_effort", json!(eff));
            }
        }
    } else if host.ends_with("mistral.ai")
        || starts_any(slug, &["mistral-large-4", "mistral-medium-26", "mistral-medium-3"])
    {
        if slug.starts_with("mistral-large-4") {
            if !off {
                put("reasoning_effort", json!(eff));
            }
        } else if starts_any(slug, &["mistral-medium-26", "mistral-medium-3"]) {
            put("reasoning_effort", json!(if off { "none".to_string() } else { eff.clone() }));
        }
    } else if host.ends_with("groq.com") && starts_any(slug, &["gpt-oss", "qwen3"]) {
        if off {
            if slug.starts_with("qwen3") {
                put("reasoning_effort", json!("none"));
            }
        } else {
            put("reasoning_effort", json!(eff));
        }
    } else if (host.contains("generativelanguage.googleapis.com")
        || starts_any(
            slug,
            &[
                "gemini-2.5",
                "gemini-3",
                "gemini-4",
                "o1",
                "o3",
                "o4",
                "gpt-5",
                "gpt-6",
                "grok-3-mini",
                "grok-4",
                "qwen3",
                "qwen4",
            ],
        ))
        && !(off && host.contains("generativelanguage.googleapis.com"))
    {
        put("reasoning_effort", json!(eff));
    }
    out
}

/// Mistral takes 9-character alphanumeric tool-call ids.
fn mistral_id(raw: Option<&Value>, mapping: &mut BTreeMap<String, String>) -> String {
    let s = py::str_or_empty(raw);
    if let Some(m) = mapping.get(&s) {
        return m.clone();
    }
    let clean: String = s.chars().filter(|c| c.is_alphanumeric()).collect();
    let digest = hex(&Sha256::digest(s.as_bytes()));
    let mut cand: String = if clean.chars().count() >= 9 {
        clean.chars().take(9).collect()
    } else {
        format!("{clean}{digest}").chars().take(9).collect()
    };
    if cand.is_empty() {
        cand = "call00001".into();
    }
    while mapping.values().any(|v| *v == cand) {
        cand = hex(&Sha256::digest(format!("{cand}x").as_bytes()))[..9].to_string();
    }
    mapping.insert(s, cand.clone());
    cand
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Accumulate streamed indexed dicts (such as OpenRouter `reasoning_details`).
fn merge_stream_list(acc: &mut Vec<Value>, incoming: &Value) {
    let Some(list) = incoming.as_array() else { return };
    for item in list {
        let Some(obj) = item.as_object() else { continue };
        let idx = obj.get("index").and_then(Value::as_i64);
        let same = idx
            .filter(|i| *i >= 0 && (*i as usize) < acc.len())
            .filter(|i| acc[*i as usize].get("type") == obj.get("type"));
        if let Some(i) = same {
            let cur = acc[i as usize].as_object_mut().expect("accumulated items are objects");
            for (k, v) in obj {
                if matches!(k.as_str(), "text" | "summary" | "data" | "signature") && v.is_string() {
                    let joined = format!("{}{}", py::str_or_empty(cur.get(k)), v.as_str().unwrap_or(""));
                    cur.insert(k.clone(), json!(joined));
                } else if !v.is_null() {
                    cur.insert(k.clone(), v.clone());
                }
            }
        } else {
            acc.push(item.clone());
        }
    }
}

/// OpenRouter forwards Anthropic `cache_control` breakpoints on `anthropic/*` models.
fn mark_anthropic_cache(messages: Vec<Value>) -> Vec<Value> {
    let mut out = messages;
    let mut targets = vec![0];
    if out.len() > 1 {
        targets.push(out.len() - 1);
    }
    for idx in targets {
        let content = out[idx].get("content").cloned();
        match content {
            Some(Value::String(c)) if !c.is_empty() => {
                out[idx]["content"] = json!([{"type": "text", "text": c, "cache_control": {"type": "ephemeral"}}]);
            }
            Some(Value::Array(mut blocks))
                if blocks.last().is_some_and(|b| b.as_object().is_some_and(|o| !o.contains_key("cache_control"))) =>
            {
                let last = blocks.len() - 1;
                blocks[last]["cache_control"] = json!({"type": "ephemeral"});
                out[idx]["content"] = Value::Array(blocks);
            }
            _ => {}
        }
    }
    out
}

/// Whether an Anthropic image source is complete enough to send.
fn valid_image_source(source: Option<&Value>) -> bool {
    let Some(s) = source.and_then(Value::as_object) else { return false };
    match s.get("type").and_then(Value::as_str) {
        Some("url") => s.get("url").and_then(Value::as_str).is_some_and(|u| !u.is_empty()),
        Some("base64") => {
            s.get("media_type").and_then(Value::as_str).is_some_and(|m| !m.is_empty())
                && s.get("data").and_then(Value::as_str).is_some_and(|d| !d.is_empty())
        }
        _ => false,
    }
}

impl Chat {
    pub fn tools(specs: &[Value]) -> Vec<Value> {
        specs
            .iter()
            .map(|t| {
                json!({"type": "function", "function": {
            "name": t.get("name").cloned().unwrap_or(Value::Null),
            "description": t.get("description").cloned().unwrap_or(Value::Null),
            "parameters": t.get("parameters").cloned().unwrap_or(Value::Null)}})
            })
            .collect()
    }

    /// Repair known image wrappers on send; the editable transcript keeps the original attachments.
    pub fn normalize_images(items: &[Value]) -> Vec<Value> {
        fn image(block: &Value) -> Value {
            let Some(obj) = block.as_object() else { return block.clone() };
            let kind = obj.get("type").and_then(Value::as_str).unwrap_or("");
            if !matches!(kind, "image_url" | "input_image" | "image") {
                return block.clone();
            }
            let mut raw = obj.get("image_url").cloned();
            if kind == "image_url"
                && raw.as_ref().and_then(|r| r.get("url")).and_then(Value::as_str).is_some_and(|u| !u.is_empty())
            {
                return block.clone();
            }
            let cache = obj.get("cache_control").cloned();
            let mut detail = obj.get("detail").cloned();
            if kind == "image" {
                let source = obj.get("source");
                raw = None;
                if valid_image_source(source) {
                    let s = source.expect("checked");
                    raw = Some(if s["type"] == "url" {
                        s["url"].clone()
                    } else {
                        json!(format!("data:{};base64,{}", py::str_of(s.get("media_type")), py::str_of(s.get("data"))))
                    });
                }
            }
            // Models sometimes paste an entire image block into its own image_url field.
            while let Some(Value::Object(r)) = raw.clone() {
                if let Some(d) = r.get("detail") {
                    detail = Some(d.clone());
                }
                if r.get("url").and_then(Value::as_str).is_some_and(|u| !u.is_empty()) {
                    raw = r.get("url").cloned();
                    break;
                }
                raw = r.get("image_url").cloned();
            }
            let with_cache = |mut v: Value| {
                if let Some(c) = &cache {
                    v["cache_control"] = c.clone();
                }
                v
            };
            if let Some(Value::String(url)) = raw.filter(|r| r.as_str().is_some_and(|s| !s.is_empty())) {
                let mut u = json!({"url": url});
                if matches!(detail.as_ref().and_then(Value::as_str), Some("auto" | "low" | "high")) {
                    u["detail"] = detail.expect("checked");
                }
                return with_cache(json!({"type": "image_url", "image_url": u}));
            }
            with_cache(
                json!({"type": "text", "text": "[harness] image not sent: missing or invalid image URL or source."}),
            )
        }
        items
            .iter()
            .map(|m| match m.get("content") {
                Some(Value::Array(c)) => {
                    let mut out = m.clone();
                    out["content"] = Value::Array(c.iter().map(image).collect());
                    out
                }
                _ => m.clone(),
            })
            .collect()
    }

    pub fn body(&self, req: &Request<'_>, no_stream_options: bool) -> Value {
        let cfg = req.cfg;
        let (host, raw, slug) = target(cfg.get("api_base"), cfg.get("model"));
        let setting = cfg.get("send_reasoning");
        let (send_reasoning, fill_empty) = sends_reasoning(setting, &host, &slug, req.items);
        let mistral = host.ends_with("mistral.ai") || starts_any(&slug, MISTRAL_MODELS);
        let mut id_map = BTreeMap::new();
        let mut messages: Vec<Value> = vec![json!({"role": "system", "content": req.prompt})];
        for it in Self::normalize_images(req.items) {
            let role = it.get("role").and_then(Value::as_str).unwrap_or("").to_string();
            if role == "assistant" {
                let mut m: Obj = it.as_object().cloned().unwrap_or_default();
                if !send_reasoning {
                    for k in REASONING_KEYS {
                        m.shift_remove(*k);
                    }
                }
                let has_reasoning = REASONING_KEYS.iter().any(|k| truthy(m.get(*k)));
                if !truthy(m.get("content")) && !truthy(m.get("tool_calls")) && !(send_reasoning && has_reasoning) {
                    continue; // nothing to send (a cut-off reply); most APIs reject it
                }
                if m.get("content").is_none_or(Value::is_null) {
                    m.insert("content".into(), json!("")); // gateways reject null assistant content
                }
                if send_reasoning && fill_empty && truthy(m.get("tool_calls")) && !m.contains_key("reasoning_content") {
                    let r = py::str_or_empty(m.get("reasoning"));
                    m.insert("reasoning_content".into(), json!(r));
                }
                if mistral && truthy(m.get("tool_calls")) {
                    let calls: Vec<Value> = m["tool_calls"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|mut tc| {
                            let id = mistral_id(tc.get("id"), &mut id_map);
                            if tc.is_object() {
                                tc["id"] = json!(id);
                            }
                            tc
                        })
                        .collect();
                    m.insert("tool_calls".into(), Value::Array(calls));
                }
                messages.push(Value::Object(m));
            } else if role == "tool" && mistral {
                let mut m = it.clone();
                m["tool_call_id"] = json!(mistral_id(it.get("tool_call_id"), &mut id_map));
                messages.push(m);
            } else {
                if mistral
                    && role == "user"
                    && messages.last().and_then(|l| l.get("role")).and_then(Value::as_str) == Some("tool")
                {
                    messages.push(json!({"role": "assistant", "content": "Done."}));
                }
                if role == "tool" {
                    let mut m = it.clone();
                    m["content"] = json!(plain(it.get("content")));
                    messages.push(m);
                } else {
                    messages.push(it);
                }
            }
        }
        if host.contains("openrouter.ai") && (raw.contains("anthropic/") || slug.starts_with("claude-")) {
            messages = mark_anthropic_cache(messages);
        }
        let stream = crate::responses::get_or_true(cfg, "stream");
        let mut body = Obj::new();
        body.insert("model".into(), json!(deployment(cfg.get("model"), cfg.get("accounts"))));
        body.insert("messages".into(), Value::Array(messages));
        body.insert("tools".into(), Value::Array(Self::tools(req.tools)));
        body.insert("stream".into(), json!(stream));
        if stream && !no_stream_options {
            body.insert("stream_options".into(), json!({"include_usage": true}));
        }
        if truthy(cfg.get("max_output_tokens")) {
            let key = if starts_any(&slug, &["o1", "o3", "o4", "gpt-5", "gpt-6"]) {
                "max_completion_tokens"
            } else {
                "max_tokens"
            };
            body.insert(key.into(), json!(py::int_of(&cfg["max_output_tokens"]).unwrap_or(0)));
        }
        for (k, v) in effort_fields(cfg.get("reasoning_effort"), &host, &slug) {
            body.insert(k, v);
        }
        if let Some(Value::Object(extra)) = cfg.get("request_extra") {
            for (k, v) in extra {
                body.insert(k.clone(), v.clone()); // explicit user fields always win
            }
        }
        Value::Object(body)
    }

    pub fn usage(u: &Value) -> Value {
        let details = u.get("prompt_tokens_details").filter(|d| truthy(Some(d))).cloned().unwrap_or(json!({}));
        let int = |v: Option<&Value>| v.filter(|x| truthy(Some(x))).and_then(py::int_of).unwrap_or(0);
        let cached = {
            let c = int(details.get("cached_tokens"));
            if c != 0 { c } else { int(u.get("prompt_cache_hit_tokens")) }
        };
        let written = int(details.get("cache_write_tokens"));
        let reasoning = int(u.get("completion_tokens_details").and_then(|d| d.get("reasoning_tokens")));
        let mut out = json!({
            "input_tokens": int(u.get("prompt_tokens")),
            "input_tokens_details": {"cached_tokens": cached, "cache_write_tokens": written},
            "output_tokens": int(u.get("completion_tokens")),
            "output_tokens_details": {"reasoning_tokens": reasoning},
        });
        if let Some(cost) = u.get("cost").filter(|c| c.is_number()) {
            out["cost_usd"] = json!(cost.as_f64().unwrap_or(0.0));
        }
        out
    }

    pub fn from_json(data: &Obj) -> Obj {
        let choice =
            data.get("choices").and_then(Value::as_array).and_then(|c| c.first()).cloned().unwrap_or(json!({}));
        let msg = choice.get("message").filter(|m| truthy(Some(m))).cloned().unwrap_or(json!({}));
        let content = if truthy(msg.get("content")) { msg["content"].clone() } else { json!("") };
        let mut out = json!({"role": "assistant", "content": content});
        if truthy(msg.get("tool_calls")) {
            out["tool_calls"] = msg["tool_calls"].clone();
        }
        if truthy(msg.get("reasoning_content")) || truthy(msg.get("reasoning")) {
            out["reasoning_content"] = if truthy(msg.get("reasoning_content")) {
                msg["reasoning_content"].clone()
            } else {
                msg["reasoning"].clone()
            };
        }
        if truthy(msg.get("reasoning_details")) {
            out["reasoning_details"] = msg["reasoning_details"].clone();
        }
        let finish = choice.get("finish_reason").and_then(Value::as_str);
        let length = finish == Some("length");
        let refused = truthy(msg.get("refusal")) || finish == Some("content_filter");
        let mut r = Obj::new();
        r.insert("output".into(), out);
        r.insert("usage".into(), Self::usage(data.get("usage").filter(|u| truthy(Some(u))).unwrap_or(&json!({}))));
        r.insert("model".into(), data.get("model").cloned().unwrap_or(Value::Null));
        r.insert("status".into(), json!(if length { "incomplete" } else { "completed" }));
        r.insert("refusal".into(), if refused { json!({"type": "refusal"}) } else { Value::Null });
        r.insert("incomplete_details".into(), if length { json!({"reason": "length"}) } else { Value::Null });
        r
    }

    pub fn read_stream(r: &mut SseReader<'_>, wire: &mut dyn Wire) -> Result<Obj, SendError> {
        let (mut content, mut reasoning) = (String::new(), String::new());
        let mut model = Value::Null;
        let mut finish: Option<String> = None;
        let mut reasoning_details: Vec<Value> = Vec::new();
        let mut calls: BTreeMap<i64, Value> = BTreeMap::new();
        let mut usage = json!({});
        let mut server_report = Value::Null;
        let mut done = false;
        let mut started_reasoning = false;
        let mut refused = false;
        while let Some((_event, data)) = r.next_event()? {
            if data.trim() == "[DONE]" {
                done = true;
                break;
            }
            let Ok(chunk) = serde_json::from_str::<Value>(&data) else { continue };
            if !chunk.is_object() {
                continue;
            }
            if truthy(chunk.get("error")) {
                let err = match &chunk["error"] {
                    Value::Object(_) => chunk["error"].clone(),
                    other => json!({"message": py::str_of(Some(other))}),
                };
                let code = err
                    .get("code")
                    .filter(|c| truthy(Some(c)))
                    .or_else(|| err.get("type"))
                    .filter(|c| truthy(Some(c)))
                    .map(|c| py::str_of(Some(c)));
                return Err(SendError::stream_failure(code, error_body(&err)));
            }
            if truthy(chunk.get("model")) {
                model = chunk["model"].clone();
            }
            if truthy(chunk.get("usage")) {
                usage = chunk["usage"].clone();
            }
            // `mylodon serve` says which offered tools its grammar holds to their schemas (the last chunk).
            if truthy(chunk.get("mylodon")) {
                server_report = chunk["mylodon"].clone();
            }
            for choice in chunk.get("choices").and_then(Value::as_array).cloned().unwrap_or_default() {
                let delta = choice.get("delta").filter(|d| truthy(Some(d))).cloned().unwrap_or(json!({}));
                refused = refused || truthy(delta.get("refusal"));
                if truthy(delta.get("reasoning_details")) {
                    merge_stream_list(&mut reasoning_details, &delta["reasoning_details"]);
                }
                let piece = if truthy(delta.get("reasoning_content")) {
                    delta.get("reasoning_content")
                } else if truthy(delta.get("reasoning")) {
                    delta.get("reasoning")
                } else {
                    None
                };
                if let Some(Value::String(p)) = piece {
                    if !started_reasoning {
                        started_reasoning = true;
                        wire.on_stream("response.reasoning_summary_part.added", &json!({}))?;
                    }
                    reasoning.push_str(p);
                    wire.on_stream("response.reasoning_summary_text.delta", &json!({"delta": p}))?;
                }
                if truthy(delta.get("content")) {
                    let c = py::str_of(delta.get("content"));
                    content.push_str(&c);
                    wire.on_stream("response.output_text.delta", &json!({"delta": c}))?;
                }
                for tc in delta.get("tool_calls").and_then(Value::as_array).cloned().unwrap_or_default() {
                    let next = calls.len() as i64;
                    let idx = tc.get("index").and_then(py::int_of).unwrap_or(next);
                    let slot = calls.entry(idx).or_insert_with(|| {
                        json!({"id": null, "type": "function",
                                                                        "function": {"name": "", "arguments": ""}})
                    });
                    if truthy(tc.get("id")) {
                        slot["id"] = tc["id"].clone();
                    }
                    let f = tc.get("function").cloned().unwrap_or(json!({}));
                    let name = format!(
                        "{}{}",
                        py::str_or_empty(slot["function"].get("name")),
                        py::str_or_empty(f.get("name"))
                    );
                    let args = format!(
                        "{}{}",
                        py::str_or_empty(slot["function"].get("arguments")),
                        py::str_or_empty(f.get("arguments"))
                    );
                    slot["function"]["name"] = json!(name);
                    slot["function"]["arguments"] = json!(args);
                    // Keep vendor tool-call fields (e.g. Gemini's `extra_content.google.thought_signature`).
                    if let Some(o) = tc.as_object() {
                        for (k, v) in o {
                            if matches!(k.as_str(), "index" | "id" | "type" | "function") || v.is_null() {
                                continue;
                            }
                            match (v, slot.get(k)) {
                                (Value::Object(new), Some(Value::Object(old))) => {
                                    let mut merged = old.clone();
                                    for (a, b) in new {
                                        merged.insert(a.clone(), b.clone());
                                    }
                                    slot[k.as_str()] = Value::Object(merged);
                                }
                                _ => slot[k.as_str()] = v.clone(),
                            }
                        }
                    }
                }
                if let Some(f) = choice.get("finish_reason").filter(|f| truthy(Some(f))) {
                    finish = Some(py::str_of(Some(f)));
                }
            }
        }
        if !done && finish.is_none() {
            return Err(SendError::StreamInterrupted("the stream ended before its final chunk".into()));
        }
        if started_reasoning {
            wire.on_stream("response.reasoning_summary_part.done", &json!({}))?;
        }
        wire.on_stream("response.output_item.done", &json!({}))?;
        wire.on_stream("response.completed", &json!({}))?;
        let has_calls = !calls.is_empty();
        let content_v = if !content.is_empty() {
            json!(content)
        } else if has_calls {
            json!("")
        } else {
            Value::Null
        };
        let mut msg = json!({"role": "assistant", "content": content_v});
        if has_calls {
            let list: Vec<Value> = calls
                .into_values()
                .enumerate()
                .map(|(n, mut c)| {
                    if !truthy(c.get("id")) {
                        c["id"] = json!(format!("call_{n}"));
                    }
                    c
                })
                .collect();
            msg["tool_calls"] = Value::Array(list);
        }
        if !reasoning.is_empty() {
            msg["reasoning_content"] = json!(reasoning);
        }
        if !reasoning_details.is_empty() {
            msg["reasoning_details"] = Value::Array(reasoning_details);
        }
        let length = finish.as_deref() == Some("length");
        let mut out = Obj::new();
        out.insert("output".into(), msg);
        out.insert("usage".into(), Self::usage(&usage));
        out.insert("model".into(), model);
        if !server_report.is_null() {
            out.insert("mylodon".into(), server_report);
        }
        out.insert("status".into(), json!(if length { "incomplete" } else { "completed" }));
        out.insert(
            "refusal".into(),
            if refused || finish.as_deref() == Some("content_filter") {
                json!({"type": "refusal"})
            } else {
                Value::Null
            },
        );
        out.insert("incomplete_details".into(), if length { json!({"reason": "length"}) } else { Value::Null });
        Ok(out)
    }
}

impl Provider for Chat {
    fn name(&self) -> &'static str {
        CHAT
    }
    fn api_base(&self) -> &'static str {
        ""
    }
    fn api_key_env(&self) -> &'static str {
        "OPENAI_API_KEY"
    }
    fn image_part(&self) -> &'static str {
        "an image_url part"
    }

    fn user(&self, parts: Vec<Value>) -> Value {
        if parts.iter().all(|p| py::get(p, "type").and_then(Value::as_str) == Some("input_text")) {
            let text: String = parts.iter().map(|p| py::str_or_empty(py::get(p, "text"))).collect();
            return json!({"role": "user", "content": text});
        }
        let content: Vec<Value> = parts.iter().map(|p| {
            if py::get(p, "type").and_then(Value::as_str) == Some("input_image") {
                json!({"type": "image_url", "image_url": {"url": p.get("image_url").cloned().unwrap_or(Value::Null)}})
            } else {
                json!({"type": "text", "text": p.get("text").cloned().unwrap_or(json!(""))})
            }
        }).collect();
        json!({"role": "user", "content": content})
    }

    fn note(&self, text: &str) -> Value {
        json!({"role": "user", "content": text})
    }

    fn tool_result(&self, call_id: &Value, output: &str) -> Value {
        json!({"role": "tool", "tool_call_id": call_id, "content": output})
    }

    /// Missing tool messages go right after their assistant message, which must be followed by tool messages.
    fn pair_calls(&self, items: &mut Vec<Value>, text: &str) -> usize {
        let missing = self.open_calls(items);
        let mut added = 0;
        let mut i = 0;
        while i < items.len() {
            let ids: Vec<Value> = if py::get(&items[i], "role").and_then(Value::as_str) == Some("assistant") {
                items[i]
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .map(|c| c.iter().map(|c| c.get("id").cloned().unwrap_or(Value::Null)).collect())
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let new: Vec<Value> = ids
                .into_iter()
                .filter(|c| missing.contains(c))
                .map(|c| json!({"role": "tool", "tool_call_id": c, "content": text}))
                .collect();
            let n = new.len();
            items.splice(i + 1..i + 1, new);
            added += n;
            i += 1 + n;
        }
        added
    }

    fn digest(&self, resp: &Obj, keep_reasoning: bool) -> (Vec<Value>, Vec<Call>, String) {
        let mut msg = resp
            .get("output")
            .filter(|o| truthy(Some(o)))
            .cloned()
            .unwrap_or(json!({"role": "assistant", "content": ""}));
        if !keep_reasoning && let Some(o) = msg.as_object_mut() {
            for k in REASONING_KEYS {
                o.shift_remove(*k);
            }
        }
        let calls = msg
            .get("tool_calls")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .map(|c| {
                        let f = c.get("function").filter(|f| truthy(Some(f))).cloned().unwrap_or(json!({}));
                        Call {
                            call_id: c.get("id").cloned().unwrap_or(Value::Null),
                            name: f.get("name").cloned().unwrap_or(Value::Null),
                            arguments: if truthy(f.get("arguments")) {
                                py::str_of(f.get("arguments"))
                            } else {
                                "{}".into()
                            },
                            invalid: None,
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        let text = text_of(msg.get("content"));
        (vec![msg], calls, text)
    }

    fn open_calls(&self, items: &[Value]) -> Vec<Value> {
        let answered: Vec<Value> = items
            .iter()
            .filter(|i| py::get(i, "role").and_then(Value::as_str) == Some("tool"))
            .map(|i| i.get("tool_call_id").cloned().unwrap_or(Value::Null))
            .collect();
        items
            .iter()
            .filter(|i| py::get(i, "role").and_then(Value::as_str) == Some("assistant"))
            .flat_map(|i| i.get("tool_calls").and_then(Value::as_array).cloned().unwrap_or_default())
            .map(|c| c.get("id").cloned().unwrap_or(Value::Null))
            .filter(|id| !answered.contains(id))
            .collect()
    }

    fn strip_images(&self, items: &mut [Value]) -> usize {
        let mut removed = 0;
        for it in items.iter_mut() {
            let Some(Value::Array(content)) = it.get_mut("content") else { continue };
            for part in content.iter_mut() {
                if matches!(py::get(part, "type").and_then(Value::as_str), Some("image_url" | "input_image" | "image"))
                {
                    removed += 1;
                    *part = json!({"type": "text", "text": IMAGE_REMOVED});
                }
            }
        }
        removed
    }

    fn strip_reasoning(&self, items: &mut Vec<Value>) -> usize {
        let mut removed = 0;
        for it in items.iter_mut() {
            if let Some(o) = it.as_object_mut() {
                for k in REASONING_KEYS {
                    if o.shift_remove(*k).is_some() {
                        removed += 1;
                    }
                }
            }
        }
        removed
    }

    fn send(
        &mut self,
        req: &Request<'_>,
        wire: &mut dyn Wire,
        token: Option<&str>,
        _kind: &str,
    ) -> Result<Obj, SendError> {
        if !truthy(req.cfg.get("api_base")) {
            return Err(SendError::Http {
                status: 400,
                retry_after: None,
                body: py::dumps(
                    &json!({"error": {"message": "openai-chat needs api_base, e.g. https://openrouter.ai/api/v1"}}),
                    true,
                ),
            });
        }
        let base = py::str_of(req.cfg.get("api_base"));
        let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
        if let Some(t) = token {
            headers.push(("Authorization".into(), format!("Bearer {t}")));
        }
        let (host, _, _) = target(req.cfg.get("api_base"), None);
        if host.contains("openrouter.ai") {
            headers.push(("x-session-id".into(), crate::responses::hyphenated(req.session_id)));
        }
        let url = format!("{}/chat/completions", base.trim_end_matches('/'));
        let mut body = self.body(req, wire.no_stream_options());
        wire.sending(&body, "messages", None);
        let out = match util::post(req, wire, &url, headers.clone(), &body, &mut |r, w| Self::read_stream(r, w)) {
            Err(SendError::Http { status: 400, body: err, .. })
                if err.contains("stream_options") && body.get("stream_options").is_some() =>
            {
                wire.set_no_stream_options();
                body = self.body(req, true);
                wire.sending(&body, "messages", None);
                util::post(req, wire, &url, headers, &body, &mut |r, w| Self::read_stream(r, w))?
            }
            other => other?,
        };
        match out {
            Posted::Stream(o) => Ok(o),
            Posted::Json(v) => {
                let data = check_json_reply(v, |d| {
                    let first = d.get("choices").and_then(Value::as_array).and_then(|c| c.first());
                    let choice = first.filter(|c| truthy(Some(c)));
                    truthy(d.get("choices"))
                        && choice.and_then(|c| c.get("message")).is_some_and(Value::is_object)
                        && choice.and_then(|c| c.get("finish_reason")).is_some_and(|f| !f.is_null())
                })?;
                Ok(Self::from_json(&data))
            }
        }
    }
}
