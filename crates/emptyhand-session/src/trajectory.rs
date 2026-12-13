//! Sessions as training rows (plan §6.4): what the model was sent, exactly, and what it answered, in the chat format
//! fine-tuning tools read (`{"messages": [...], "tools": [...]}`, OpenAI Chat Completions shapes: assistant
//! `tool_calls`, `tool` results). The rows come from the call trace, which keeps every request as it went out, so a
//! model is tuned on its own harness's wire format, prompt and tools included. Export is opt-in and local.
//!
//! A row is one stretch of conversation: the last request before the history was rewritten (a compaction, an edit,
//! a rewind) or the session's last request, followed by the reply to it. Compaction's own summary requests are left
//! out. A request whose reply failed ends no row.

use std::collections::BTreeMap;
use std::path::Path;

use emptyhand_api::{CHAT, Obj, Value, json};
use emptyhand_core::calltrace::{Reader, read_lines, trace_dir};

fn config_of(d: &Path) -> Obj {
    std::fs::read(d.join("config.json"))
        .ok()
        .and_then(|r| serde_json::from_slice::<Value>(&r).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

fn text_of(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        // a system prompt sent as content blocks (Claude's cache breakpoints)
        Some(Value::Array(blocks)) => {
            blocks.iter().filter_map(|b| b.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join("")
        }
        _ => String::new(),
    }
}

/// A tool definition in Chat Completions form, from any format's.
fn chat_tool(t: &Value) -> Value {
    if t.get("function").is_some() {
        return t.clone();
    }
    let name = t.get("name").cloned().unwrap_or(Value::Null);
    let description = t.get("description").cloned().unwrap_or(json!(""));
    let parameters =
        t.get("parameters").or_else(|| t.get("input_schema")).cloned().unwrap_or(json!({"type": "object"}));
    json!({"type": "function", "function": {"name": name, "description": description, "parameters": parameters}})
}

/// Drop what only a wire needs (Claude's `cache_control` markers) from a value, in place.
fn strip_wire(v: &mut Value) {
    match v {
        Value::Object(m) => {
            m.remove("cache_control");
            m.values_mut().for_each(strip_wire);
        }
        Value::Array(a) => a.iter_mut().for_each(strip_wire),
        _ => {}
    }
}

/// Where a session's outcome is kept: `{"outcome": "pass"|"fail", "by": "eval"|"person", "why": ..., "at": ...}`.
pub const OUTCOME_FILE: &str = "outcome.json";

/// A session's outcome for training: "pass" or "fail" when an eval or a person said so, else "unknown". A trainer
/// keeps the passes and the unknowns and can leave out the failures (rejection sampling).
pub fn outcome(d: &Path) -> String {
    std::fs::read_to_string(d.join(OUTCOME_FILE))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.get("outcome").and_then(Value::as_str).map(str::to_string))
        .filter(|o| o == "pass" || o == "fail")
        .unwrap_or_else(|| "unknown".into())
}

/// Record a session's outcome (`outcome` is "pass" or "fail"; `by` who decided: "eval" or "person").
pub fn set_outcome(d: &Path, outcome: &str, by: &str, why: &str) -> std::io::Result<()> {
    let rec = json!({"outcome": outcome, "by": by, "why": why, "at": jiff::Timestamp::now().to_string()});
    std::fs::write(d.join(OUTCOME_FILE), serde_json::to_string_pretty(&rec).unwrap_or_default() + "\n")
}

/// The training rows of session directory `d`; none when it has no call trace.
#[must_use]
pub fn rows(d: &Path) -> Vec<Value> {
    let cfg = config_of(d);
    let provider_name = cfg.get("provider").and_then(Value::as_str).unwrap_or(emptyhand_api::RESPONSES).to_string();
    let Ok(provider) = emptyhand_providers::get(Some(&provider_name)) else { return Vec::new() };
    let format = provider.format();
    let dir = trace_dir(d);
    let reader = Reader::open(&dir);
    // a reply's output as the provider normalised it: a list of items (kept in the trace by hash) or, for Chat
    // Completions, one message object (kept as it is)
    let mut replies: BTreeMap<u64, Value> = BTreeMap::new();
    for rec in read_lines(&dir.join("requests.jsonl")) {
        if rec.get("kind").and_then(Value::as_str) == Some("response")
            && rec.get("ok") == Some(&json!(true))
            && let Some(n) = rec.get("n").and_then(Value::as_u64)
        {
            let out = match rec.get("output") {
                Some(Value::Array(hs)) => Value::Array(
                    hs.iter().filter_map(|h| h.as_str().map_or(Some(h), |h| reader.blob(h)).cloned()).collect(),
                ),
                Some(other) => other.clone(),
                None => Value::Null,
            };
            replies.insert(n, out);
        }
    }
    let marker: String = emptyhand_core::text::COMPACTION_SYSTEM.chars().take(80).collect();
    let main: Vec<(u64, Value)> = reader
        .requests
        .keys()
        .filter_map(|&n| reader.body(n).map(|b| (n, b)))
        .filter(|(_, b)| marker.is_empty() || !serde_json::to_string(b).unwrap_or_default().contains(&marker))
        .collect();
    let session = d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut out = Vec::new();
    for (i, (n, body)) in main.iter().enumerate() {
        let (rec, list) = &reader.requests[n];
        // a row ends where the next request does not carry this one's items forward unchanged
        let ends = main.get(i + 1).is_none_or(|(next, _)| {
            let next_list = &reader.requests[next].1;
            next_list.len() < list.len() || next_list[..list.len()] != list[..]
        });
        let Some(reply) = replies.get(n).filter(|_| ends) else { continue };
        let key = rec.get("key").and_then(Value::as_str).unwrap_or("input");
        let mut items: Vec<Value> = body.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
        let resp: Obj = json!({"output": reply, "status": "completed"}).as_object().cloned().unwrap_or_default();
        let (said, _, _) = provider.digest(&resp, true);
        items.extend(said);
        let system = match format {
            f if f == CHAT => String::new(),
            f if f == emptyhand_api::ANTHROPIC => text_of(body.get("system")),
            _ => text_of(body.get("instructions")),
        };
        let Some(mut messages) = emptyhand_providers::convert::convert(&items, format, CHAT) else { continue };
        if !system.is_empty() {
            messages.insert(0, json!({"role": "system", "content": system}));
        }
        let mut row = json!({
            "messages": messages,
            "tools": body.get("tools").and_then(Value::as_array).into_iter().flatten().map(chat_tool).collect::<Vec<_>>(),
            "meta": {"session": session, "request": n, "turn": rec.get("turn"), "provider": provider_name,
                     "model": cfg.get("model"), "format": format, "outcome": outcome(d)},
        });
        strip_wire(&mut row);
        out.push(row);
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_session_s_outcome_is_pass_fail_or_unknown() {
        let d = std::env::temp_dir().join(format!("eh-outcome-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("dir");
        assert_eq!(outcome(&d), "unknown");
        set_outcome(&d, "fail", "person", "wrong file").expect("write");
        assert_eq!(outcome(&d), "fail");
        set_outcome(&d, "pass", "eval", "").expect("write");
        assert_eq!(outcome(&d), "pass");
        // anything else written by hand counts as unknown, never as a pass
        std::fs::write(d.join(OUTCOME_FILE), r#"{"outcome": "maybe"}"#).expect("write");
        assert_eq!(outcome(&d), "unknown");
        let _ = std::fs::remove_dir_all(&d);
    }

    use super::*;

    #[test]
    fn tools_take_the_chat_shape_from_every_format() {
        let responses =
            json!({"type": "function", "name": "bash", "description": "d", "parameters": {"type": "object"}});
        let anthropic = json!({"name": "bash", "description": "d", "input_schema": {"type": "object"}});
        let want = json!({"type": "function", "function": {"name": "bash", "description": "d", "parameters": {"type": "object"}}});
        assert_eq!(chat_tool(&responses), want);
        assert_eq!(chat_tool(&anthropic), want);
        assert_eq!(chat_tool(&want), want);
    }
}
