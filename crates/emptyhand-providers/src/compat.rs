//! OpenAI-compatible servers as a supported target (plan §5.4a): what a server at `api_base` serves, and how long a
//! context each model takes, from the endpoints the common local servers answer.
//!
//! - every server: `GET {base}/models` (`data[].id`; vLLM adds `max_model_len`, some servers `context_length`,
//!   `context_window`, `n_ctx` or `meta.n_ctx_train`)
//! - llama.cpp's `llama-server`: `GET {root}/props` (`default_generation_settings.n_ctx`)
//! - Ollama: `POST {root}/api/show` (`model_info.*.context_length`)
//! - LM Studio: `GET {root}/api/v0/models` (`max_context_length`)
//!
//! Detection never decides anything silently: the caller shows what it found.

use std::time::Duration;

use emptyhand_api::{Cancel, Value, json, py};

use crate::http;

/// One model a server lists.
#[derive(Clone, Debug, PartialEq)]
pub struct ServedModel {
    pub id: String,
    pub context_window: Option<u64>,
}

/// What the probe learned about a server.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Server {
    /// The software, when its answers identify it: llama.cpp, ollama, lmstudio, vllm, or unknown.
    pub kind: String,
    pub models: Vec<ServedModel>,
}

fn root_of(api_base: &str) -> String {
    let base = api_base.trim_end_matches('/');
    base.strip_suffix("/v1").unwrap_or(base).to_string()
}

fn get_json(url: &str, key: Option<&str>, timeout: Duration) -> Option<Value> {
    let mut headers = Vec::new();
    if let Some(k) = key {
        headers.push(("Authorization".to_string(), format!("Bearer {k}")));
    }
    let mut r = http::get(url, &headers, timeout, &Cancel::new()).ok()?;
    if r.status != 200 {
        return None;
    }
    serde_json::from_slice(&r.read_all().ok()?).ok()
}

fn post_json(url: &str, body: &Value, timeout: Duration) -> Option<Value> {
    let payload = serde_json::to_vec(body).ok()?;
    let headers = vec![("Content-Type".to_string(), "application/json".to_string())];
    let mut r = http::post(url, &headers, &payload, timeout, &Cancel::new()).ok()?;
    if r.status != 200 {
        return None;
    }
    serde_json::from_slice(&r.read_all().ok()?).ok()
}

fn as_u64(v: Option<&Value>) -> Option<u64> {
    v.and_then(|x| x.as_u64().or_else(|| x.as_f64().filter(|f| *f > 0.0).map(|f| f as u64))).filter(|n| *n > 0)
}

/// A context length named in a model entry, under the keys the common servers use.
fn entry_window(m: &Value) -> Option<u64> {
    ["max_model_len", "context_length", "context_window", "max_context_length", "n_ctx"]
        .iter()
        .find_map(|k| as_u64(m.get(*k)))
        .or_else(|| as_u64(m.get("meta").and_then(|x| x.get("n_ctx_train"))))
}

/// Ask the server at `api_base` what it serves. None when `/models` does not answer.
pub fn probe(api_base: &str, key: Option<&str>, timeout: Duration) -> Option<Server> {
    let base = api_base.trim_end_matches('/');
    let listed = get_json(&format!("{base}/models"), key, timeout)?;
    let entries =
        listed.get("data").or_else(|| listed.get("models")).and_then(Value::as_array).cloned().unwrap_or_default();
    let mut server = Server { kind: "unknown".into(), models: Vec::new() };
    for m in &entries {
        let id = py::str_or_empty(m.get("id").or_else(|| m.get("model")).or_else(|| m.get("name")));
        if id.is_empty() {
            continue;
        }
        if m.get("owned_by").and_then(Value::as_str) == Some("vllm") {
            server.kind = "vllm".into();
        }
        server.models.push(ServedModel { context_window: entry_window(m), id });
    }
    let root = root_of(base);
    if let Some(props) = get_json(&format!("{root}/props"), key, timeout)
        && let Some(n) = as_u64(props.get("default_generation_settings").and_then(|d| d.get("n_ctx")))
    {
        server.kind = "llama.cpp".into();
        // the running server's window, not the model's training length (meta.n_ctx_train)
        for m in &mut server.models {
            m.context_window = Some(n);
        }
    }
    if server.kind == "unknown"
        && let Some(lm) = get_json(&format!("{root}/api/v0/models"), key, timeout)
        && let Some(list) = lm.get("data").and_then(Value::as_array)
    {
        server.kind = "lmstudio".into();
        for m in &mut server.models {
            let found = list.iter().find(|e| e.get("id").and_then(Value::as_str) == Some(m.id.as_str()));
            m.context_window = m.context_window.or_else(|| found.and_then(|e| as_u64(e.get("max_context_length"))));
        }
    }
    if server.kind == "unknown" && get_json(&format!("{root}/api/version"), key, timeout).is_some() {
        server.kind = "ollama".into();
        for m in &mut server.models {
            if m.context_window.is_none() {
                let show = post_json(&format!("{root}/api/show"), &json!({"model": m.id}), timeout);
                m.context_window = show.and_then(|s| {
                    s.get("model_info").and_then(Value::as_object).and_then(|info| {
                        info.iter().find(|(k, _)| k.ends_with(".context_length")).and_then(|(_, v)| as_u64(Some(v)))
                    })
                });
            }
        }
    }
    Some(server)
}

/// Whether `api_base` points at this machine (where a local server, not a cloud API, is expected).
pub fn is_local(api_base: &str) -> bool {
    http::Url::parse(api_base).is_ok_and(|u| {
        let h = u.host.to_ascii_lowercase();
        h == "localhost" || h == "::1" || h == "0.0.0.0" || h.starts_with("127.")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_from_entries() {
        assert_eq!(entry_window(&json!({"id": "m", "max_model_len": 32768})), Some(32768));
        assert_eq!(entry_window(&json!({"id": "m", "meta": {"n_ctx_train": 40960}})), Some(40960));
        assert_eq!(entry_window(&json!({"id": "m"})), None);
        assert_eq!(root_of("http://127.0.0.1:8080/v1/"), "http://127.0.0.1:8080");
        assert!(is_local("http://localhost:11434/v1") && !is_local("https://api.openai.com/v1"));
    }
}
