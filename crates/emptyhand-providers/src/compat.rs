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
    probe_for(api_base, key, timeout, None)
}

/// `probe`, asking Ollama for the context window of `only` alone when it is given: a session uses one model, and an
/// Ollama with many models installed would otherwise get one `/api/show` per model on every session start.
pub fn probe_for(api_base: &str, key: Option<&str>, timeout: Duration, only: Option<&str>) -> Option<Server> {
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
        match m.get("owned_by").and_then(Value::as_str) {
            Some("vllm") => server.kind = "vllm".into(),
            // `mylodon serve`: a GGUF on the GPU, with grammar-constrained tool calls and JSON output.
            Some("mylodon") => server.kind = "mylodon".into(),
            _ => {}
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
            if m.context_window.is_none() && only.is_none_or(|o| o == m.id) {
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
    /// A fake Ollama: two models listed, `/api/version` answers, `/api/show` gives each a window and counts who asked.
    fn fake_ollama() -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::{BufRead, BufReader, Read, Write};
        let shown = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = shown.clone();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            for s in listener.incoming().flatten() {
                let mut r = BufReader::new(s.try_clone().expect("clone"));
                let mut first = String::new();
                if r.read_line(&mut first).is_err() {
                    continue;
                }
                let mut len = 0;
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).is_err() || h.trim().is_empty() {
                        break;
                    }
                    if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0; len];
                let _ = r.read_exact(&mut body);
                let path = first.split_whitespace().nth(1).unwrap_or("").to_string();
                let (code, text) = match path.as_str() {
                    "/v1/models" => (200, r#"{"data":[{"id":"a"},{"id":"b"}]}"#.to_string()),
                    "/api/version" => (200, r#"{"version":"0.33"}"#.to_string()),
                    "/api/show" => {
                        let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                        log.lock().expect("log").push(py::str_or_empty(v.get("model")));
                        (200, r#"{"model_info":{"x.context_length":8192}}"#.to_string())
                    }
                    _ => (404, "{}".to_string()),
                };
                let mut s = s;
                let _ =
                    write!(s, "HTTP/1.1 {code} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
            }
        });
        (format!("http://127.0.0.1:{port}/v1"), shown)
    }

    #[test]
    fn mylodon_is_recognised_by_its_models_list() {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            for s in listener.incoming().flatten() {
                let mut r = BufReader::new(s.try_clone().expect("clone"));
                let mut first = String::new();
                let _ = r.read_line(&mut first);
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).is_err() || h.trim().is_empty() {
                        break;
                    }
                }
                let (code, text) = if first.contains(" /v1/models ") {
                    (
                        200,
                        r#"{"object":"list","data":[{"id":"qwen3-4b","object":"model","owned_by":"mylodon","context_length":4096}]}"#,
                    )
                } else {
                    (404, "{}")
                };
                let mut s = s;
                let _ =
                    write!(s, "HTTP/1.1 {code} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
            }
        });
        let s = probe(&format!("http://127.0.0.1:{port}/v1"), None, Duration::from_secs(5)).expect("probe");
        assert_eq!(s.kind, "mylodon");
        // the window, once `mylodon serve` reports it (a `context_length` per model)
        assert_eq!(s.models[0].context_window, Some(4096));
    }

    #[test]
    fn a_session_asks_ollama_about_its_own_model_only() {
        let (base, shown) = fake_ollama();
        let s = probe_for(&base, None, Duration::from_secs(5), Some("a")).expect("probe");
        assert_eq!(s.kind, "ollama");
        assert_eq!(*shown.lock().expect("log"), ["a"], "one /api/show, for the model in use");
        assert_eq!(s.models.iter().find(|m| m.id == "a").and_then(|m| m.context_window), Some(8192));
        shown.lock().expect("log").clear();
        // `emptyhand models` lists every model with its window: there every model is asked about.
        probe(&base, None, Duration::from_secs(5)).expect("probe");
        assert_eq!(*shown.lock().expect("log"), ["a", "b"]);
    }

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
