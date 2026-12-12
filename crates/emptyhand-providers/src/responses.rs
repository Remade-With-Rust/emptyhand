//! The OpenAI Responses API. The transcript is the `input` item list.

use emptyhand_api::py::{self, truthy};
use emptyhand_api::{Call, Obj, Provider, RESPONSES, Request, SendError, Value, Wire, json};

use crate::sse::SseReader;
use crate::util::{self, Posted, check_json_reply, deployment, error_body, text_of};

/// Upstream's IMAGE_REMOVED marker (frozen text).
pub const IMAGE_REMOVED: &str =
    "[harness] an attached image was removed because the API rejected it as invalid image data]";

/// Output items go back without their IDs: with store=false nothing refers to them, and an upstream that pools
/// connections rejects an ID minted on another connection.
const UNSENT_ID: &[&str] = &["message", "reasoning", "function_call"];

#[derive(Default)]
pub struct Responses;

fn kind(it: &Value) -> Option<&str> {
    py::get(it, "type").and_then(Value::as_str)
}

/// Whether a call with this config over this wire steers a running response with what the person types meanwhile.
pub fn steers(cfg: &Obj, wire: &dyn Wire) -> bool {
    Responses::steerable(cfg, wire)
}

impl Responses {
    /// What of the transcript can go out: a reasoning item without its encrypted content would fail every request.
    pub fn sendable(items: &[Value]) -> Vec<Value> {
        items
            .iter()
            .filter(|it| {
                !(it.is_object() && kind(it) == Some("reasoning") && !truthy(py::get(it, "encrypted_content")))
            })
            .cloned()
            .collect()
    }

    pub fn body(&self, req: &Request<'_>, plan: bool) -> Value {
        let cfg = req.cfg;
        let items: Vec<Value> = Self::sendable(req.items)
            .into_iter()
            .map(|it| match &it {
                Value::Object(o) if kind(&it).is_some_and(|k| UNSENT_ID.contains(&k)) && o.contains_key("id") => {
                    Value::Object(o.iter().filter(|(k, _)| *k != "id").map(|(k, v)| (k.clone(), v.clone())).collect())
                }
                _ => it,
            })
            .collect();
        let effort =
            if truthy(cfg.get("reasoning_effort")) { cfg["reasoning_effort"].clone() } else { json!("medium") };
        let mut body = Obj::new();
        body.insert("model".into(), json!(deployment(cfg.get("model"), cfg.get("accounts"))));
        body.insert("instructions".into(), json!(req.prompt));
        body.insert("input".into(), Value::Array(items));
        body.insert("tools".into(), Value::Array(req.tools.to_vec()));
        body.insert("parallel_tool_calls".into(), json!(get_or_true(cfg, "parallel_tool_calls")));
        body.insert("reasoning".into(), json!({ "effort": effort }));
        body.insert("store".into(), json!(false));
        body.insert("include".into(), json!(["reasoning.encrypted_content"]));
        body.insert("stream".into(), json!(get_or_true(cfg, "stream") || plan));
        if cfg.get("service_tier").is_some_and(|v| !v.is_null()) {
            body.insert("service_tier".into(), cfg["service_tier"].clone());
        }
        if truthy(cfg.get("reasoning_summary")) {
            body["reasoning"]["summary"] = cfg["reasoning_summary"].clone();
        }
        if get_or_true(cfg, "prompt_cache_key") {
            body.insert("prompt_cache_key".into(), json!(req.session_id));
        }
        if truthy(cfg.get("max_output_tokens")) && !plan {
            body.insert("max_output_tokens".into(), json!(py::int_of(&cfg["max_output_tokens"]).unwrap_or(0)));
        }
        Value::Object(body)
    }

    /// Assemble a streamed Responses call into the response object a non-streamed call returns.
    pub fn read_stream(r: &mut SseReader<'_>, wire: &mut dyn Wire) -> Result<Obj, SendError> {
        let mut items: Vec<(i64, Value)> = Vec::new();
        while let Some((event, data)) = r.next_event()? {
            if data.trim() == "[DONE]" {
                break;
            }
            let Ok(d) = serde_json::from_str::<Value>(&data) else { continue };
            if !d.is_object() {
                continue;
            }
            let kind =
                d.get("type").filter(|t| truthy(Some(t))).map(|t| py::str_of(Some(t))).or(event).unwrap_or_default();
            wire.on_stream(&kind, &d)?;
            match kind.as_str() {
                "response.output_item.done" if d.get("item").is_some_and(Value::is_object) => {
                    let n = items.len() as i64;
                    let idx = d.get("output_index").and_then(py::int_of).unwrap_or(n);
                    items.push((idx, d["item"].clone()));
                }
                "response.completed" | "response.incomplete" => {
                    let mut final_ = match d.get("response") {
                        Some(Value::Object(o)) => o.clone(),
                        _ => Obj::new(),
                    };
                    if !items.is_empty() {
                        items.sort_by_key(|p| p.0);
                        final_.insert("output".into(), Value::Array(items.into_iter().map(|p| p.1).collect()));
                    }
                    return Ok(final_);
                }
                "response.failed" => {
                    let err = d
                        .get("response")
                        .and_then(|r| r.get("error"))
                        .filter(|e| truthy(Some(e)))
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                    let code = err.get("code").filter(|c| !c.is_null()).map(|c| py::str_of(Some(c)));
                    return Err(SendError::stream_failure(code, error_body(&err)));
                }
                "error" => {
                    let code = d
                        .get("code")
                        .filter(|c| truthy(Some(c)))
                        .or_else(|| d.get("error").and_then(|e| e.get("code")))
                        .filter(|c| !c.is_null())
                        .map(|c| py::str_of(Some(c)));
                    return Err(SendError::stream_failure(code, data));
                }
                _ => {}
            }
        }
        Err(SendError::StreamInterrupted("the stream ended before response.completed".into()))
    }
}

/// `bool(cfg.get(key, True))`.
pub(crate) fn get_or_true(cfg: &Obj, key: &str) -> bool {
    match cfg.get(key) {
        None => true,
        v => truthy(v),
    }
}

/// `str(uuid.UUID(hex))`: the session id in its hyphenated form.
pub(crate) fn hyphenated(id: &str) -> String {
    if id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
        let h = id.to_ascii_lowercase();
        format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
    } else {
        id.to_string()
    }
}

impl Provider for Responses {
    fn name(&self) -> &'static str {
        RESPONSES
    }
    fn api_base(&self) -> &'static str {
        "https://api.openai.com/v1"
    }
    fn api_key_env(&self) -> &'static str {
        "OPENAI_API_KEY"
    }
    fn image_part(&self) -> &'static str {
        "an input_image part"
    }

    fn user(&self, parts: Vec<Value>) -> Value {
        json!({"type": "message", "role": "user", "content": parts})
    }

    fn note(&self, text: &str) -> Value {
        json!({"type": "message", "role": "developer", "content": [{"type": "input_text", "text": text}]})
    }

    fn tool_result(&self, call_id: &Value, output: &str) -> Value {
        json!({"type": "function_call_output", "call_id": call_id, "output": output})
    }

    /// Each output goes after the run of calls and outputs its call belongs to.
    fn pair_calls(&self, items: &mut Vec<Value>, text: &str) -> usize {
        let have: Vec<Value> = items
            .iter()
            .filter(|it| kind(it) == Some("function_call_output"))
            .map(|it| it.get("call_id").cloned().unwrap_or(Value::Null))
            .collect();
        let mut out = Vec::with_capacity(items.len());
        let mut pending: Vec<Value> = Vec::new();
        let mut added = 0;
        let end = json!({});
        for it in items.iter().chain(std::iter::once(&end)) {
            let t = kind(it);
            if !pending.is_empty() && !matches!(t, Some("function_call" | "function_call_output")) {
                added += pending.len();
                for c in pending.drain(..) {
                    out.push(json!({"type": "function_call_output", "call_id": c, "output": text}));
                }
            }
            if it.as_object().is_some_and(|o| !o.is_empty()) {
                out.push(it.clone());
            }
            let id = it.get("call_id").cloned().unwrap_or(Value::Null);
            if t == Some("function_call") && !have.contains(&id) {
                pending.push(id);
            }
        }
        *items = out;
        added
    }

    fn digest(&self, resp: &Obj, keep_reasoning: bool) -> (Vec<Value>, Vec<Call>, String) {
        let mut kept = Vec::new();
        let mut text = String::new();
        let output: &[Value] = resp.get("output").and_then(Value::as_array).map_or(&[], Vec::as_slice);
        let pick = |it: &Value, keys: &[&str]| -> Value {
            Value::Object(keys.iter().filter_map(|k| it.get(*k).map(|v| ((*k).to_string(), v.clone()))).collect())
        };
        for it in output {
            match kind(it) {
                Some("reasoning") => {
                    if keep_reasoning && truthy(it.get("encrypted_content")) {
                        kept.push(pick(it, &["type", "id", "summary", "encrypted_content", "content"]));
                    }
                }
                Some("message") if py::get(it, "role").and_then(Value::as_str) == Some("user") => kept.push(it.clone()),
                Some("message") => {
                    kept.push(json!({"type": "message",
                                     "role": it.get("role").cloned().unwrap_or(json!("assistant")),
                                     "id": it.get("id").cloned().unwrap_or(Value::Null),
                                     "content": it.get("content").cloned().unwrap_or(json!([]))}));
                    text.push_str(&text_of(it.get("content")));
                }
                Some("function_call") => kept.push(pick(it, &["type", "id", "call_id", "name", "arguments"])),
                _ => kept.push(it.clone()),
            }
        }
        let calls = output
            .iter()
            .filter(|it| kind(it) == Some("function_call"))
            .map(|it| Call {
                call_id: it.get("call_id").cloned().unwrap_or(Value::Null),
                name: it.get("name").cloned().unwrap_or(Value::Null),
                arguments: if truthy(it.get("arguments")) { py::str_of(it.get("arguments")) } else { "{}".into() },
                invalid: None,
            })
            .collect();
        (kept, calls, text)
    }

    fn open_calls(&self, items: &[Value]) -> Vec<Value> {
        let answered: Vec<&Value> =
            items.iter().filter(|i| kind(i) == Some("function_call_output")).filter_map(|i| i.get("call_id")).collect();
        items
            .iter()
            .filter(|i| kind(i) == Some("function_call"))
            .map(|i| i.get("call_id").cloned().unwrap_or(Value::Null))
            .filter(|id| !answered.contains(&id))
            .collect()
    }

    fn strip_images(&self, items: &mut [Value]) -> usize {
        let mut removed = 0;
        for it in items.iter_mut() {
            let Some(Value::Array(content)) = it.get_mut("content") else { continue };
            for part in content.iter_mut() {
                if kind(part) == Some("input_image") {
                    removed += 1;
                    *part = json!({"type": "input_text", "text": IMAGE_REMOVED});
                }
            }
        }
        removed
    }

    fn strip_reasoning(&self, items: &mut Vec<Value>) -> usize {
        let before = items.len();
        items.retain(|it| kind(it) != Some("reasoning"));
        before - items.len()
    }

    fn send(
        &mut self,
        req: &Request<'_>,
        wire: &mut dyn Wire,
        token: Option<&str>,
        auth_kind: &str,
    ) -> Result<Obj, SendError> {
        let cfg = req.cfg;
        let body = self.body(req, auth_kind == "chatgpt");
        let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
        if let Some(t) = token {
            headers.push(("Authorization".into(), format!("Bearer {t}")));
        }
        if get_or_true(cfg, "prompt_cache_key") {
            // Session affinity: without it the ChatGPT route sent each call to a different cache (upstream note).
            headers.push(("session_id".into(), hyphenated(req.session_id)));
        }
        let url = format!("{}/responses", py::str_of(cfg.get("api_base")).trim_end_matches('/'));
        wire.sending(&body, "input", None);
        if Self::steerable(cfg, wire) {
            match self.send_ws(req, wire, &url, &headers, &body) {
                Ok(out) => return Ok(out),
                Err(WsFail::Send(e)) => return Err(e),
                Err(WsFail::Refused { status, body, headers }) => {
                    if status == 401 || status == 429 || status >= 500 {
                        let ra = headers
                            .iter()
                            .find(|(k, _)| k == "retry-after")
                            .and_then(|(_, v)| util::retry_after_header(Some(v)));
                        return Err(SendError::Http { status, body, retry_after: ra });
                    }
                    wire.fallback_http(&format!("WebSocket mode refused (HTTP {status})."));
                }
                Err(WsFail::Connection(detail)) => {
                    if wire.cancel().is_set() {
                        return Err(SendError::Cancelled);
                    }
                    // Corporate proxies or firewalls often block WebSocket upgrades: fall back to HTTP SSE.
                    wire.fallback_http(&format!("WebSocket connection failed ({detail})."));
                }
            }
        }
        wire.set_transport("http");
        let out = util::post(req, wire, &url, headers, &body, &mut |r, w| Self::read_stream(r, w))?;
        match out {
            Posted::Stream(o) => check_json_reply(Value::Object(o), complete),
            Posted::Json(v) => check_json_reply(v, complete),
        }
    }
}

/// Why a call over the WebSocket mode did not happen there.
enum WsFail {
    /// The server did not switch protocols.
    Refused { status: u16, body: String, headers: Vec<(String, String)> },
    /// No connection, or it broke before the request went out: HTTP takes over.
    Connection(String),
    /// The call failed once under way.
    Send(SendError),
}

#[derive(Default)]
struct SteerState {
    current: Option<String>,
    pending: Vec<String>,
    accepted: Vec<String>,
    early: Vec<String>,
    open: bool,
}

impl Responses {
    /// Whether this call goes over the WebSocket mode, where a message typed while the model works steers the running
    /// response (`response.steer`). Only for an interface someone types into, and by default only where it exists:
    /// the GPT-6 family at OpenAI itself. `mid_turn_steering`: "auto", true or false.
    fn steerable(cfg: &Obj, wire: &dyn Wire) -> bool {
        let setting = cfg.get("mid_turn_steering").cloned().unwrap_or(json!("auto"));
        if setting == json!(false) || setting == json!("off") || !wire.steerable() {
            return false;
        }
        if setting == json!(true) || setting == json!("on") {
            return true;
        }
        let base = py::str_or_empty(cfg.get("api_base"));
        let host = crate::http::Url::parse(&base).map(|u| u.host).unwrap_or_default();
        let model = py::str_or_empty(cfg.get("model")).to_lowercase();
        let slug = model.rsplit('/').next().unwrap_or("");
        // gpt-(?:[6-9]|\d{2,})(?:[.\-]|$)
        let generation = slug.strip_prefix("gpt-").is_some_and(|rest| {
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            let after = rest[digits.len()..].chars().next();
            let big = digits.len() >= 2 || digits.chars().next().is_some_and(|c| ('6'..='9').contains(&c));
            big && (after.is_none() || matches!(after, Some('.' | '-')))
        });
        host == "api.openai.com" && generation
    }

    /// One model call over a WebSocket, steerable while it runs: a message the person sends meanwhile goes out as
    /// `response.steer`; once accepted, the service ends the response at its current item and continues in a new one
    /// that has the message. The chain comes back as one response: its output items in order, each steered message
    /// as a user message where it went in (`_steered`), the earlier responses' usage for the agent to count
    /// (`_earlier`), and the last one's status and usage. A response that ends in a tool call is not continued: what
    /// was steered at it stays in the inbox for the next call.
    fn send_ws(
        &self,
        req: &Request<'_>,
        wire: &mut dyn Wire,
        url: &str,
        headers: &[(String, String)],
        body: &Value,
    ) -> Result<Obj, WsFail> {
        use crate::ws::{WebSocket, WsError};
        use std::sync::{Arc, Mutex};
        wire.set_transport("websocket");
        let ws_url = match url.strip_prefix("http") {
            Some(rest) => format!("ws{rest}"),
            None => url.to_string(),
        };
        let cancel = wire.cancel().clone();
        let ws = match WebSocket::connect(&ws_url, headers, util::response_timeout(req.cfg), &cancel) {
            Ok(ws) => Arc::new(ws),
            Err(WsError::Handshake { status, body, headers }) => return Err(WsFail::Refused { status, body, headers }),
            Err(WsError::Cancelled) => return Err(WsFail::Send(SendError::Cancelled)),
            Err(e) => return Err(WsFail::Connection(e.to_string())),
        };
        wire.started();
        let mut request: Obj = body
            .as_object()
            .map(|o| {
                o.iter()
                    .filter(|(k, _)| *k != "stream" && *k != "background")
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            })
            .unwrap_or_default();
        request.insert("type".into(), json!("response.create"));
        let state = Arc::new(Mutex::new(SteerState { open: true, ..Default::default() }));
        fn send_steer(ws: &WebSocket, st: &mut SteerState, text: &str) -> bool {
            let msg = json!({"type": "response.steer", "previous_response_id": st.current, "input": text});
            if ws.send_json(&msg).is_err() {
                return false; // not steered: it waits in the inbox for the next call
            }
            st.pending.push(text.to_string());
            true
        }
        let steer: emptyhand_api::SteerFn = {
            let (state, ws) = (Arc::clone(&state), Arc::clone(&ws));
            Arc::new(move |text: &str| {
                let Ok(mut st) = state.lock() else { return false };
                if !st.open {
                    return false;
                }
                if st.current.is_none() {
                    st.early.push(text.to_string()); // sent as soon as the response has an id
                    return true;
                }
                send_steer(&ws, &mut st, text)
            })
        };
        wire.set_steer(Some(steer));
        let result = (|| -> Result<Obj, WsFail> {
            if let Err(e) = ws.send_json(&Value::Object(request)) {
                return Err(WsFail::Connection(e.to_string()));
            }
            let mut output: Vec<Value> = Vec::new();
            let mut consumed: Vec<String> = Vec::new();
            let mut earlier: Vec<Value> = Vec::new();
            let mut items: Vec<(i64, Value)> = Vec::new();
            let mut last: Option<Obj> = None;
            let mut streaming = true;
            loop {
                let d = match ws.recv_json(&cancel) {
                    Ok(Some(d)) => d,
                    Ok(None) => continue,
                    Err(WsError::Cancelled) => return Err(WsFail::Send(SendError::Cancelled)),
                    Err(e) => {
                        return Err(WsFail::Send(SendError::StreamInterrupted(format!(
                            "the WebSocket closed before the response finished ({e})"
                        ))));
                    }
                };
                if !d.is_object() {
                    continue;
                }
                let k = py::str_or_empty(d.get("type"));
                let mut ended = false;
                if k == "response.steer.accepted" {
                    if let Ok(mut st) = state.lock()
                        && !st.pending.is_empty()
                    {
                        let t = st.pending.remove(0);
                        st.accepted.push(t);
                    }
                } else if k == "response.steer.failed" {
                    if let Ok(mut st) = state.lock()
                        && !st.pending.is_empty()
                    {
                        st.pending.remove(0);
                    }
                } else {
                    if k == "response.created" {
                        if let Ok(mut st) = state.lock() {
                            if st.current.is_some() {
                                // a continuation: it carries what was steered in
                                let accepted = std::mem::take(&mut st.accepted);
                                for t in &accepted {
                                    output.push(self.user(vec![json!({"type": "input_text", "text": t})]));
                                }
                                consumed.extend(accepted);
                            }
                            st.current =
                                d.get("response").and_then(|r| r.get("id")).and_then(Value::as_str).map(str::to_string);
                            let early = std::mem::take(&mut st.early);
                            for t in early {
                                send_steer(&ws, &mut st, &t);
                            }
                        }
                        items.clear();
                        streaming = true;
                    }
                    wire.on_stream(&k, &d).map_err(WsFail::Send)?;
                    if k == "response.output_item.done" && d.get("item").is_some_and(Value::is_object) {
                        let idx = d.get("output_index").and_then(Value::as_i64).unwrap_or(items.len() as i64);
                        items.push((idx, d["item"].clone()));
                    } else if k == "response.completed" || k == "response.incomplete" {
                        let mut fin = d.get("response").and_then(Value::as_object).cloned().unwrap_or_default();
                        if !items.is_empty() {
                            items.sort_by_key(|(i, _)| *i);
                            fin.insert("output".into(), Value::Array(items.iter().map(|(_, it)| it.clone()).collect()));
                        }
                        output.extend(fin.get("output").and_then(Value::as_array).cloned().unwrap_or_default());
                        if let Some(prev) = last.take() {
                            earlier.push(Value::Object(prev)); // an earlier response of the chain
                        }
                        last = Some(fin);
                        streaming = false;
                        ended = true;
                    } else if k == "response.failed" {
                        let err = d
                            .get("response")
                            .and_then(|r| r.get("error"))
                            .filter(|e| truthy(Some(e)))
                            .cloned()
                            .unwrap_or(json!({}));
                        let code = err.get("code").filter(|c| !c.is_null()).map(|c| py::str_of(Some(c)));
                        return Err(WsFail::Send(SendError::stream_failure(
                            code,
                            py::dumps(&json!({"error": err}), true),
                        )));
                    } else if k == "error" {
                        let code = d
                            .get("code")
                            .filter(|c| truthy(Some(c)))
                            .or_else(|| d.get("error").and_then(|e| e.get("code")))
                            .filter(|c| !c.is_null())
                            .map(|c| py::str_of(Some(c)));
                        return Err(WsFail::Send(SendError::stream_failure(code, py::dumps(&d, true))));
                    }
                }
                if !streaming
                    && (ended || k.starts_with("response.steer."))
                    && let Ok(mut st) = state.lock()
                {
                    let calls = last
                        .as_ref()
                        .and_then(|l| l.get("output"))
                        .and_then(Value::as_array)
                        .is_some_and(|o| o.iter().any(|it| kind(it) == Some("function_call")));
                    if calls || (st.pending.is_empty() && st.accepted.is_empty()) {
                        st.current = None;
                        st.open = false; // what is left waits in the inbox
                        break;
                    }
                    // else a steer is still to be answered, or its continuation is still to come
                }
            }
            let mut result = last.unwrap_or_default();
            result.insert("output".into(), Value::Array(output));
            result.insert("_steered".into(), json!(consumed));
            result.insert("_earlier".into(), Value::Array(earlier));
            Ok(result)
        })();
        if let Ok(mut st) = state.lock() {
            st.open = false;
        }
        wire.set_steer(None);
        ws.close();
        result
    }
}

fn complete(d: &Obj) -> bool {
    matches!(d.get("status").and_then(Value::as_str), Some("completed" | "incomplete"))
        && d.get("output").is_none_or(Value::is_array)
}
