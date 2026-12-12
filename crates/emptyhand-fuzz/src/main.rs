//! Gate P8: hostile input is an error, never a panic or an unbounded allocation.
//!
//! Four tiers, each fed inputs made from their index alone (`--only <i>` replays one):
//!
//! - **stream**: a raw HTTP server answers a provider's request with mutated bytes. The base answers are what the
//!   scripted fake (spec/FAKE.md) sends for every script entry of every scenario in `spec/scenarios`, for the
//!   Responses, Chat Completions and Messages formats. The provider's own request code reads them (status line, headers,
//!   chunked bodies, server-sent events, the JSON in each event), then `digest` turns the response into transcript
//!   items and tool calls.
//! - **mcp**: the same raw server plays an MCP server over HTTP: the initialize handshake, `tools/list`, `tools/call`
//!   (JSON or event-stream answers, mutated), then the result rendered as text, its images saved.
//! - **acp**: JSON-RPC frames as an editor sends them (initialize, session/new, session/prompt with every content
//!   kind, session/cancel, session/load), mutated, into the ACP server. Prompts run real turns against a fake model.
//! - **transcript**: a Freehand session directory with a mutated transcript (from the recorded fixtures), meta and
//!   journal: imported, resumed and run for a turn against a fake model, then exported as Markdown and HTML.
//!
//! **bombs** (with `--bombs`): a line that never ends, sent to a provider's stream reader and to an MCP client.
//!
//! A panic on any thread is counted with its input; an input's peak heap is measured; one allocation past 4 GB is
//! reported and refused; an input that runs past 60 s stops the process with its index (`--from` resumes after it).
//!
//! ```text
//! cargo run --release -p emptyhand-fuzz -- <work dir> <count> [--tier stream|mcp|acp|transcript] [--only i] [--from i] [--bombs]
//! ```

#![allow(unsafe_code, reason = "a counting global allocator: the instrument, forwarding to System")]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use emptyhand_api::{Cancel, Obj, Request, SendError, Value, Wire, json};

// ---- the instrument ------------------------------------------------------------------------------------------------ //

struct Counting;

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static INPUT: AtomicU64 = AtomicU64::new(u64::MAX);
static HUGE_SEEN: AtomicBool = AtomicBool::new(false);
/// One allocation larger than this is a finding: reported, and refused (as an allocator out of memory would refuse).
const HUGE: usize = 4 << 30;

fn huge() {
    // No allocation here: the message is formatted on the stack.
    HUGE_SEEN.store(true, Relaxed);
    let mut buf = [0u8; 64];
    let head = b"HUGE ALLOCATION at input ";
    buf[..head.len()].copy_from_slice(head);
    let mut n = head.len();
    let mut digits = [0u8; 20];
    let (mut v, mut d) = (INPUT.load(Relaxed), 0);
    loop {
        digits[d] = b'0' + (v % 10) as u8;
        d += 1;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    for i in (0..d).rev() {
        buf[n] = digits[i];
        n += 1;
    }
    buf[n] = b'\n';
    let _ = std::io::stderr().write_all(&buf[..=n]);
}

// SAFETY: every call is forwarded to `System`; the counters only observe it, and a request past `HUGE` is refused
// with null, as an allocator out of memory would refuse it.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout.size() > HUGE {
            huge();
            return std::ptr::null_mut();
        }
        let now = CURRENT.fetch_add(layout.size(), Relaxed) + layout.size();
        PEAK.fetch_max(now, Relaxed);
        // SAFETY: the caller's contract, forwarded.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        CURRENT.fetch_sub(layout.size(), Relaxed);
        // SAFETY: the caller's contract, forwarded.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size > HUGE {
            huge();
            return std::ptr::null_mut();
        }
        if new_size >= layout.size() {
            let now = CURRENT.fetch_add(new_size - layout.size(), Relaxed) + new_size - layout.size();
            PEAK.fetch_max(now, Relaxed);
        } else {
            CURRENT.fetch_sub(layout.size() - new_size, Relaxed);
        }
        // SAFETY: the caller's contract, forwarded.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

// ---- deterministic randomness and mutation ------------------------------------------------------------------------- //

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    fn next(&mut self) -> u64 {
        // splitmix64
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        if n == 0 { 0 } else { (self.next() % n as u64) as usize }
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

const EDGE_BYTES: &[u8] = b"\0\xff\x7f\x80\"{}[]:,\n\r\\ 0-9eE.\t";

/// Byte-level damage: flips, edge bytes, inserts, deletes, duplicated ranges, truncation.
fn mutate_bytes(base: &[u8], rng: &mut Rng) -> Vec<u8> {
    let mut v = base.to_vec();
    for _ in 0..=rng.below(6) {
        let len = v.len();
        match rng.below(8) {
            0 if len > 0 => {
                let i = rng.below(len);
                v[i] ^= 1 << rng.below(8);
            }
            1 if len > 0 => {
                let i = rng.below(len);
                v[i] = EDGE_BYTES[rng.below(EDGE_BYTES.len())];
            }
            2 => {
                let i = rng.below(len + 1);
                let n = 1 + rng.below(16);
                let ins: Vec<u8> = (0..n).map(|_| rng.next() as u8).collect();
                v.splice(i..i, ins);
            }
            3 if len > 0 => {
                let i = rng.below(len);
                let n = (1 + rng.below(64)).min(len - i);
                v.drain(i..i + n);
            }
            4 if len > 0 => {
                let i = rng.below(len);
                let n = (1 + rng.below(256)).min(len - i);
                let piece = v[i..i + n].to_vec();
                let at = rng.below(len + 1);
                v.splice(at..at, piece);
            }
            5 if len > 0 => v.truncate(rng.below(len)),
            6 => {
                let i = rng.below(len + 1);
                let junk: &[u8] = match rng.below(5) {
                    0 => b"99999999999999999999999999999",
                    1 => b"-1",
                    2 => b"1e999",
                    3 => b"\\ud800",
                    _ => b"\xf0\x28\x8c\x28",
                };
                v.splice(i..i, junk.iter().copied());
            }
            _ => {
                let i = rng.below(len + 1);
                let n = 1 + rng.below(2000);
                let open = if rng.chance(50) { b'[' } else { b'{' };
                v.splice(i..i, std::iter::repeat_n(open, n));
            }
        }
    }
    v
}

fn paths(v: &Value, here: &mut Vec<Value>, out: &mut Vec<Vec<Value>>) {
    out.push(here.clone());
    match v {
        Value::Array(a) => {
            for (i, x) in a.iter().enumerate() {
                here.push(json!(i));
                paths(x, here, out);
                here.pop();
            }
        }
        Value::Object(m) => {
            for (k, x) in m {
                here.push(json!(k));
                paths(x, here, out);
                here.pop();
            }
        }
        _ => {}
    }
}

fn at_mut<'a>(v: &'a mut Value, path: &[Value]) -> Option<&'a mut Value> {
    let mut cur = v;
    for p in path {
        cur = match (cur, p) {
            (Value::Array(a), Value::Number(n)) => a.get_mut(n.as_u64()? as usize)?,
            (Value::Object(m), Value::String(k)) => m.get_mut(k)?,
            _ => return None,
        };
    }
    Some(cur)
}

fn hostile_value(rng: &mut Rng) -> Value {
    match rng.below(14) {
        0 => Value::Null,
        1 => json!(true),
        2 => json!(-1),
        3 => json!(u64::MAX),
        4 => json!(1.0e308),
        5 => json!(""),
        6 => json!("x".repeat(1 + rng.below(1 << 16))),
        7 => json!("\u{0}\u{202e}\u{feff}../../../etc/passwd"),
        8 => json!([]),
        9 => json!({}),
        10 => {
            let mut v = json!(1);
            for _ in 0..rng.below(200) {
                v = json!([v]);
            }
            v
        }
        11 => json!({"type": "function_call", "call_id": "c", "name": "bash", "arguments": "{"}),
        12 => json!(-9_223_372_036_854_775_807_i64),
        _ => json!("<SESSION>/../x"),
    }
}

/// Structure-aware damage: values replaced by hostile ones, keys deleted, nodes duplicated, types changed.
fn mutate_json(base: &Value, rng: &mut Rng) -> Value {
    let mut v = base.clone();
    for _ in 0..=rng.below(4) {
        let mut all = Vec::new();
        paths(&v, &mut Vec::new(), &mut all);
        let path = all[rng.below(all.len())].clone();
        match rng.below(4) {
            0 if !path.is_empty() => {
                let (last, parent) = path.split_last().expect("non-empty");
                match (at_mut(&mut v, parent), last) {
                    (Some(Value::Object(m)), Value::String(k)) => {
                        m.remove(k);
                    }
                    (Some(Value::Array(a)), Value::Number(n)) => {
                        let i = n.as_u64().unwrap_or(0) as usize;
                        if i < a.len() {
                            a.remove(i);
                        }
                    }
                    _ => {}
                }
            }
            1 => {
                if let Some(Value::Array(a)) = at_mut(&mut v, &path)
                    && !a.is_empty()
                {
                    let i = rng.below(a.len());
                    let item = a[i].clone();
                    for _ in 0..=rng.below(3) {
                        a.insert(i, item.clone());
                    }
                }
            }
            _ => {
                let h = hostile_value(rng);
                if let Some(node) = at_mut(&mut v, &path) {
                    *node = h;
                }
            }
        }
    }
    v
}

// ---- a raw HTTP server ---------------------------------------------------------------------------------------------- //

#[derive(Clone)]
enum Answer {
    Bytes(Vec<u8>),
    /// `head`, then `fill` repeated until `total` bytes have been sent or the client hangs up.
    Endless {
        head: Vec<u8>,
        fill: u8,
        total: usize,
    },
}

struct Raw {
    url: String,
    answers: Arc<Mutex<VecDeque<Answer>>>,
}

impl Raw {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let url = format!("http://127.0.0.1:{}", listener.local_addr().expect("addr").port());
        let answers: Arc<Mutex<VecDeque<Answer>>> = Arc::default();
        let queue = Arc::clone(&answers);
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut s) = conn else { continue };
                let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
                let _ = s.set_write_timeout(Some(Duration::from_secs(5)));
                if read_request(&mut s).is_none() {
                    continue;
                }
                let answer = queue.lock().expect("queue").pop_front().unwrap_or_else(|| {
                    Answer::Bytes(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n".to_vec())
                });
                match answer {
                    Answer::Bytes(b) => {
                        let _ = s.write_all(&b);
                    }
                    Answer::Endless { head, fill, total } => {
                        let _ = s.write_all(&head);
                        let chunk = vec![fill; 1 << 16];
                        let mut sent = 0;
                        while sent < total && s.write_all(&chunk).is_ok() {
                            sent += chunk.len();
                        }
                    }
                }
                let _ = s.flush();
                let _ = s.shutdown(std::net::Shutdown::Write);
            }
        });
        Self { url, answers }
    }

    fn set(&self, answers: Vec<Answer>) {
        *self.answers.lock().expect("queue") = answers.into();
    }
}

/// Read one request (head and Content-Length body). None when the client went away.
fn read_request(s: &mut TcpStream) -> Option<()> {
    let mut r = BufReader::new(s.try_clone().ok()?);
    let mut length = 0usize;
    let mut line = String::new();
    loop {
        line.clear();
        if r.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let l = line.trim_end();
        if l.is_empty() {
            break;
        }
        if let Some((k, v)) = l.split_once(':')
            && k.eq_ignore_ascii_case("content-length")
        {
            length = v.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0u8; length.min(64 << 20)];
    r.read_exact(&mut body).ok()?;
    Some(())
}

// ---- the stream tier ------------------------------------------------------------------------------------------------ //

const PROVIDERS: [&str; 3] = ["openai-responses", "openai-chat", "anthropic"];

fn path_of(provider: &str) -> &'static str {
    match provider {
        "openai-chat" => "/chat/completions",
        "anthropic" => "/v1/messages",
        _ => "/responses",
    }
}

/// What the scripted fake sends for one script entry, as raw bytes.
fn capture(provider: &str, entry: &Value) -> Option<Vec<u8>> {
    let repl = vec![("<SESSION>".to_string(), "/s".to_string()), ("<WORK>".to_string(), "/w".to_string())];
    let fake = emptyhand_testkit::Fake::start(provider, vec![entry.clone()], repl);
    let addr = fake.url.trim_start_matches("http://").to_string();
    let mut s = TcpStream::connect(&addr).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(3))).ok()?;
    let body = br#"{"model":"fake","stream":true,"input":[],"messages":[]}"#;
    let head = format!(
        "POST {} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        path_of(provider),
        body.len()
    );
    s.write_all(head.as_bytes()).ok()?;
    s.write_all(body).ok()?;
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out);
    (!out.is_empty()).then_some(out)
}

fn stream_corpus(spec: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out: Vec<(String, Vec<u8>)> = Vec::new();
    let mut names: Vec<PathBuf> =
        std::fs::read_dir(spec.join("scenarios")).expect("scenarios").flatten().map(|e| e.path()).collect();
    names.sort();
    for p in names {
        let Ok(sc) = serde_json::from_slice::<Value>(&std::fs::read(&p).unwrap_or_default()) else { continue };
        let provider = sc["provider"].as_str().unwrap_or("openai-responses").to_string();
        if !PROVIDERS.contains(&provider.as_str()) {
            continue;
        }
        for entry in sc["script"].as_array().into_iter().flatten() {
            if let Some(bytes) = capture(&provider, entry)
                && !out.iter().any(|(pp, b)| *pp == provider && *b == bytes)
            {
                out.push((provider.clone(), bytes));
            }
        }
    }
    out
}

/// The provider's callbacks, doing nothing but what a caller must (cancellation, the user agent).
struct FuzzWire {
    cancel: Cancel,
    no_opts: bool,
    events: usize,
}

impl Wire for FuzzWire {
    fn sending(&mut self, _body: &Value, _key: &str, _cache_points: Option<&[usize]>) {}
    fn on_stream(&mut self, _kind: &str, _data: &Value) -> Result<(), SendError> {
        self.events += 1;
        Ok(())
    }
    fn started(&mut self) {}
    fn cancel(&self) -> &Cancel {
        &self.cancel
    }
    fn user_agent(&self) -> &str {
        "emptyhand-fuzz"
    }
    fn no_stream_options(&self) -> bool {
        self.no_opts
    }
    fn set_no_stream_options(&mut self) {
        self.no_opts = true;
    }
}

fn base_cfg(url: &str, provider: &str) -> Obj {
    json!({"api_base": url, "model": "fake", "provider": provider, "api_key_env": null, "bash_timeout_s": 5,
           "pricing_per_token": {"input": 1e-5, "cached_input": 1e-6, "output": 5e-5}})
    .as_object()
    .cloned()
    .expect("object")
}

/// Mutate the JSON in one or more `data:` lines of an event stream, or the body of a plain JSON answer.
fn mutate_payloads(bytes: &[u8], rng: &mut Rng) -> Vec<u8> {
    let text = String::from_utf8_lossy(bytes).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or(("", text.as_str()));
    let mut out_body = String::new();
    let mut touched = false;
    for line in body.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        let (prefix, payload) = trimmed.strip_prefix("data: ").map_or(("", trimmed), |p| ("data: ", p));
        if let Ok(v) = serde_json::from_str::<Value>(payload)
            && v.is_object()
            && rng.chance(40)
        {
            let m = mutate_json(&v, rng);
            out_body.push_str(prefix);
            out_body.push_str(&serde_json::to_string(&m).unwrap_or_default());
            out_body.push_str(&line[trimmed.len()..]);
            touched = true;
            continue;
        }
        out_body.push_str(line);
    }
    if !touched {
        return mutate_bytes(bytes, rng);
    }
    // a fixed Content-Length would now be wrong: drop it, so the body runs to the end of the connection
    let head: Vec<&str> =
        head.split("\r\n").filter(|h| !h.to_ascii_lowercase().starts_with("content-length")).collect();
    format!("{}\r\n\r\n{out_body}", head.join("\r\n")).into_bytes()
}

fn stream_input(raw: &Raw, corpus: &[(String, Vec<u8>)], rng: &mut Rng) {
    let (provider, base) = &corpus[rng.below(corpus.len())];
    let bytes = match rng.below(10) {
        0..=3 => mutate_bytes(base, rng),
        4..=8 => mutate_payloads(base, rng),
        _ => {
            let other = &corpus[rng.below(corpus.len())].1;
            let cut = rng.below(base.len() + 1);
            let from = rng.below(other.len() + 1);
            [&base[..cut], &other[from..]].concat()
        }
    };
    raw.set(vec![Answer::Bytes(bytes)]);
    provider_call(raw, provider);
}

fn provider_call(raw: &Raw, provider: &str) {
    let Ok(mut prov) = emptyhand_providers::get(Some(provider)) else { return };
    let cfg = base_cfg(&raw.url, provider);
    let items = vec![prov.user(vec![json!({"type": "input_text", "text": "hello"})])];
    let tools = vec![
        json!({"type": "function", "name": "bash", "description": "run", "parameters": {"type": "object", "properties": {}}}),
    ];
    let ends = RefCell::new(Vec::new());
    let req = Request {
        cfg: &cfg,
        prompt: "You are a fuzz target.",
        items: &items,
        tools: &tools,
        session_id: "fuzz",
        request_ends: &ends,
    };
    let mut wire = FuzzWire { cancel: Cancel::default(), no_opts: false, events: 0 };
    // A key: the Anthropic provider answers 401 without one before it connects, so its reader would never be fed.
    if let Ok(resp) = prov.send(&req, &mut wire, Some("fz"), "turn") {
        let (mut got, _calls, _text) = prov.digest(&resp, true);
        let _ = prov.open_calls(&got);
        let _ = prov.pair_calls(&mut got, "fuzz");
        let _ = prov.strip_images(&mut got);
        let _ = prov.strip_reasoning(&mut got);
    }
}

// ---- the MCP tier --------------------------------------------------------------------------------------------------- //

fn http_json(status: &str, body: &Value) -> Vec<u8> {
    let b = serde_json::to_vec(body).unwrap_or_default();
    let mut out = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nMcp-Session-Id: s1\r\nContent-Length: {}\r\n\r\n",
        b.len()
    )
    .into_bytes();
    out.extend(b);
    out
}

fn http_sse(body: &[Value]) -> Vec<u8> {
    let mut out = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n".to_vec();
    for m in body {
        out.extend(format!("event: message\ndata: {}\n\n", serde_json::to_string(m).unwrap_or_default()).into_bytes());
    }
    out
}

const PNG_1X1: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

fn mcp_bases(id: u64) -> Vec<Value> {
    let r = |result: Value| json!({"jsonrpc": "2.0", "id": id, "result": result});
    vec![
        r(
            json!({"protocolVersion": "2025-06-18", "capabilities": {"tools": {"listChanged": true}}, "serverInfo": {"name": "fz", "version": "1"}}),
        ),
        r(
            json!({"tools": [{"name": "t", "description": "a tool", "inputSchema": {"type": "object", "properties": {"a": {"type": "string"}}}},
                           {"name": "u", "inputSchema": {"type": "object"}, "annotations": {"readOnlyHint": true}}], "nextCursor": null}),
        ),
        r(
            json!({"content": [{"type": "text", "text": "ok"}, {"type": "image", "data": PNG_1X1, "mimeType": "image/png"},
                             {"type": "audio", "data": "AAAA", "mimeType": "audio/wav"},
                             {"type": "resource", "resource": {"uri": "file:///x", "text": "body"}},
                             {"type": "resource_link", "uri": "file:///y", "name": "y"}],
                 "structuredContent": {"a": 1}, "isError": false}),
        ),
        json!({"jsonrpc": "2.0", "id": 99, "method": "ping"}),
        json!({"jsonrpc": "2.0", "method": "notifications/message", "params": {"level": "info", "data": "x"}}),
        json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000, "message": "nope"}}),
    ]
}

fn mcp_input(raw: &Raw, work: &Path, rng: &mut Rng) {
    // requests are numbered 1 (initialize), 2 (tools/list), 3 (tools/call); the notification gets an empty 202
    let mut steps: Vec<Vec<u8>> = Vec::new();
    for (i, id) in [(0usize, 1u64), (1, 2), (2, 3)] {
        let mut msgs = vec![mcp_bases(id)[i].clone()];
        if rng.chance(15) {
            msgs.insert(0, mcp_bases(id)[3 + rng.below(3)].clone());
        }
        if rng.chance(50) {
            let k = rng.below(msgs.len());
            msgs[k] = mutate_json(&msgs[k], rng);
        }
        let mut bytes = if rng.chance(50) {
            http_sse(&msgs)
        } else if msgs.len() == 1 {
            http_json("200 OK", &msgs[0])
        } else {
            http_json("200 OK", &json!(msgs))
        };
        if rng.chance(25) {
            bytes = mutate_bytes(&bytes, rng);
        }
        steps.push(bytes);
    }
    let accepted = b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n".to_vec();
    raw.set(vec![
        Answer::Bytes(steps[0].clone()),
        Answer::Bytes(accepted),
        Answer::Bytes(steps[1].clone()),
        Answer::Bytes(steps[2].clone()),
    ]);
    let spec = json!({"url": raw.url});
    let Ok(mut client) = emptyhand_control::mcp::Client::open("fz", &spec, 3.0) else { return };
    let _ = client.tools();
    if let Ok(result) = client.call("t", &json!({"a": "b"})) {
        let save = work.join("mcp-saved");
        let _ = std::fs::create_dir_all(&save);
        let _ = emptyhand_control::mcp::result_text(&result, Some(&save));
        let _ = std::fs::remove_dir_all(&save);
    }
}

// ---- the ACP tier --------------------------------------------------------------------------------------------------- //

fn acp_frames(work: &Path) -> Vec<Value> {
    let cwd = work.to_string_lossy().replace('\\', "/");
    let file = format!("file:///{}/a.txt", cwd.trim_start_matches('/'));
    vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": 1, "clientCapabilities": {"fs": {"readTextFile": true}}}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {"cwd": work.to_string_lossy(), "mcpServers": []}}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "session/prompt", "params": {"sessionId": "<SID>", "prompt": [
            {"type": "text", "text": "hello"},
            {"type": "resource_link", "uri": file, "name": "a.txt"},
            {"type": "resource", "resource": {"uri": "file:///x.txt", "text": "embedded", "mimeType": "text/plain"}},
            {"type": "image", "data": PNG_1X1, "mimeType": "image/png"}]}}),
        json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": "<SID>"}}),
        json!({"jsonrpc": "2.0", "id": 4, "method": "session/load", "params": {"sessionId": "<SID>", "cwd": work.to_string_lossy(), "mcpServers": []}}),
        json!({"jsonrpc": "2.0", "id": 5, "method": "session/prompt", "params": {"sessionId": "<SID>", "prompt": [{"type": "text", "text": "again"}]}}),
    ]
}

fn acp_input(model_url: &str, work: &Path, rng: &mut Rng) {
    let writes: Arc<Mutex<Vec<Value>>> = Arc::default();
    let sink = Arc::clone(&writes);
    let overrides = base_cfg(model_url, "openai-responses");
    let server =
        emptyhand_control::acp::Server::new(Arc::new(move |v: Value| sink.lock().expect("sink").push(v)), overrides);
    let frames = acp_frames(work);
    for (k, frame) in frames.iter().enumerate() {
        let frame = if rng.chance(35) { mutate_json(frame, rng) } else { frame.clone() };
        let sid = writes
            .lock()
            .expect("sink")
            .iter()
            .find_map(|w| w.pointer("/result/sessionId").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_else(|| "none".into());
        let mut bytes = serde_json::to_string(&frame).unwrap_or_default().replace("<SID>", &sid).into_bytes();
        if rng.chance(15) {
            bytes = mutate_bytes(&bytes, rng);
        }
        server.receive(&bytes);
        if frame.get("method").and_then(Value::as_str) == Some("session/prompt") {
            // a prompt answers when its turn ends: wait for it (or give up and move on)
            let id = frame.get("id").cloned();
            let deadline = Instant::now() + Duration::from_secs(15);
            while Instant::now() < deadline
                && !writes
                    .lock()
                    .expect("sink")
                    .iter()
                    .any(|w| w.get("id") == id.as_ref() && (w.get("result").is_some() || w.get("error").is_some()))
            {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        let _ = k;
    }
    server.close();
}

// ---- the transcript tier -------------------------------------------------------------------------------------------- //

struct Fixture {
    provider: String,
    transcript: Vec<Value>,
    meta: Value,
    journal: Vec<String>,
}

fn fixtures(spec: &Path) -> Vec<Fixture> {
    let mut out = Vec::new();
    let mut names: Vec<PathBuf> =
        std::fs::read_dir(spec.join("fixtures")).expect("fixtures").flatten().map(|e| e.path()).collect();
    names.sort();
    for p in names {
        let name = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let Ok(fx) = serde_json::from_slice::<Value>(&std::fs::read(&p).unwrap_or_default()) else { continue };
        let Ok(sc) = serde_json::from_slice::<Value>(
            &std::fs::read(spec.join("scenarios").join(format!("{name}.json"))).unwrap_or_default(),
        ) else {
            continue;
        };
        let provider = sc["provider"].as_str().unwrap_or("openai-responses").to_string();
        if !PROVIDERS.contains(&provider.as_str()) {
            continue;
        }
        let Some(transcript) = fx["transcript"].as_array().cloned() else { continue };
        let journal = fx["journal"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|k| serde_json::to_string(&json!({"kind": k, "t": 1.0})).unwrap_or_default())
            .collect();
        out.push(Fixture { provider, transcript, meta: fx["meta"].clone(), journal });
    }
    out
}

fn transcript_input(models: &[(String, String)], fx: &[Fixture], work: &Path, rng: &mut Rng) {
    let f = &fx[rng.below(fx.len())];
    let url = &models.iter().find(|(p, _)| *p == f.provider).expect("a model per provider").1;
    let src = work.join("src-session");
    let wd = work.join("wd");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::create_dir_all(src.join(".state"));
    let _ = std::fs::create_dir_all(src.join("log"));
    let _ = std::fs::create_dir_all(&wd);
    let mut transcript = json!({"items": f.transcript});
    if rng.chance(80) {
        transcript = mutate_json(&transcript, rng);
    }
    let mut tbytes = serde_json::to_vec(&transcript).unwrap_or_default();
    if rng.chance(15) {
        tbytes = mutate_bytes(&tbytes, rng);
    }
    let mut meta = f.meta.clone();
    if let Value::Object(m) = &mut meta {
        m.insert("session_id".into(), json!("fz"));
        m.insert("t0".into(), json!(1.0));
        m.insert("status".into(), json!("done"));
    }
    if rng.chance(40) {
        meta = mutate_json(&meta, rng);
    }
    let mut cfg = Value::Object(base_cfg(url, &f.provider));
    cfg["workdir"] = json!(wd.to_string_lossy());
    if rng.chance(20) {
        cfg = mutate_json(&cfg, rng);
        // Never somewhere else. A mutation that is no longer an object names no host, and indexing one would
        // panic in the fuzzer instead of the code under test.
        if let Value::Object(m) = &mut cfg {
            m.insert("api_base".into(), json!(url));
        }
    }
    let mut journal = f.journal.join("\n").into_bytes();
    if rng.chance(30) {
        journal = mutate_bytes(&journal, rng);
    }
    let _ = std::fs::write(src.join("session.json"), serde_json::to_vec(&json!({"id": "fz"})).unwrap_or_default());
    let _ = std::fs::write(src.join("config.json"), serde_json::to_vec(&cfg).unwrap_or_default());
    let _ = std::fs::write(src.join("prompt.md"), emptyhand_core::text::PROMPT);
    let _ = std::fs::write(src.join("task.md"), "Continue.\n");
    let _ = std::fs::write(src.join("transcript.json"), &tbytes);
    let _ = std::fs::write(src.join(".state").join("meta.json"), serde_json::to_vec(&meta).unwrap_or_default());
    let _ = std::fs::write(src.join("log").join("journal.jsonl"), &journal);

    let t = Instant::now();
    let Ok(d) = emptyhand_session::import(&src) else { return };
    let t_import = t.elapsed();
    {
        let mut agent = emptyhand_core::Agent::new(&d);
        agent.io.log_to_stderr = false;
        if let Ok(lock) = agent.lock() {
            let _ = agent.run();
            drop(lock);
        }
    }
    let t_run = t.elapsed();
    let _ = emptyhand_session::export::export_markdown(&d, 40);
    let _ = emptyhand_session::export::export_html(&d);
    if t.elapsed() > Duration::from_secs(5) {
        let status = std::fs::read(d.join(".state").join("meta.json"))
            .ok()
            .and_then(|m| serde_json::from_slice::<Value>(&m).ok())
            .map(|m| format!("{} {}", m["status"], m["finish_summary"]))
            .unwrap_or_default();
        eprintln!(
            "slow transcript input {}: import {:.1} s, run {:.1} s, export {:.1} s; {status}",
            INPUT.load(Relaxed),
            t_import.as_secs_f64(),
            (t_run - t_import).as_secs_f64(),
            (t.elapsed() - t_run).as_secs_f64()
        );
    }
    let _ = std::fs::remove_dir_all(&d);
}

// ---- bombs ---------------------------------------------------------------------------------------------------------- //

fn bombs(raw: &Raw, work: &Path) {
    const TOTAL: usize = 512 << 20;
    for provider in PROVIDERS {
        let head = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\ndata: ".to_vec();
        run_one(&format!("bomb: a 512 MB line to the {provider} stream reader"), u64::MAX - 1, || {
            raw.set(vec![Answer::Endless { head: head.clone(), fill: b'a', total: TOTAL }]);
            provider_call(raw, provider);
        });
    }
    run_one("bomb: a 512 MB line to an MCP client (event stream)", u64::MAX - 2, || {
        let head = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\ndata: ".to_vec();
        raw.set(vec![Answer::Endless { head, fill: b'a', total: TOTAL }]);
        let _ = emptyhand_control::mcp::Client::open("fz", &json!({"url": raw.url}), 30.0);
    });
    run_one("bomb: a 512 MB JSON body to an MCP client", u64::MAX - 3, || {
        let head = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n\"".to_vec();
        raw.set(vec![Answer::Endless { head, fill: b'a', total: TOTAL }]);
        let _ = emptyhand_control::mcp::Client::open("fz", &json!({"url": raw.url}), 30.0);
    });
    let _ = work;
}

// ---- the driver ----------------------------------------------------------------------------------------------------- //

static PANICS: AtomicUsize = AtomicUsize::new(0);
static FIRST_PANICS: Mutex<Vec<String>> = Mutex::new(Vec::new());
static STARTED: Mutex<Option<Instant>> = Mutex::new(None);

struct Tally {
    inputs: usize,
    panicked: Vec<u64>,
    peak_max: (usize, u64),
    big: Vec<(u64, usize)>,
}

static TALLY: Mutex<Tally> = Mutex::new(Tally { inputs: 0, panicked: Vec::new(), peak_max: (0, 0), big: Vec::new() });
/// An input whose peak heap passes this is listed (not a failure by itself: the bombs are judged on it).
const BIG: usize = 256 << 20;

fn run_one(label: &str, i: u64, f: impl FnOnce()) {
    INPUT.store(i, Relaxed);
    let base = CURRENT.load(Relaxed);
    PEAK.store(base, Relaxed);
    let before = PANICS.load(Relaxed);
    *STARTED.lock().expect("started") = Some(Instant::now());
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    *STARTED.lock().expect("started") = None;
    let peak = PEAK.load(Relaxed).saturating_sub(base);
    let mut t = TALLY.lock().expect("tally");
    t.inputs += 1;
    if PANICS.load(Relaxed) > before {
        t.panicked.push(i);
    }
    if peak > t.peak_max.0 {
        t.peak_max = (peak, i);
    }
    if peak > BIG {
        t.big.push((i, peak));
    }
    if !label.is_empty() {
        eprintln!("{label}: peak heap {:.1} MB", peak as f64 / 1048576.0);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let flag = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let positional: Vec<&String> = {
        let mut out = Vec::new();
        let mut skip = false;
        for a in &args[1..] {
            if skip {
                skip = false;
                continue;
            }
            if matches!(a.as_str(), "--tier" | "--only" | "--from") {
                skip = true;
                continue;
            }
            if a.starts_with("--") {
                continue;
            }
            out.push(a);
        }
        out
    };
    if positional.len() < 2 {
        eprintln!(
            "usage: emptyhand-fuzz <work dir> <count> [--tier stream|mcp|acp|transcript] [--only i] [--from i] [--bombs]"
        );
        std::process::exit(2);
    }
    let work = std::path::absolute(positional[0]).expect("work dir");
    let count: u64 = positional[1].parse().expect("count");
    let only: Option<u64> = flag("--only").map(|v| v.parse().expect("--only"));
    let from: u64 = flag("--from").map_or(0, |v| v.parse().expect("--from"));
    let tiers: Vec<String> =
        flag("--tier").map_or_else(|| ["stream", "mcp", "acp", "transcript"].map(String::from).to_vec(), |t| vec![t]);
    let spec = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("spec");

    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).expect("work dir");
    let home = work.join("home");
    std::fs::create_dir_all(&home).expect("home");
    // SAFETY: no other thread exists yet.
    unsafe {
        std::env::set_var("EMPTYHAND_HOME", &home);
        std::env::remove_var("OPENAI_API_KEY");
        std::env::remove_var("ANTHROPIC_API_KEY");
    }
    std::fs::write(work.join("a.txt"), "a file the prompt links to\n").expect("a.txt");

    std::panic::set_hook(Box::new(|info| {
        PANICS.fetch_add(1, Relaxed);
        let mut first = FIRST_PANICS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if first.len() < 20 {
            let msg = info
                .payload()
                .downcast_ref::<&str>()
                .map(|s| (*s).to_string())
                .or_else(|| info.payload().downcast_ref::<String>().cloned())
                .unwrap_or_default();
            let at = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
            first.push(format!("input {}: {msg} at {at}", INPUT.load(Relaxed)));
        }
    }));

    // the watchdog: an input that runs past a minute is a hang, reported with its index
    std::thread::spawn(|| {
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let started = *STARTED.lock().expect("started");
            if started.is_some_and(|s| s.elapsed() > Duration::from_secs(60)) {
                eprintln!("HANG at input {} (resume with --from {})", INPUT.load(Relaxed), INPUT.load(Relaxed) + 1);
                std::process::exit(3);
            }
        }
    });

    let raw = Raw::start();
    let models: Vec<(String, String)> = PROVIDERS
        .iter()
        .map(|p| {
            let fake = emptyhand_testkit::Fake::responding(
                p,
                |_, _| json!({"output": [{"say": "done"}], "content": "done", "blocks": [{"text": "done"}]}),
            );
            let url = fake.url.clone();
            std::mem::forget(fake); // lives for the whole run
            ((*p).to_string(), url)
        })
        .collect();
    let t0 = Instant::now();
    let corpus = if tiers.iter().any(|t| t == "stream") { stream_corpus(&spec) } else { Vec::new() };
    let fx = if tiers.iter().any(|t| t == "transcript") { fixtures(&spec) } else { Vec::new() };
    eprintln!("corpus: {} captured answers, {} fixtures ({:.1} s)", corpus.len(), fx.len(), t0.elapsed().as_secs_f64());

    let t0 = Instant::now();
    for tier in &tiers {
        let salt: u64 = match tier.as_str() {
            "stream" => 1,
            "mcp" => 2,
            "acp" => 3,
            "transcript" => 4,
            other => panic!("unknown tier {other}"),
        };
        let t1 = Instant::now();
        let before = TALLY.lock().expect("tally").inputs;
        for i in from..count {
            if only.is_some_and(|o| o != i) {
                continue;
            }
            let mut rng = Rng::new(i.wrapping_mul(0x1000_0000_01B3) ^ (salt << 56));
            let wd = work.join("in");
            let _ = std::fs::remove_dir_all(&wd);
            let _ = std::fs::create_dir_all(&wd);
            let _ = std::fs::copy(work.join("a.txt"), wd.join("a.txt"));
            run_one("", i, || match tier.as_str() {
                "stream" => stream_input(&raw, &corpus, &mut rng),
                "mcp" => mcp_input(&raw, &wd, &mut rng),
                "acp" => acp_input(&models[0].1, &wd, &mut rng),
                _ => transcript_input(&models, &fx, &wd, &mut rng),
            });
            let _ = std::fs::remove_dir_all(home.join("sessions"));
        }
        let n = TALLY.lock().expect("tally").inputs - before;
        eprintln!("tier {tier}: {n} inputs in {:.1} s", t1.elapsed().as_secs_f64());
    }
    if args.iter().any(|a| a == "--bombs") {
        bombs(&raw, &work);
    }

    let t = TALLY.lock().expect("tally");
    println!(
        "inputs {}, panics {} (in {} inputs), huge allocations {}, worst peak heap {:.1} MB (input {}), {:.1} s",
        t.inputs,
        PANICS.load(Relaxed),
        t.panicked.len(),
        u8::from(HUGE_SEEN.load(Relaxed)),
        t.peak_max.0 as f64 / 1048576.0,
        t.peak_max.1,
        t0.elapsed().as_secs_f64()
    );
    for (i, peak) in &t.big {
        println!("  big: input {i} peaked at {:.1} MB", *peak as f64 / 1048576.0);
    }
    for p in FIRST_PANICS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter() {
        println!("  panic: {p}");
    }
    let failed = !t.panicked.is_empty() || HUGE_SEEN.load(Relaxed);
    std::process::exit(i32::from(failed));
}
