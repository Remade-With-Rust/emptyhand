//! Helpers shared by the providers (upstream: the module-level functions of providers.py).

use std::time::Duration;

use emptyhand_api::py::{self, truthy};
use emptyhand_api::{NetKind, Obj, Request, SendError, Value, Wire, json};

use crate::http;
use crate::sse::SseReader;

/// `deployment`: the name a request carries for *model*. `accounts` maps a gateway prefix to one account behind it;
/// LiteLLM names that deployment `<prefix without its dash>/<model>@<account>`.
pub fn deployment(model: Option<&Value>, accounts: Option<&Value>) -> String {
    let name = py::str_or_empty(model);
    if let Some(map) = accounts.and_then(Value::as_object) {
        for (prefix, account) in map {
            if !prefix.is_empty()
                && truthy(Some(account))
                && name.starts_with(prefix.as_str())
                && name.len() > prefix.len()
            {
                return format!(
                    "{}/{}@{}",
                    prefix.trim_end_matches('-'),
                    &name[prefix.len()..],
                    py::str_of(Some(account))
                );
            }
        }
    }
    name
}

static SAVED_KEYS: std::sync::OnceLock<fn(&str) -> Option<String>> = std::sync::OnceLock::new();

/// Where saved keys come from (`emptyhand login <service>`): set once by the binary that has the key store.
pub fn set_saved_keys(f: fn(&str) -> Option<String>) {
    let _ = SAVED_KEYS.set(f);
}

/// The key named *env_name*: from the environment, else the one saved under that name.
pub fn api_key(env_name: Option<&str>) -> Option<String> {
    let name = env_name.filter(|n| !n.is_empty())?;
    std::env::var(name).ok().filter(|v| !v.is_empty()).or_else(|| SAVED_KEYS.get().and_then(|f| f(name)))
}

/// Supported image MIME sniffed from the leading bytes, or "" when the payload is not one.
pub fn image_mime(data: &[u8]) -> &'static str {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if data.starts_with(b"\xff\xd8\xff") {
        "image/jpeg"
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        "image/gif"
    } else if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        "image/webp"
    } else {
        ""
    }
}

/// `Retry-After` in seconds: a number, or an HTTP date.
pub fn retry_after_header(value: Option<&str>) -> Option<f64> {
    let raw = value?.trim();
    if let Ok(s) = raw.parse::<f64>() {
        return s.is_finite().then_some(s.max(0.0));
    }
    let when = jiff::fmt::rfc2822::parse(raw).ok()?;
    let secs = (when.timestamp().as_millisecond() - jiff::Timestamp::now().as_millisecond()) as f64 / 1000.0;
    Some(secs.max(0.0))
}

/// Unused outside Claude for now: whether a model takes mid-conversation system messages.
pub fn take_system_note(_model: &str) -> bool {
    false
}

/// `response_timeout`: the idle timeout of a call.
pub fn response_timeout(cfg: &Obj) -> Duration {
    let ms = match cfg.get("stream_idle_timeout_ms") {
        None | Some(Value::Null) => 300_000.0,
        Some(v) => py::float_of(v).unwrap_or(300_000.0),
    };
    Duration::from_secs_f64((ms / 1000.0).max(0.001))
}

/// `_text`: the text of output parts (`text` and `output_text`).
pub fn text_of(parts: Option<&Value>) -> String {
    match parts {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a
            .iter()
            .filter(|p| matches!(py::get(p, "type").and_then(Value::as_str), Some("text" | "output_text")))
            .map(|p| py::get(p, "text").and_then(Value::as_str).unwrap_or(""))
            .collect(),
        _ => String::new(),
    }
}

/// `_plain`: the text of any content, input parts included.
pub fn plain(content: Option<&Value>) -> String {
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

/// `{"error": err}` as upstream's `json.dumps` writes it.
pub fn error_body(err: &Value) -> String {
    py::dumps(&json!({ "error": err }), true)
}

/// `check_json_reply`: a non-streamed 200 reply must be a finished response; an error body is a stream failure.
pub fn check_json_reply(data: Value, complete: impl Fn(&Obj) -> bool) -> Result<Obj, SendError> {
    let Value::Object(obj) = data else {
        let kind = match data {
            Value::Array(_) => "list",
            Value::String(_) => "str",
            Value::Number(ref n) if n.is_f64() => "float",
            Value::Number(_) => "int",
            Value::Bool(_) => "bool",
            _ => "NoneType",
        };
        return Err(SendError::StreamInterrupted(format!("the API returned {kind} instead of a response object")));
    };
    if truthy(obj.get("error")) {
        let err = match &obj["error"] {
            Value::Object(_) => obj["error"].clone(),
            other => json!({ "message": py::str_of(Some(other)) }),
        };
        let code = err
            .get("code")
            .filter(|c| truthy(Some(c)))
            .or_else(|| err.get("type"))
            .filter(|c| truthy(Some(c)))
            .map(|c| py::str_of(Some(c)));
        return Err(SendError::stream_failure(code, error_body(&err)));
    }
    if !complete(&obj) {
        let shown = py::dumps(&Value::Object(obj.clone()), true);
        return Err(SendError::StreamInterrupted(format!(
            "the API returned an unfinished response: {}",
            py::take_chars(&shown, 500)
        )));
    }
    Ok(obj)
}

/// What `_post` got back: an assembled stream, or a JSON body.
pub enum Posted {
    Stream(Obj),
    Json(Value),
}

/// `_post`: POST a JSON body; read a stream when one was asked for (the ChatGPT route sends no Content-Type), else JSON.
pub fn post(
    req: &Request<'_>,
    wire: &mut dyn Wire,
    url: &str,
    mut headers: Vec<(String, String)>,
    body: &Value,
    read_stream: &mut dyn FnMut(&mut SseReader<'_>, &mut dyn Wire) -> Result<Obj, SendError>,
) -> Result<Posted, SendError> {
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("user-agent")) {
        headers.push(("User-Agent".into(), wire.user_agent().to_string()));
    }
    let payload = serde_json::to_vec(body).map_err(|e| SendError::BadJson(e.to_string()))?;
    let cancel = wire.cancel().clone();
    let result = (|| {
        let mut resp =
            http::post(url, &headers, &payload, response_timeout(req.cfg), &cancel).map_err(|e| net(&cancel, e))?;
        if resp.status >= 300 {
            let raw = resp.read_all().unwrap_or_default();
            return Err(SendError::Http {
                status: resp.status,
                body: String::from_utf8_lossy(&raw).into_owned(),
                retry_after: retry_after_header(resp.header("Retry-After")),
            });
        }
        wire.started();
        let ctype = resp.header("Content-Type").unwrap_or("").to_string();
        let stream = truthy(body.get("stream"));
        if ctype.contains("event-stream") || (stream && !ctype.contains("json")) {
            let retry = retry_after_header(resp.header("Retry-After"));
            let mut reader = SseReader::new(&mut *resp.body);
            return match read_stream(&mut reader, wire) {
                Err(SendError::StreamFailure { code, body, retry_after: None }) => {
                    Err(SendError::StreamFailure { code, body, retry_after: retry })
                }
                Err(SendError::Net(e)) => Err(net(&cancel, e)),
                other => other.map(Posted::Stream),
            };
        }
        let raw =
            http::read_to_end_max(&mut resp.body, http::BODY_MAX).map_err(|e| net(&cancel, http::io_error(&e)))?;
        let text = String::from_utf8(raw).map_err(|e| SendError::BadJson(e.to_string()))?;
        serde_json::from_str(&text).map(Posted::Json).map_err(|e| SendError::BadJson(e.to_string()))
    })();
    cancel.untrack_all();
    result
}

fn net(cancel: &emptyhand_api::Cancel, e: emptyhand_api::NetError) -> SendError {
    if cancel.is_set() { SendError::Cancelled } else { SendError::Net(e) }
}

/// A network error for a body read that failed partway.
pub fn stream_io(e: &std::io::Error) -> SendError {
    let n = http::io_error(e);
    if n.kind == NetKind::Other && e.kind() == std::io::ErrorKind::Interrupted {
        return SendError::Cancelled;
    }
    SendError::Net(n)
}
