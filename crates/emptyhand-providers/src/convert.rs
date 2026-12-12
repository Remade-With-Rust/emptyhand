//! Moving a transcript between API formats (`/model` across APIs, and compaction's summary prompt). Responses is the
//! hub: every format converts to it and from it. Reasoning only verifies for the model that wrote it, so it is dropped.

use emptyhand_api::py::{self, truthy};
use emptyhand_api::{ANTHROPIC, CHAT, COPILOT, RESPONSES, Value, json};
use sha2::{Digest, Sha256};

use crate::util::plain;

const OTHER_URL_IMAGE: &str =
    "[harness] an image that was not inline data was left out when the transcript changed format";

fn s<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    py::get(v, k).and_then(Value::as_str)
}

/// Responses parts from any format's content blocks.
pub fn responses_parts(blocks: &[Value]) -> Vec<Value> {
    let mut out = Vec::new();
    for b in blocks {
        match s(b, "type") {
            Some("text" | "input_text" | "output_text") if truthy(b.get("text")) => {
                out.push(json!({"type": "input_text", "text": b["text"]}));
            }
            Some("image") => {
                let src = b.get("source").cloned().unwrap_or(json!({}));
                out.push(if s(&src, "type") == Some("base64") {
                    json!({"type": "input_image", "image_url": format!("data:{};base64,{}",
                        py::str_of(src.get("media_type")), py::str_of(src.get("data")))})
                } else {
                    json!({"type": "input_text", "text": OTHER_URL_IMAGE})
                });
            }
            Some("image_url") => {
                let raw = b.get("image_url");
                let url = match raw {
                    Some(Value::Object(o)) => o.get("url"),
                    other => other,
                };
                if truthy(url) {
                    out.push(json!({"type": "input_image", "image_url": py::str_of(url)}));
                }
            }
            Some("input_image") if truthy(b.get("image_url")) => {
                out.push(json!({"type": "input_image", "image_url": py::str_of(b.get("image_url"))}));
            }
            _ => {}
        }
    }
    out
}

/// A Chat Completions transcript as Responses items.
pub fn chat_to_responses(items: &[Value]) -> Vec<Value> {
    let mut out = Vec::new();
    for it in items {
        let c = it.get("content");
        match s(it, "role") {
            Some("system" | "developer") => {
                out.push(json!({"type": "message", "role": "developer", "content": [{"type": "input_text", "text": plain(c)}]}));
            }
            Some("user") => {
                let parts = match c {
                    Some(Value::String(t)) => vec![json!({"type": "input_text", "text": t})],
                    Some(Value::Array(a)) => responses_parts(a),
                    _ => Vec::new(),
                };
                if !parts.is_empty() {
                    out.push(json!({"type": "message", "role": "user", "content": parts}));
                }
            }
            Some("assistant") => {
                let text = plain(c);
                if !text.is_empty() {
                    out.push(json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": text}]}));
                }
                for tc in it.get("tool_calls").and_then(Value::as_array).cloned().unwrap_or_default() {
                    let f = tc.get("function").filter(|f| truthy(Some(f))).cloned().unwrap_or(json!({}));
                    out.push(json!({"type": "function_call", "call_id": tc.get("id").cloned().unwrap_or(Value::Null),
                                    "name": f.get("name").cloned().unwrap_or(Value::Null),
                                    "arguments": if truthy(f.get("arguments")) { f["arguments"].clone() } else { json!("{}") }}));
                }
            }
            Some("tool") => {
                let output = match c {
                    Some(Value::String(t)) => json!(t),
                    other => json!(plain(other)),
                };
                out.push(json!({"type": "function_call_output", "call_id": it.get("tool_call_id").cloned().unwrap_or(Value::Null),
                                "output": output}));
            }
            _ => {}
        }
    }
    out
}

/// A Responses transcript as Chat Completions messages.
pub fn responses_to_chat(items: &[Value]) -> Vec<Value> {
    use emptyhand_api::Provider;
    let chat = crate::Chat;
    let mut out: Vec<Value> = Vec::new();
    for it in items {
        let (t, role) = (s(it, "type"), s(it, "role"));
        if t == Some("reasoning") {
            continue;
        }
        if t == Some("function_call") {
            let call = json!({"id": it.get("call_id").cloned().unwrap_or(Value::Null), "type": "function",
                              "function": {"name": py::str_or_empty(it.get("name")),
                                           "arguments": if truthy(it.get("arguments")) { it["arguments"].clone() } else { json!("{}") }}});
            match out.last_mut() {
                Some(last) if s(last, "role") == Some("assistant") => {
                    if let Some(Value::Array(calls)) = last.get_mut("tool_calls") {
                        calls.push(call);
                    } else {
                        last["tool_calls"] = json!([call]);
                    }
                }
                _ => out.push(json!({"role": "assistant", "content": "", "tool_calls": [call]})),
            }
        } else if t == Some("function_call_output") {
            let o = it.get("output");
            let content = match o {
                Some(Value::String(x)) => json!(x),
                other => json!(plain(other)),
            };
            out.push(json!({"role": "tool", "tool_call_id": it.get("call_id").cloned().unwrap_or(Value::Null), "content": content}));
        } else if matches!(role, Some("developer" | "system")) {
            out.push(chat.note(&plain(it.get("content"))));
        } else if role == Some("user") {
            match it.get("content") {
                Some(Value::String(c)) => out.push(json!({"role": "user", "content": c})),
                Some(Value::Array(a)) => out.push(chat.user(responses_parts(a))),
                _ => out.push(chat.user(Vec::new())),
            }
        } else if role == Some("assistant") {
            let text = plain(it.get("content"));
            if !text.is_empty() {
                match out.last_mut() {
                    Some(last) if s(last, "role") == Some("assistant") && !truthy(last.get("tool_calls")) => {
                        let joined = format!("{}{}", py::str_or_empty(last.get("content")), text);
                        last["content"] = json!(joined);
                    }
                    _ => out.push(json!({"role": "assistant", "content": text})),
                }
            }
        }
    }
    out
}

/// Anthropic rejects tool_use IDs outside `^[a-zA-Z0-9_-]{1,64}$` (Responses IDs may have `|` or more than 64 chars).
fn anthropic_id(raw: Option<&Value>, mapping: &mut Vec<(String, String)>) -> String {
    let s = py::str_or_empty(raw);
    if let Some((_, m)) = mapping.iter().find(|(k, _)| *k == s) {
        return m.clone();
    }
    let valid =
        !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if valid && !mapping.iter().any(|(_, v)| *v == s) {
        mapping.push((s.clone(), s.clone()));
        return s;
    }
    let cleaned: String =
        s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect();
    let stem: String = cleaned.chars().take(48).collect::<String>().trim_matches('_').to_string();
    let stem = if stem.is_empty() { "call".to_string() } else { stem };
    let digest = crate::chat::hex(&Sha256::digest(s.as_bytes()));
    let cand: String = format!("{stem}_{}", &digest[..12]).chars().take(64).collect();
    mapping.push((s, cand.clone()));
    cand
}

fn anthropic_parts(content: Option<&Value>) -> Vec<Value> {
    match content {
        Some(Value::String(s)) => {
            if s.is_empty() {
                vec![]
            } else {
                vec![json!({"type": "text", "text": s})]
            }
        }
        Some(Value::Array(parts)) => {
            let mut out = Vec::new();
            for p in parts {
                match s(p, "type") {
                    Some("input_text" | "output_text" | "text") if truthy(p.get("text")) => {
                        out.push(json!({"type": "text", "text": p["text"]}))
                    }
                    Some("refusal") if truthy(p.get("refusal")) => {
                        out.push(json!({"type": "text", "text": p["refusal"]}))
                    }
                    Some("input_image" | "image_url") => {
                        let url = match p.get("image_url") {
                            Some(Value::Object(o)) => o.get("url").cloned(),
                            other => other.cloned(),
                        };
                        out.push(match crate::anthropic::data_url(&py::str_or_empty(url.as_ref())) {
                            Some((media, data)) => json!({"type": "image", "source": {"type": "base64", "media_type": media, "data": data}}),
                            None => json!({"type": "text", "text": OTHER_URL_IMAGE}),
                        });
                    }
                    _ => {}
                }
            }
            out
        }
        _ => Vec::new(),
    }
}

/// A Responses transcript as Messages API messages: encrypted reasoning left out, calls and outputs as tool_use /
/// tool_result blocks with valid IDs.
pub fn to_anthropic(items: &[Value]) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    let mut ids: Vec<(String, String)> = Vec::new();
    fn push(out: &mut Vec<Value>, role: &str, blocks: Vec<Value>) {
        if blocks.is_empty() {
            return;
        }
        if role == "assistant"
            && let Some(last) = out.last_mut()
            && last.get("role").and_then(Value::as_str) == Some("assistant")
            && let Some(Value::Array(c)) = last.get_mut("content")
        {
            c.extend(blocks);
            return;
        }
        out.push(json!({"role": role, "content": blocks}));
    }
    for it in items {
        let (t, role) = (s(it, "type"), s(it, "role"));
        if t == Some("function_call") {
            let raw = py::str_or_empty(it.get("arguments"));
            let inp = serde_json::from_str::<Value>(if raw.is_empty() { "{}" } else { &raw })
                .ok()
                .filter(Value::is_object)
                .unwrap_or(json!({}));
            push(
                &mut out,
                "assistant",
                vec![json!({"type": "tool_use", "id": anthropic_id(it.get("call_id"), &mut ids),
                                                     "name": it.get("name"), "input": inp})],
            );
        } else if t == Some("function_call_output") {
            let o = it.get("output");
            let content = match o {
                Some(Value::String(s)) => json!(s),
                other => {
                    let parts = anthropic_parts(other);
                    if parts.is_empty() { json!("") } else { Value::Array(parts) }
                }
            };
            push(
                &mut out,
                "user",
                vec![json!({"type": "tool_result", "tool_use_id": anthropic_id(it.get("call_id"), &mut ids),
                                               "content": content})],
            );
        } else if t == Some("reasoning") {
            continue;
        } else if matches!(role, Some("developer" | "system")) {
            out.push(json!({"role": "system", "content": plain(it.get("content"))}));
        } else if let Some(r @ ("user" | "assistant")) = role {
            push(&mut out, r, anthropic_parts(it.get("content")));
        }
    }
    out
}

/// A Messages API transcript as Responses items: thinking left out; an image inside a tool result follows the
/// output as a user message.
pub fn anthropic_to_responses(items: &[Value]) -> Vec<Value> {
    let mut out = Vec::new();
    for it in items {
        let role = s(it, "role");
        let c = it.get("content");
        if role == Some("system") {
            out.push(
                json!({"type": "message", "role": "developer", "content": [{"type": "input_text", "text": plain(c)}]}),
            );
            continue;
        }
        let blocks: Vec<Value> = match c {
            Some(Value::String(t)) => vec![json!({"type": "text", "text": t})],
            Some(Value::Array(a)) => a.iter().filter(|b| b.is_object()).cloned().collect(),
            _ => Vec::new(),
        };
        if role == Some("assistant") {
            let mut texts: Vec<Value> = Vec::new();
            for b in &blocks {
                if s(b, "type") == Some("text") && truthy(b.get("text")) {
                    texts.push(json!({"type": "output_text", "text": b["text"]}));
                } else if s(b, "type") == Some("tool_use") {
                    if !texts.is_empty() {
                        out.push(
                            json!({"type": "message", "role": "assistant", "content": std::mem::take(&mut texts)}),
                        );
                    }
                    let input = b.get("input").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!({}));
                    out.push(json!({"type": "function_call", "call_id": b.get("id"), "name": b.get("name"),
                                    "arguments": py::dumps(&input, true)}));
                }
            }
            if !texts.is_empty() {
                out.push(json!({"type": "message", "role": "assistant", "content": texts}));
            }
        } else if role == Some("user") {
            let mut parts: Vec<Value> = Vec::new();
            for b in &blocks {
                if s(b, "type") == Some("tool_result") {
                    let rc = b.get("content");
                    let (sub, text) = match rc {
                        Some(Value::Array(a)) => (responses_parts(a), plain(rc)),
                        Some(v) if !v.is_null() => (Vec::new(), py::str_of(Some(v))),
                        _ => (Vec::new(), String::new()),
                    };
                    out.push(json!({"type": "function_call_output", "call_id": b.get("tool_use_id"), "output": text}));
                    let images: Vec<Value> = sub.into_iter().filter(|p| s(p, "type") == Some("input_image")).collect();
                    if !images.is_empty() {
                        out.push(json!({"type": "message", "role": "user", "content": images}));
                    }
                } else {
                    parts.extend(responses_parts(std::slice::from_ref(b)));
                }
            }
            if !parts.is_empty() {
                out.push(json!({"type": "message", "role": "user", "content": parts}));
            }
        }
    }
    out
}

/// *items* in the transcript format of *dst*, or None when either format is not one this build converts.
pub fn convert(items: &[Value], src: &str, dst: &str) -> Option<Vec<Value>> {
    let to_resp: fn(&[Value]) -> Vec<Value> = match src {
        RESPONSES => |x| x.to_vec(),
        ANTHROPIC => anthropic_to_responses,
        CHAT | COPILOT => chat_to_responses,
        _ => return None,
    };
    let from_resp: fn(&[Value]) -> Vec<Value> = match dst {
        RESPONSES => |x| x.to_vec(),
        ANTHROPIC => to_anthropic,
        CHAT | COPILOT => responses_to_chat,
        _ => return None,
    };
    if src == dst {
        return Some(items.to_vec());
    }
    Some(from_resp(&to_resp(items)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_chat() {
        let chat = vec![
            json!({"role": "user", "content": "do it"}),
            json!({"role": "assistant", "content": "ok", "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "bash", "arguments": "{}"}}]}),
            json!({"role": "tool", "tool_call_id": "c1", "content": "[exit 0, 0.0s]"}),
        ];
        let resp = convert(&chat, CHAT, RESPONSES).unwrap();
        assert_eq!(resp.len(), 4);
        assert_eq!(resp[2]["type"], "function_call");
        let back = convert(&resp, RESPONSES, CHAT).unwrap();
        assert_eq!(back, chat);
    }
}
