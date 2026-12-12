//! Opt-in, provider-neutral rolling summaries; native recent messages stay intact. Off, it is still the last resort at
//! the window's edge. Upstream's `runtime/compaction.py`, which adapts pi-mono (MIT, Copyright (c) 2026 Earendil Inc.;
//! see THIRD_PARTY_NOTICES.md).

use emptyhand_api::{CHAT, Obj, Value, json, py};

use crate::text::{COMPACTION_FORMAT, COMPACTION_PREFIX, COMPACTION_SPLIT_FORMAT, COMPACTION_SUFFIX};

const BUDGETS: &[&str] = &["threshold_tokens", "reserve_tokens", "keep_recent_tokens"];

pub fn defaults() -> Obj {
    json!({"enabled": false, "threshold_tokens": null, "reserve_tokens": 16384, "keep_recent_tokens": 20000})
        .as_object()
        .cloned()
        .expect("object")
}

fn budgets(obj: &Obj) -> Result<(), String> {
    for key in BUDGETS {
        let Some(n) = obj.get(*key) else { continue };
        if *key == "threshold_tokens" && n.is_null() {
            continue;
        }
        let min = i64::from(*key == "threshold_tokens");
        let ok = n.as_i64().filter(|_| n.is_i64() || n.is_u64()).is_some_and(|v| v >= min && v < (1i64 << 53));
        if !ok {
            let label = if *key == "threshold_tokens" { "positive" } else { "non-negative" };
            return Err(format!("compaction.{key} must be a {label} safe integer"));
        }
    }
    Ok(())
}

/// Upstream `validate`: the compaction setting, or why it is unusable.
pub fn validate(value: Option<&Value>) -> Result<Obj, String> {
    let obj = match value {
        None | Some(Value::Null) => return Ok(Obj::new()),
        Some(Value::Object(o)) => o,
        Some(_) => return Err("compaction must be a JSON object".into()),
    };
    let allowed = ["enabled", "threshold_tokens", "reserve_tokens", "keep_recent_tokens", "model_overrides"];
    if obj.keys().any(|k| !allowed.contains(&k.as_str())) {
        return Err("unknown compaction setting".into());
    }
    if obj.get("enabled").is_some_and(|e| !e.is_boolean()) {
        return Err("compaction.enabled must be true or false".into());
    }
    budgets(obj)?;
    match obj.get("model_overrides") {
        None => {}
        Some(Value::Object(over)) => {
            for (key, entry) in over {
                let Value::Object(e) = entry else {
                    return Err("compaction.model_overrides uses provider/model keys and object values".into());
                };
                if !key.contains('/') {
                    return Err("compaction.model_overrides uses provider/model keys and object values".into());
                }
                if e.keys().any(|k| !BUDGETS.contains(&k.as_str())) {
                    return Err("model compaction overrides only accept token budgets".into());
                }
                budgets(e)?;
            }
        }
        Some(_) => return Err("compaction.model_overrides must be an object".into()),
    }
    Ok(obj.clone())
}

pub fn settings(cfg: &Obj) -> Obj {
    let value = validate(cfg.get("compaction")).unwrap_or_default();
    let mut result = defaults();
    for (k, v) in &value {
        if k != "model_overrides" {
            result.insert(k.clone(), v.clone());
        }
    }
    let provider = cfg.get("provider").map_or_else(|| "openai-responses".to_string(), |p| py::str_of(Some(p)));
    let key = format!("{provider}/{}", cfg.get("model").map_or_else(String::new, |m| py::str_of(Some(m))));
    if let Some(Value::Object(o)) = value.get("model_overrides").and_then(|m| m.get(&key)) {
        for (k, v) in o {
            result.insert(k.clone(), v.clone());
        }
    }
    result
}

pub fn threshold(cfg: &Obj, resolved: &Obj) -> Option<i64> {
    let fixed = resolved.get("threshold_tokens").and_then(Value::as_i64);
    match cfg.get("context_window").and_then(Value::as_i64).filter(|w| *w > 0) {
        Some(window) => {
            let reserve = resolved.get("reserve_tokens").and_then(Value::as_i64).unwrap_or(16384);
            let limit = (window - reserve).max(1);
            Some(fixed.map_or(limit, |f| f.min(limit)))
        }
        None => fixed,
    }
}

pub fn text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a
            .iter()
            .filter(|p| {
                matches!(py::get(p, "type").and_then(Value::as_str), Some("text" | "input_text" | "output_text"))
            })
            .map(|p| py::str_or_empty(py::get(p, "text")))
            .collect(),
        _ => String::new(),
    }
}

/// A rough token count: characters over four, images as 4,800 characters, opaque fields left out.
pub fn estimate(value: &Value) -> i64 {
    (estimate_chars(value) + 3) / 4
}

fn estimate_chars(value: &Value) -> i64 {
    fn chars(v: &Value) -> i64 {
        match v {
            Value::String(s) => s.chars().count() as i64,
            Value::Array(a) => a.iter().map(chars).sum(),
            Value::Object(o) => {
                if matches!(o.get("type").and_then(Value::as_str), Some("image" | "input_image" | "image_url")) {
                    return 4800;
                }
                o.iter()
                    .filter(|(k, _)| {
                        !matches!(k.as_str(), "id" | "signature" | "encrypted_content" | "thought_signature")
                    })
                    .map(|(_, x)| chars(x))
                    .sum()
            }
            _ => 0,
        }
    }
    chars(value)
}

/// `estimate(items)` on the list as a whole, as upstream calls it: one rounding, not one per item.
pub fn estimate_items(items: &[Value]) -> i64 {
    let chars: i64 = items.iter().map(estimate_chars).sum();
    (chars + 3) / 4
}

/// `json.dumps(value, ensure_ascii=False, sort_keys=True)` hashed.
pub fn fingerprint(value: &Value) -> String {
    fn sorted(v: &Value) -> Value {
        match v {
            Value::Object(o) => {
                let mut keys: Vec<&String> = o.keys().collect();
                keys.sort();
                Value::Object(keys.into_iter().map(|k| (k.clone(), sorted(&o[k]))).collect())
            }
            Value::Array(a) => Value::Array(a.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    crate::calltrace::sha_hex(py::dumps(&sorted(value), false).as_bytes())
}

/// The request-side inputs a usage baseline is only valid for.
pub fn request_fingerprint(cfg: &Obj, provider: &str, prompt: &str, tools: &[Value]) -> String {
    fingerprint(&json!([cfg.get("model").cloned().unwrap_or(Value::Null), provider, prompt, tools]))
}

pub fn usage_checkpoint(items: &[Value], request: String) -> Obj {
    json!({"count": items.len(), "prefix": fingerprint(&Value::Array(items.to_vec())), "request": request})
        .as_object()
        .cloned()
        .expect("object")
}

/// The context's size in tokens: the last request's reported usage plus an estimate of what came after it, when that
/// baseline still describes this transcript; else an estimate of everything.
pub fn context_tokens(meta: &Obj, items: &[Value], prompt: &str, tools: &[Value], request: String) -> i64 {
    let baseline = meta.get("compaction_usage").and_then(Value::as_object);
    if let Some(b) = baseline {
        let count = b.get("count").and_then(Value::as_u64).unwrap_or(0) as usize;
        let tokens = b.get("tokens").and_then(Value::as_i64).unwrap_or(0);
        if tokens > 0
            && count <= items.len()
            && b.get("prefix").and_then(Value::as_str)
                == Some(fingerprint(&Value::Array(items[..count].to_vec())).as_str())
            && b.get("request").and_then(Value::as_str) == Some(request.as_str())
        {
            return tokens + estimate_items(&items[count..]);
        }
    }
    estimate(&json!(prompt)) + estimate(&Value::Array(tools.to_vec())) + estimate_items(items)
}

fn calls_and_results(item: &Value) -> (Vec<Value>, Vec<Value>) {
    let (mut calls, mut results) = (Vec::new(), Vec::new());
    let get = |k: &str| item.get(k).cloned().unwrap_or(Value::Null);
    match item.get("type").and_then(Value::as_str) {
        Some("function_call") => calls.push(get("call_id")),
        Some("function_call_output") => results.push(get("call_id")),
        _ => {}
    }
    if item.get("role").and_then(Value::as_str) == Some("tool") {
        results.push(get("tool_call_id"));
    }
    for c in item.get("tool_calls").and_then(Value::as_array).cloned().unwrap_or_default() {
        calls.push(c.get("id").cloned().unwrap_or(Value::Null));
    }
    if let Some(Value::Array(blocks)) = item.get("content") {
        for b in blocks.iter().filter(|b| b.is_object()) {
            match b.get("type").and_then(Value::as_str) {
                Some("tool_use") => calls.push(b.get("id").cloned().unwrap_or(Value::Null)),
                Some("tool_result") => results.push(b.get("tool_use_id").cloned().unwrap_or(Value::Null)),
                _ => {}
            }
        }
    }
    (calls, results)
}

fn user_start(item: &Value) -> bool {
    let t = text(item.get("content"));
    item.get("role").and_then(Value::as_str) == Some("user")
        && calls_and_results(item).1.is_empty()
        && !t.starts_with("[harness]")
        && !t.starts_with(COMPACTION_PREFIX)
}

/// Where to cut: the history to summarize, the start of a split turn, and the items kept as they are.
pub struct Prepared {
    pub previous: String,
    pub history: Vec<Value>,
    pub prefix: Vec<Value>,
    pub kept: Vec<Value>,
}

pub fn prepare(items: &[Value], keep_tokens: i64) -> Option<Prepared> {
    let first = items.first().map(|i| text(i.get("content"))).unwrap_or_default();
    let summarized = first.starts_with(COMPACTION_PREFIX) && first.ends_with(COMPACTION_SUFFIX);
    let start = usize::from(summarized);
    let previous = if summarized {
        first[COMPACTION_PREFIX.len()..first.len() - COMPACTION_SUFFIX.len()].to_string()
    } else {
        String::new()
    };
    let mut pending: Vec<Value> = Vec::new();
    let mut valid = Vec::new();
    let empty = json!({});
    for (i, item) in items.iter().enumerate() {
        let (calls, results) = calls_and_results(item);
        let before = if i > 0 { &items[i - 1] } else { &empty };
        let t = item.get("type").and_then(Value::as_str);
        let assistant = item.get("role").and_then(Value::as_str) == Some("assistant")
            || matches!(t, Some("reasoning" | "function_call"));
        let bt = before.get("type").and_then(Value::as_str);
        let continuation = matches!(bt, Some("reasoning" | "function_call"))
            || before.get("role").and_then(Value::as_str) == Some("assistant");
        if i >= start && pending.is_empty() && results.is_empty() && (user_start(item) || (assistant && !continuation))
        {
            valid.push(i);
        }
        for c in calls {
            if !pending.contains(&c) {
                pending.push(c);
            }
        }
        pending.retain(|p| !results.contains(p));
    }
    if !pending.is_empty() {
        return None;
    }
    let (mut total, mut target) = (0, items.len());
    for i in (start..items.len()).rev() {
        total += estimate(&items[i]);
        target = i;
        if total >= keep_tokens {
            break;
        }
    }
    let cut = *valid.iter().rfind(|&&i| start < i && i <= target)?;
    let turn_start = (start..=cut).filter(|&i| user_start(&items[i])).max().unwrap_or(start);
    let split = !user_start(&items[cut]) && turn_start < cut;
    Some(Prepared {
        previous,
        history: items[start..if split { turn_start } else { cut }].to_vec(),
        prefix: if split { items[turn_start..cut].to_vec() } else { Vec::new() },
        kept: items[cut..].to_vec(),
    })
}

fn title(s: &str) -> String {
    let mut out = String::new();
    let mut up = true;
    for c in s.chars() {
        if c.is_alphabetic() {
            if up {
                out.extend(c.to_uppercase())
            } else {
                out.extend(c.to_lowercase())
            }
            up = false;
        } else {
            out.push(c);
            up = true;
        }
    }
    out
}

/// The conversation as text for the summary prompt. Conversion is only for this prompt.
pub fn serialize(items: &[Value], provider: &str) -> String {
    let items = if provider == CHAT { emptyhand_providers::convert::chat_to_responses(items) } else { items.to_vec() };
    let mut lines = Vec::new();
    for item in &items {
        match item.get("type").and_then(Value::as_str) {
            Some("reasoning") => continue,
            Some("function_call") => {
                let args =
                    if py::truthy(item.get("arguments")) { py::str_of(item.get("arguments")) } else { "{}".into() };
                lines.push(format!("[Assistant tool call]: {}({args})", py::str_of(item.get("name"))));
            }
            Some("function_call_output") => {
                let mut output = match item.get("output") {
                    Some(Value::String(s)) => s.clone(),
                    other => text(other),
                };
                let n = output.chars().count();
                if n > 2000 {
                    output = format!("{}\n[... {} more characters truncated]", py::take_chars(&output, 2000), n - 2000);
                }
                lines.push(format!("[Tool result]: {output}"));
            }
            _ => {
                let content = text(item.get("content"));
                if !content.is_empty() {
                    let role = item.get("role").map_or_else(|| "user".to_string(), |r| py::str_of(Some(r)));
                    lines.push(format!("[{}]: {content}", title(&role)));
                }
            }
        }
    }
    lines.join("\n\n")
}

pub fn prompt(items: &[Value], provider: &str, previous: &str, split: bool) -> String {
    let mut result = format!("<conversation>\n{}\n</conversation>\n\n", serialize(items, provider));
    if !previous.is_empty() {
        result.push_str(&format!("<previous-summary>\n{previous}\n</previous-summary>\n\n"));
    }
    result + if split { COMPACTION_SPLIT_FORMAT } else { COMPACTION_FORMAT }
}
