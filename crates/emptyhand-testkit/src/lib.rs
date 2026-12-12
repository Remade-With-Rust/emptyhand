//! Test infrastructure for gate P2: the scripted fake model servers of `spec/FAKE.md` (the Rust twin of
//! `spec/record/fake.py`), the normalisation both sides apply, and a scenario runner that produces the same record
//! `spec/record/record.py` writes from upstream Freehand.

pub mod vt;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use emptyhand_api::{Obj, Value, json, py, re};
use emptyhand_core::Agent;
use emptyhand_core::home::shown;

pub const TEST_PRICING: &str = r#"{"input": 1e-5, "cached_input": 1e-6, "output": 5e-5}"#;
pub const DEFAULT_TASK: &str = "Create hello.txt containing hello.\n";
const META_KEYS: &[&str] = &[
    "turn",
    "status",
    "finish_summary",
    "model_calls",
    "input_tokens",
    "cached_tokens",
    "cache_write_tokens",
    "output_tokens",
    "reasoning_tokens",
    "cost_usd",
    "last_context_tokens",
    "tool_calls",
    "bash_calls",
    "transcript_edits",
    "cost_known",
];

/// Every string in `v` with each placeholder replaced.
pub fn subst(v: &Value, repl: &[(String, String)]) -> Value {
    match v {
        Value::String(s) => {
            let mut s = s.clone();
            for (k, r) in repl {
                s = s.replace(k.as_str(), r);
            }
            Value::String(s)
        }
        Value::Array(a) => Value::Array(a.iter().map(|x| subst(x, repl)).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), subst(x, repl))).collect()),
        other => other.clone(),
    }
}

/// What the fake received: bodies, paths and headers (lowercased names).
#[derive(Default)]
pub struct Seen {
    pub requests: Vec<Value>,
    pub paths: Vec<String>,
    pub headers: Vec<Vec<(String, String)>>,
    /// `response.steer` messages received over the WebSocket mode.
    pub steers: Vec<Value>,
}

pub struct Fake {
    pub url: String,
    pub seen: Arc<Mutex<Seen>>,
    /// Set while a held response (WebSocket mode) waits for a steer.
    pub holding: Arc<std::sync::atomic::AtomicBool>,
}

#[derive(Clone)]
struct Opts {
    ws_refuse: Option<u16>,
    holding: Arc<std::sync::atomic::AtomicBool>,
}

/// What a fake answers with: the scripted entries of spec/FAKE.md by request number, or an entry made from each
/// request's body (a run that may crash and retry cannot know its request numbers in advance).
#[derive(Clone)]
pub enum Script {
    Fixed(Vec<Value>),
    By(Responder),
}

/// Makes the answer to request `k` from its body.
pub type Responder = Arc<dyn Fn(usize, &Value) -> Value + Send + Sync>;

impl Fake {
    pub fn start(provider: &str, script: Vec<Value>, repl: Vec<(String, String)>) -> Self {
        Self::start_at(provider, script, repl, 0)
    }

    /// A fake that answers as if `first` requests had already been made: the next is request `first` of the script
    /// (a session continued in another process). `seen` starts with `first` null entries.
    pub fn start_at(provider: &str, script: Vec<Value>, repl: Vec<(String, String)>, first: usize) -> Self {
        Self::serve_script(provider, Script::Fixed(script), repl, first, None)
    }

    /// A Responses fake that also speaks the WebSocket mode; `ws_refuse` answers the upgrade with that status.
    pub fn start_ws(provider: &str, script: Vec<Value>, repl: Vec<(String, String)>, ws_refuse: Option<u16>) -> Self {
        Self::serve_script(provider, Script::Fixed(script), repl, 0, ws_refuse)
    }

    /// A fake whose answer to each request is `f(request number, body)`, as a FAKE.md entry.
    pub fn responding(provider: &str, f: impl Fn(usize, &Value) -> Value + Send + Sync + 'static) -> Self {
        Self::serve_script(provider, Script::By(Arc::new(f)), Vec::new(), 0, None)
    }

    fn serve_script(
        provider: &str,
        script: Script,
        repl: Vec<(String, String)>,
        first: usize,
        ws_refuse: Option<u16>,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let url = format!("http://127.0.0.1:{}", listener.local_addr().expect("addr").port());
        let seen = Arc::new(Mutex::new(Seen {
            requests: vec![Value::Null; first],
            paths: vec![String::new(); first],
            headers: vec![Vec::new(); first],
            steers: Vec::new(),
        }));
        let opts = Opts { ws_refuse, holding: Arc::new(std::sync::atomic::AtomicBool::new(false)) };
        let holding = Arc::clone(&opts.holding);
        let state = Arc::clone(&seen);
        let provider = provider.to_string();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let state = Arc::clone(&state);
                let script = script.clone();
                let repl = repl.clone();
                let provider = provider.clone();
                let opts = opts.clone();
                std::thread::spawn(move || {
                    let _ = serve(stream, &state, &script, &repl, &provider, &opts);
                });
            }
        });
        Self { url, seen, holding }
    }
}

fn serve(
    mut stream: TcpStream,
    state: &Mutex<Seen>,
    script: &Script,
    repl: &[(String, String)],
    provider: &str,
    opts: &Opts,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let mut headers = Vec::new();
    let mut length = 0usize;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let h = line.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            let (k, v) = (k.trim().to_lowercase(), v.trim().to_string());
            if k == "content-length" {
                length = v.parse().unwrap_or(0);
            }
            headers.push((k, v));
        }
    }
    let upgrade = headers.iter().any(|(k, v)| k == "upgrade" && v.to_lowercase().contains("websocket"));
    if method == "GET" && upgrade && provider == "openai-responses" {
        if let Some(status) = opts.ws_refuse {
            return send_json(
                &mut stream,
                status,
                &json!({"error": {"message": "no WebSocket mode here"}}),
                &json!({}),
            );
        }
        return websocket(stream, reader, state, script, repl, &path, headers, &opts.holding);
    }
    if method != "POST" {
        return send_json(&mut stream, 404, &json!({"error": {"message": "not found"}}), &json!({}));
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body)?;
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let k = {
        let mut s = state.lock().expect("fake state");
        s.requests.push(body.clone());
        s.paths.push(path);
        s.headers.push(headers);
        s.requests.len() - 1
    };
    let entry = match script {
        Script::Fixed(v) => v.get(k).map(|e| subst(e, repl)),
        Script::By(f) => Some(f(k, &body)),
    };
    if provider == "openai-chat" {
        chat_reply(&mut stream, k, &body, entry.unwrap_or_else(|| json!({"content": "script exhausted"})))
    } else if provider == "anthropic" {
        anthropic_reply(&mut stream, k, &body, entry.unwrap_or_else(|| json!([{"text": "script exhausted"}])))
    } else {
        responses_reply(&mut stream, k, &body, entry.unwrap_or_else(|| json!([{"say": "script exhausted"}])))
    }
}

fn send_json(s: &mut TcpStream, status: u16, payload: &Value, headers: &Value) -> std::io::Result<()> {
    let data = py::dumps(payload, true);
    let mut head =
        format!("HTTP/1.0 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n", data.len());
    if let Some(h) = headers.as_object() {
        for (k, v) in h {
            head.push_str(&format!("{k}: {}\r\n", py::str_of(Some(v))));
        }
    }
    head.push_str("\r\n");
    s.write_all(head.as_bytes())?;
    s.write_all(data.as_bytes())
}

fn start_sse(s: &mut TcpStream) -> std::io::Result<()> {
    s.write_all(b"HTTP/1.0 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n")
}

fn sse(s: &mut TcpStream, event: Option<&str>, data: &Value) -> std::io::Result<()> {
    let text = match data {
        Value::String(t) => t.clone(),
        other => py::dumps(other, true),
    };
    let head = event.map(|e| format!("event: {e}\n")).unwrap_or_default();
    s.write_all(format!("{head}data: {text}\n\n").as_bytes())?;
    s.flush()
}

fn responses_item(item: &Value, k: usize, n: &mut usize) -> Value {
    if let Some(t) = item.get("say") {
        return json!({"type": "message", "id": "msg1", "role": "assistant", "status": "completed",
                      "content": [{"type": "output_text", "text": t, "annotations": []}]});
    }
    if let Some(c) = item.get("call") {
        let i = *n;
        *n += 1;
        let args = match c.get("raw_args") {
            Some(r) => r.clone(),
            None => json!(py::dumps(c.get("args").unwrap_or(&json!({})), true)),
        };
        return json!({"type": "function_call", "id": format!("fc_{k}_{i}"), "call_id": format!("call_{k}_{i}"),
                      "name": c["name"], "arguments": args});
    }
    if let Some(t) = item.get("refusal") {
        return json!({"type": "message", "id": "msg1", "role": "assistant", "status": "completed",
                      "content": [{"type": "refusal", "refusal": t}]});
    }
    item.clone()
}

fn responses_reply(s: &mut TcpStream, k: usize, body: &Value, entry: Value) -> std::io::Result<()> {
    let entry = if entry.is_array() { json!({"output": entry}) } else { entry };
    if let Some(status) = entry.get("http_error").and_then(Value::as_u64) {
        return send_json(
            s,
            status as u16,
            entry.get("body").unwrap_or(&json!({})),
            entry.get("headers").unwrap_or(&json!({})),
        );
    }
    let stream = py::truthy(body.get("stream"));
    if let Some(err) = entry.get("stream_error") {
        if !stream {
            return send_json(s, 200, &json!({"error": err}), &json!({}));
        }
        start_sse(s)?;
        sse(
            s,
            Some("response.created"),
            &json!({"type": "response.created", "response": {"id": format!("resp{k}"), "status": "in_progress", "output": []}}),
        )?;
        return sse(
            s,
            Some("response.failed"),
            &json!({"type": "response.failed", "response": {"id": format!("resp{k}"), "status": "failed", "error": err}}),
        );
    }
    let mut n = 0;
    let mut output: Vec<Value> = entry
        .get("output")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|it| responses_item(it, k, &mut n))
        .collect();
    if entry.get("reasoning").is_none_or(|r| py::truthy(Some(r))) {
        output.insert(
            0,
            json!({"type": "reasoning", "id": format!("rs{k}"), "summary": [], "encrypted_content": format!("enc{k}")}),
        );
    }
    let usage = entry.get("usage").filter(|u| py::truthy(Some(u))).cloned().unwrap_or_else(|| {
        json!({
        "input_tokens": 1000 + k, "input_tokens_details": {"cached_tokens": 900}, "output_tokens": 50,
        "output_tokens_details": {"reasoning_tokens": 20}})
    });
    let status = entry.get("status").and_then(Value::as_str).unwrap_or("completed").to_string();
    let mut resp =
        json!({"id": format!("resp{k}"), "status": status, "model": "fake", "output": output, "usage": usage});
    if let Some(d) = entry.get("incomplete_details") {
        resp["incomplete_details"] = d.clone();
    }
    if !stream {
        return send_json(s, 200, &resp, &json!({}));
    }
    start_sse(s)?;
    sse(
        s,
        Some("response.created"),
        &json!({"type": "response.created", "response": {"id": resp["id"], "status": "in_progress", "output": []}}),
    )?;
    if py::truthy(entry.get("cut")) {
        return Ok(());
    }
    for (i, item) in output.iter().enumerate() {
        let mut added = item.clone();
        added["status"] = json!("in_progress");
        sse(
            s,
            Some("response.output_item.added"),
            &json!({"type": "response.output_item.added", "output_index": i, "item": added}),
        )?;
        if item.get("type").and_then(Value::as_str) == Some("message") {
            for part in item.get("content").and_then(Value::as_array).cloned().unwrap_or_default() {
                sse(
                    s,
                    Some("response.output_text.delta"),
                    &json!({"type": "response.output_text.delta", "output_index": i,
                    "delta": part.get("text").cloned().unwrap_or(json!(""))}),
                )?;
            }
        }
        sse(
            s,
            Some("response.output_item.done"),
            &json!({"type": "response.output_item.done", "output_index": i, "item": item}),
        )?;
    }
    let kind = if status == "incomplete" { "response.incomplete" } else { "response.completed" };
    let mut final_resp = resp.clone();
    final_resp["output"] = json!([]);
    sse(s, Some(kind), &json!({"type": kind, "response": final_resp}))
}

/// The Responses stream events for a script entry, as the SSE route sends them (the WebSocket mode's frames).
fn responses_events(k: usize, entry: &Value, id_base: Option<usize>) -> Vec<Value> {
    let entry = if entry.is_array() { json!({"output": entry}) } else { entry.clone() };
    let kk = id_base.unwrap_or(k);
    let mut n = 0;
    let mut output: Vec<Value> = entry
        .get("output")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|it| responses_item(it, kk, &mut n))
        .collect();
    if entry.get("reasoning").is_none_or(|r| py::truthy(Some(r))) {
        output.insert(0, json!({"type": "reasoning", "id": format!("rs{kk}"), "summary": [], "encrypted_content": format!("enc{kk}")}));
    }
    let usage = entry.get("usage").filter(|u| py::truthy(Some(u))).cloned().unwrap_or_else(|| {
        json!({
        "input_tokens": 1000 + kk, "input_tokens_details": {"cached_tokens": 900}, "output_tokens": 50,
        "output_tokens_details": {"reasoning_tokens": 20}})
    });
    let status = entry.get("status").and_then(Value::as_str).unwrap_or("completed").to_string();
    let resp = json!({"id": format!("resp{kk}"), "status": status, "model": "fake", "output": output, "usage": usage});
    let mut events = vec![
        json!({"type": "response.created", "response": {"id": resp["id"], "status": "in_progress", "output": []}}),
    ];
    for (i, item) in output.iter().enumerate() {
        let mut added = item.clone();
        added["status"] = json!("in_progress");
        events.push(json!({"type": "response.output_item.added", "output_index": i, "item": added}));
        if item.get("type").and_then(Value::as_str) == Some("message") {
            for part in item.get("content").and_then(Value::as_array).cloned().unwrap_or_default() {
                events.push(json!({"type": "response.output_text.delta", "output_index": i,
                                   "delta": part.get("text").cloned().unwrap_or(json!(""))}));
            }
        }
        events.push(json!({"type": "response.output_item.done", "output_index": i, "item": item}));
    }
    let kind = if status == "incomplete" { "response.incomplete" } else { "response.completed" };
    let mut fin = resp.clone();
    fin["output"] = json!([]);
    events.push(json!({"type": kind, "response": fin}));
    events
}

fn ws_frame(v: &Value) -> Vec<u8> {
    let data = py::dumps(v, true).into_bytes();
    let n = data.len();
    let mut f = vec![0x81u8];
    if n < 126 {
        f.push(n as u8);
    } else if n < 65536 {
        f.push(126);
        f.extend_from_slice(&(n as u16).to_be_bytes());
    } else {
        f.push(127);
        f.extend_from_slice(&(n as u64).to_be_bytes());
    }
    f.extend_from_slice(&data);
    f
}

fn ws_read(r: &mut impl Read) -> std::io::Result<(u8, Vec<u8>)> {
    let mut h = [0u8; 2];
    r.read_exact(&mut h)?;
    let mut n = (h[1] & 0x7f) as usize;
    if n == 126 {
        let mut e = [0u8; 2];
        r.read_exact(&mut e)?;
        n = u16::from_be_bytes(e) as usize;
    } else if n == 127 {
        let mut e = [0u8; 8];
        r.read_exact(&mut e)?;
        n = u64::from_be_bytes(e) as usize;
    }
    let mut mask = [0u8; 4];
    if h[1] & 0x80 != 0 {
        r.read_exact(&mut mask)?;
    }
    let mut data = vec![0u8; n];
    r.read_exact(&mut data)?;
    for (i, b) in data.iter_mut().enumerate() {
        *b ^= mask[i % 4];
    }
    Ok((h[0] & 0x0f, data))
}

/// Responses over a WebSocket, as spec/record/fake.py serves it: an entry may hold its response for a steer
/// (`{"output": [...], "hold": true, "continue": entry or null}`).
#[allow(clippy::too_many_arguments)]
fn websocket(
    mut stream: TcpStream,
    mut reader: BufReader<TcpStream>,
    state: &Mutex<Seen>,
    script: &Script,
    repl: &[(String, String)],
    path: &str,
    headers: Vec<(String, String)>,
    holding: &std::sync::atomic::AtomicBool,
) -> std::io::Result<()> {
    use base64::Engine;
    use sha1::{Digest, Sha1};
    let key = headers.iter().find(|(k, _)| k == "sec-websocket-key").map(|(_, v)| v.clone()).unwrap_or_default();
    let accept = base64::engine::general_purpose::STANDARD
        .encode(Sha1::digest(format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes()));
    stream.write_all(
        format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
                              Sec-WebSocket-Accept: {accept}\r\n\r\n"
        )
        .as_bytes(),
    )?;
    stream.flush()?;
    let (tx, rx) = std::sync::mpsc::channel::<Option<Value>>();
    std::thread::spawn(move || {
        loop {
            match ws_read(&mut reader) {
                Ok((8, _)) | Err(_) => break,
                Ok((1, data)) => {
                    let _ = tx.send(serde_json::from_slice(&data).ok());
                }
                Ok(_) => {}
            }
        }
        let _ = tx.send(None);
    });
    let mut send = |ev: &Value| -> std::io::Result<()> {
        stream.write_all(&ws_frame(ev))?;
        stream.flush()
    };
    loop {
        let Ok(Some(msg)) = rx.recv() else { return Ok(()) };
        if msg.get("type").and_then(Value::as_str) != Some("response.create") {
            return Ok(());
        }
        let k = {
            let mut s = state.lock().expect("fake state");
            s.requests.push(msg.clone());
            s.paths.push(format!("ws:{path}"));
            s.headers.push(headers.clone());
            s.requests.len() - 1
        };
        let entry = match script {
            Script::Fixed(v) => v.get(k).map(|e| subst(e, repl)),
            Script::By(f) => Some(f(k, &msg)),
        }
        .unwrap_or_else(|| json!([{"say": "script exhausted"}]));
        let spec = if entry.get("output").is_some() && entry.is_object() { entry } else { json!({"output": entry}) };
        let events = responses_events(k, &spec, None);
        for ev in &events[..events.len() - 1] {
            send(ev)?;
        }
        if !py::truthy(spec.get("hold")) {
            send(&events[events.len() - 1])?;
            continue;
        }
        holding.store(true, std::sync::atomic::Ordering::SeqCst);
        let steer = rx.recv_timeout(std::time::Duration::from_secs(10)).ok().flatten();
        let steered = steer.as_ref().is_some_and(|s| s.get("type").and_then(Value::as_str) == Some("response.steer"));
        if let Some(st) = steer.as_ref().filter(|_| steered) {
            state.lock().expect("fake state").steers.push(st.clone());
            send(&json!({"type": "response.steer.accepted",
                         "steer": {"id": "steer1", "previous_response_id": st.get("previous_response_id")}}))?;
        }
        send(&events[events.len() - 1])?;
        if steered && spec.get("continue").is_some_and(|c| !c.is_null()) {
            for ev in responses_events(k, &spec["continue"], Some(1000 + k)) {
                send(&ev)?;
            }
        }
    }
}

fn anthropic_reply(s: &mut TcpStream, k: usize, body: &Value, entry: Value) -> std::io::Result<()> {
    let entry = if entry.is_array() { json!({"blocks": entry}) } else { entry };
    if let Some(status) = entry.get("http_error").and_then(Value::as_u64) {
        return send_json(
            s,
            status as u16,
            entry.get("body").unwrap_or(&json!({})),
            entry.get("headers").unwrap_or(&json!({})),
        );
    }
    let mut blocks: Vec<Value> = Vec::new();
    let mut n = 0;
    for b in entry.get("blocks").and_then(Value::as_array).cloned().unwrap_or_default() {
        if let Some(t) = b.get("text") {
            blocks.push(json!({"type": "text", "text": t}));
        } else if let Some(t) = b.get("thinking") {
            blocks.push(json!({"type": "thinking", "thinking": t,
                               "signature": b.get("signature").cloned().unwrap_or(json!(format!("sig{k}")))}));
        } else if let Some(d) = b.get("redacted") {
            blocks.push(json!({"type": "redacted_thinking", "data": d}));
        } else if let Some(c) = b.get("call") {
            let raw = match c.get("raw_args") {
                Some(r) => py::str_of(Some(r)),
                None => py::dumps(c.get("args").unwrap_or(&json!({})), true),
            };
            blocks.push(json!({"type": "tool_use", "id": format!("toolu_{k}_{n}"), "name": c["name"], "raw": raw}));
            n += 1;
        }
    }
    let stop = entry
        .get("stop")
        .filter(|v| py::truthy(Some(v)))
        .cloned()
        .unwrap_or_else(|| json!(if n > 0 { "tool_use" } else { "end_turn" }));
    let mut usage = entry.get("usage").filter(|u| py::truthy(Some(u))).cloned().unwrap_or_else(|| {
        json!({
        "input_tokens": 100 + k, "cache_creation_input_tokens": 50, "cache_read_input_tokens": 850})
    });
    usage["output_tokens"] = json!(1);
    start_sse(s)?;
    sse(
        s,
        Some("message_start"),
        &json!({"type": "message_start", "message": {"id": format!("msg_{k}"), "type": "message",
        "role": "assistant", "model": body.get("model"), "content": [], "stop_reason": null, "stop_sequence": null,
        "usage": usage}}),
    )?;
    let cut = py::truthy(entry.get("cut"));
    for (i, b) in blocks.iter().enumerate() {
        match b["type"].as_str() {
            Some("text") => {
                sse(
                    s,
                    Some("content_block_start"),
                    &json!({"type": "content_block_start", "index": i,
                    "content_block": {"type": "text", "text": ""}}),
                )?;
                sse(
                    s,
                    Some("content_block_delta"),
                    &json!({"type": "content_block_delta", "index": i,
                    "delta": {"type": "text_delta", "text": b["text"]}}),
                )?;
            }
            Some("thinking") => {
                sse(
                    s,
                    Some("content_block_start"),
                    &json!({"type": "content_block_start", "index": i,
                    "content_block": {"type": "thinking", "thinking": "", "signature": ""}}),
                )?;
                sse(
                    s,
                    Some("content_block_delta"),
                    &json!({"type": "content_block_delta", "index": i,
                    "delta": {"type": "thinking_delta", "thinking": b["thinking"]}}),
                )?;
                if !cut {
                    sse(
                        s,
                        Some("content_block_delta"),
                        &json!({"type": "content_block_delta", "index": i,
                        "delta": {"type": "signature_delta", "signature": b["signature"]}}),
                    )?;
                }
            }
            Some("redacted_thinking") => {
                sse(
                    s,
                    Some("content_block_start"),
                    &json!({"type": "content_block_start", "index": i, "content_block": b}),
                )?;
            }
            _ => {
                sse(
                    s,
                    Some("content_block_start"),
                    &json!({"type": "content_block_start", "index": i,
                    "content_block": {"type": "tool_use", "id": b["id"], "name": b["name"], "input": {}}}),
                )?;
                let raw: Vec<char> = b["raw"].as_str().unwrap_or("").chars().collect();
                let half = raw.len() / 2;
                for piece in [&raw[..half], &raw[half..]] {
                    sse(
                        s,
                        Some("content_block_delta"),
                        &json!({"type": "content_block_delta", "index": i,
                        "delta": {"type": "input_json_delta", "partial_json": piece.iter().collect::<String>()}}),
                    )?;
                }
            }
        }
        sse(s, Some("content_block_stop"), &json!({"type": "content_block_stop", "index": i}))?;
    }
    if let Some(err) = entry.get("stream_error") {
        return sse(s, Some("error"), &json!({"type": "error", "error": err}));
    }
    if cut {
        return Ok(());
    }
    let mut delta = json!({"stop_reason": stop, "stop_sequence": null});
    if py::truthy(entry.get("stop_details")) {
        delta["stop_details"] = entry["stop_details"].clone();
    }
    sse(s, Some("message_delta"), &json!({"type": "message_delta", "delta": delta, "usage": {"output_tokens": 40}}))?;
    sse(s, Some("message_stop"), &json!({"type": "message_stop"}))
}

fn chat_reply(s: &mut TcpStream, k: usize, body: &Value, entry: Value) -> std::io::Result<()> {
    if let Some(status) = entry.get("http_error").and_then(Value::as_u64) {
        return send_json(
            s,
            status as u16,
            entry.get("body").unwrap_or(&json!({})),
            entry.get("headers").unwrap_or(&json!({})),
        );
    }
    let usage = entry.get("usage").filter(|u| py::truthy(Some(u))).cloned().unwrap_or_else(|| {
        json!({
        "prompt_tokens": 1000 + k, "completion_tokens": 30, "prompt_tokens_details": {"cached_tokens": 800},
        "completion_tokens_details": {"reasoning_tokens": 5}})
    });
    let calls = entry.get("tool_calls").and_then(Value::as_array).cloned().unwrap_or_default();
    let raws: Vec<String> = calls
        .iter()
        .map(|c| match c.get("raw_args") {
            Some(r) => py::str_of(Some(r)),
            None => py::dumps(c.get("args").unwrap_or(&json!({})), true),
        })
        .collect();
    let finish = entry
        .get("finish")
        .filter(|f| py::truthy(Some(f)))
        .map(|f| py::str_of(Some(f)))
        .unwrap_or_else(|| if calls.is_empty() { "stop".into() } else { "tool_calls".into() });
    let model = body.get("model").cloned().unwrap_or(Value::Null);
    if !py::truthy(body.get("stream")) {
        let mut msg = json!({"role": "assistant", "content": entry.get("content").cloned().unwrap_or(Value::Null)});
        if !calls.is_empty() {
            msg["tool_calls"] = Value::Array(
                calls
                    .iter()
                    .enumerate()
                    .map(|(n, c)| {
                        json!({"id": format!("call_{k}_{n}"),
                "type": "function", "function": {"name": c["name"], "arguments": raws[n]}})
                    })
                    .collect(),
            );
        }
        if py::truthy(entry.get("reasoning")) {
            msg["reasoning_content"] = entry["reasoning"].clone();
        }
        if py::truthy(entry.get("refusal")) {
            msg["refusal"] = entry["refusal"].clone();
        }
        return send_json(
            s,
            200,
            &json!({"model": model, "usage": usage,
            "choices": [{"index": 0, "message": msg, "finish_reason": finish}]}),
            &json!({}),
        );
    }
    let mut chunks: Vec<Value> = Vec::new();
    if py::truthy(entry.get("reasoning")) {
        chunks.push(json!({"choices": [{"index": 0, "delta": {"reasoning_content": entry["reasoning"]}}]}));
    }
    if py::truthy(entry.get("refusal")) {
        chunks.push(json!({"choices": [{"index": 0, "delta": {"refusal": entry["refusal"]}}]}));
    }
    if py::truthy(entry.get("content")) {
        chunks.push(json!({"choices": [{"index": 0, "delta": {"role": "assistant", "content": entry["content"]}}]}));
    }
    for (n, c) in calls.iter().enumerate() {
        let raw = &raws[n];
        let head: String = raw.chars().take(5).collect();
        let rest: String = raw.chars().skip(5).collect();
        chunks.push(json!({"choices": [{"index": 0, "delta": {"tool_calls": [
            {"index": n, "id": format!("call_{k}_{n}"), "type": "function", "function": {"name": c["name"], "arguments": head}}]}}]}));
        chunks.push(json!({"choices": [{"index": 0, "delta": {"tool_calls": [{"index": n, "function": {"arguments": rest}}]}}]}));
    }
    chunks.push(json!({"choices": [{"index": 0, "delta": {}, "finish_reason": finish}]}));
    chunks.push(json!({"choices": [], "usage": usage, "model": model}));
    start_sse(s)?;
    if py::truthy(entry.get("cut")) {
        return sse(s, None, &chunks[0]);
    }
    for c in &chunks {
        sse(s, None, c)?;
    }
    sse(s, None, &json!("[DONE]"))
}

// ---- normalisation ----------------------------------------------------------------------------------------------- //

/// The normalisation of spec/FAKE.md, as `record.py` applies it.
pub fn normalise(v: &Value, paths: &[(String, String)]) -> Value {
    match v {
        Value::String(s) => {
            let mut s = s.clone();
            for (raw, name) in paths {
                s = s.replace(raw.as_str(), name);
            }
            let s = re!(r#"(<SESSION>|<WORK>|<TMP>)((?:\\[^\\\s"'\]]+)+)"#)
                .replace_all(&s, |g| format!("{}{}", g[1].unwrap_or(""), g[2].unwrap_or("").replace('\\', "/")));
            let s = re!(r"\(bash -lc\) as .*? in the workdir")
                .replace_all(&s, |_| "(bash -lc) as <USER> in the workdir".into());
            let s = re!(r"\d+\.\d min elapsed").replace_all(&s, |_| "<T> min elapsed".into());
            let s =
                re!(r"\[exit (-?\d+), \d+\.\ds\]").replace_all(&s, |g| format!("[exit {}, <D>s]", g[1].unwrap_or("")));
            let s = re!(r"compaction-(\d{4})-[0-9a-f]{8}\.json")
                .replace_all(&s, |g| format!("compaction-{}-<ID>.json", g[1].unwrap_or("")));
            Value::String(s.replace("`freehand login`", "`emptyhand login`"))
        }
        Value::Array(a) => Value::Array(a.iter().map(|x| normalise(x, paths)).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, x)| (k.clone(), if k == "prompt_cache_key" { json!("<SID>") } else { normalise(x, paths) }))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// A fresh scratch directory, its path in the form the harness writes it.
pub fn temp_root() -> PathBuf {
    let p = std::env::temp_dir().join(format!("eh-rep-{}", uuid_like()));
    std::fs::create_dir_all(&p).expect("temp dir");
    std::fs::canonicalize(&p).map(strip_verbatim).unwrap_or(p)
}

fn strip_verbatim(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest.to_string()),
        None => p,
    }
}

/// A name no other test of any process has: tests in one process run in parallel, and two can read the same clock
/// (Windows' is coarse), so a counter goes with the process and the time. Shared, one test's cleanup deleted the
/// folder another was working in.
fn uuid_like() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("{:x}{nanos:x}-{n}", std::process::id())
}

/// Run one scenario through Emptyhand and return the record `record.py` writes for upstream.
/// Sets process environment variables: run scenarios one at a time.
pub fn run_scenario(spec: &Path, name: &str) -> Value {
    let raw = std::fs::read_to_string(spec.join("scenarios").join(format!("{name}.json"))).expect("scenario");
    let sc: Value = serde_json::from_str(&raw).expect("scenario json");
    let tmp = temp_root();
    let (h, work, home) = (tmp.join("session"), tmp.join("work"), tmp.join("home"));
    for d in [&h, &work, &home] {
        std::fs::create_dir_all(d).expect("dirs");
    }
    if let Some(files) = sc.get("files").and_then(Value::as_object) {
        for (rel, content) in files {
            let p = work.join(rel);
            std::fs::create_dir_all(p.parent().expect("parent")).expect("dirs");
            std::fs::write(p, content.as_str().unwrap_or("")).expect("file");
        }
    }
    let repl = vec![("<SESSION>".to_string(), shown(&h)), ("<WORK>".to_string(), shown(&work))];
    let provider = sc["provider"].as_str().expect("provider").to_string();
    let ws_refuse = sc.get("ws_refuse").and_then(Value::as_u64).map(|s| s as u16);
    let fake = Fake::start_ws(&provider, sc["script"].as_array().cloned().unwrap_or_default(), repl.clone(), ws_refuse);
    std::fs::write(h.join("prompt.md"), emptyhand_core::text::PROMPT).expect("prompt");
    std::fs::write(h.join("task.md"), sc.get("task").and_then(Value::as_str).unwrap_or(DEFAULT_TASK)).expect("task");
    let mut cfg: Obj = json!({"api_base": fake.url, "model": "fake", "workdir": shown(&work), "bash_timeout_s": 20,
        "api_key_env": null, "pricing_per_token": serde_json::from_str::<Value>(TEST_PRICING).expect("pricing"),
        "provider": provider})
    .as_object()
    .cloned()
    .expect("object");
    if let Some(Value::Object(extra)) = sc.get("config").map(|c| subst(c, &repl)) {
        cfg.extend(extra);
    }
    std::fs::write(h.join("config.json"), py::dumps(&Value::Object(cfg), true)).expect("config");
    let mut set_env: Vec<String> = vec!["EMPTYHAND_SESSION".into(), "EMPTYHAND_HOME".into()];
    env_set("EMPTYHAND_SESSION", &shown(&h));
    env_set("EMPTYHAND_HOME", &shown(&home));
    if let Some(env) = sc.get("env").and_then(Value::as_object) {
        for (k, v) in env {
            env_set(k, v.as_str().unwrap_or(""));
            set_env.push(k.clone());
        }
    }
    let mut agent = Agent::new(&h);
    agent.io.log_to_stderr = false;
    let steerable = py::truthy(sc.get("steerable"));
    agent.io.steerable = steerable;
    if let Some(text) = sc.get("steer").and_then(Value::as_str).map(str::to_string) {
        // the person types while the response is held
        let (inbox, holding) = (agent.inbox_handle(), Arc::clone(&fake.holding));
        std::thread::spawn(move || {
            let start = std::time::Instant::now();
            while !holding.load(std::sync::atomic::Ordering::SeqCst) && start.elapsed().as_secs() < 10 {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            if holding.load(std::sync::atomic::Ordering::SeqCst) {
                inbox.queue_message(&text, Vec::new());
            }
        });
    }
    let rc = agent.run();
    for k in set_env {
        env_remove(&k);
    }
    let meta: Value =
        serde_json::from_slice(&std::fs::read(h.join(".state").join("meta.json")).expect("meta")).expect("meta json");
    let transcript: Value =
        serde_json::from_slice(&std::fs::read(h.join("transcript.json")).expect("transcript")).expect("json");
    let journal: Vec<Value> = std::fs::read_to_string(h.join("log").join("journal.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .map(|r| r["kind"].clone())
        .collect();
    let mut files = Obj::new();
    collect_files(&work, &work, &mut files);
    let mut outputs: Vec<String> = std::fs::read_dir(h.join("log").join("outputs"))
        .map(|d| d.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    outputs.sort();
    let seen = fake.seen.lock().expect("seen");
    let record = json!({
        "scenario": name,
        "requests": seen.requests,
        "paths": seen.paths,
        "steers": seen.steers,
        "auth_headers": seen.headers.iter().map(|hd| hd.iter().any(|(k, _)| k == "authorization")).collect::<Vec<_>>(),
        "exit": rc,
        "status": meta.get("status"),
        "summary": meta.get("finish_summary"),
        "journal": journal,
        "meta": META_KEYS.iter().map(|k| (k.to_string(), meta.get(*k).cloned().unwrap_or(Value::Null))).collect::<Obj>(),
        "transcript": transcript["items"],
        "files": files,
        "outputs": outputs,
    });
    let mut record = record;
    if !steerable && let Some(o) = record.as_object_mut() {
        o.shift_remove("steers");
    }
    let mut paths = Vec::new();
    for (p, name) in [(&h, "<SESSION>"), (&work, "<WORK>"), (&tmp, "<TMP>")] {
        paths.push((p.to_string_lossy().into_owned(), name.to_string()));
        paths.push((shown(p), name.to_string()));
    }
    let out = normalise(&record, &paths);
    let _ = std::fs::remove_dir_all(&tmp);
    out
}

fn collect_files(root: &Path, dir: &Path, out: &mut Obj) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            collect_files(root, &p, out);
        } else {
            let rel = p.strip_prefix(root).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_default();
            out.insert(rel, json!(String::from_utf8_lossy(&std::fs::read(&p).unwrap_or_default())));
        }
    }
    let mut keys: Vec<String> = out.keys().cloned().collect();
    keys.sort();
    let sorted: Obj = keys
        .into_iter()
        .map(|k| {
            let v = out[&k].clone();
            (k, v)
        })
        .collect();
    *out = sorted;
}

#[allow(unsafe_code)]
fn env_set(k: &str, v: &str) {
    // SAFETY: the replay test runs scenarios one after another on one thread and no other thread reads the
    // environment meanwhile (the fake server threads never touch it).
    unsafe { std::env::set_var(k, v) }
}

#[allow(unsafe_code)]
fn env_remove(k: &str) {
    // SAFETY: as env_set.
    unsafe { std::env::remove_var(k) }
}

/// The first place two JSON values differ, as a path and both sides.
pub fn first_diff(path: &str, a: &Value, b: &Value) -> Option<String> {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            for (k, xv) in x {
                match y.get(k) {
                    None => return Some(format!("{path}/{k}: only upstream has it: {}", short(xv))),
                    Some(yv) => {
                        if let Some(d) = first_diff(&format!("{path}/{k}"), xv, yv) {
                            return Some(d);
                        }
                    }
                }
            }
            for (k, yv) in y {
                if !x.contains_key(k) {
                    return Some(format!("{path}/{k}: only Emptyhand has it: {}", short(yv)));
                }
            }
            let (xk, yk): (Vec<&String>, Vec<&String>) = (x.keys().collect(), y.keys().collect());
            (xk != yk).then(|| format!("{path}: key order differs: upstream {xk:?} / emptyhand {yk:?}"))
        }
        (Value::Array(x), Value::Array(y)) => {
            for (i, (xv, yv)) in x.iter().zip(y).enumerate() {
                if let Some(d) = first_diff(&format!("{path}/{i}"), xv, yv) {
                    return Some(d);
                }
            }
            (x.len() != y.len()).then(|| format!("{path}: length upstream {} / emptyhand {}", x.len(), y.len()))
        }
        (Value::Number(x), Value::Number(y)) if x.as_f64() == y.as_f64() && x.is_f64() == y.is_f64() => None,
        _ if a == b => None,
        _ => Some(format!("{path}:\n      upstream:  {}\n      emptyhand: {}", short(a), short(b))),
    }
}

fn short(v: &Value) -> String {
    py::take_chars(&py::dumps(v, false), 600).to_string()
}
