//! `emptyhand web`: the local server's API over real sessions, and who it answers. Ported from Freehand's
//! `tests/test_server.py` and `tests/test_daemon.py` (v0.1.5). Each test runs its own `emptyhand web --json` with a
//! home of its own, against the scripted fake model (spec/FAKE.md).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use emptyhand_api::{Value, json};
use emptyhand_testkit::{Fake, temp_root};

const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(30);
    while Instant::now() < end {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting for {what}");
}

struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(json!({"text": String::from_utf8_lossy(&self.body)}))
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

struct Web {
    child: Child,
    port: u16,
    token: String,
    home: PathBuf,
    cwd: PathBuf,
}

impl Drop for Web {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Web {
    /// A server started in `cwd` (made under a scratch root), with `settings` as its config.json.
    fn start(settings: Value) -> Self {
        let root = temp_root();
        Self::start_in(&root, &root.join("project"), settings)
    }

    fn start_in(root: &Path, cwd: &Path, settings: Value) -> Self {
        let home = root.join("home");
        std::fs::create_dir_all(&home).expect("home");
        std::fs::create_dir_all(cwd).expect("cwd");
        let mut s = json!({"session_titles": "off", "api_key_env": null});
        for (k, v) in settings.as_object().cloned().unwrap_or_default() {
            s[&k] = v;
        }
        std::fs::write(home.join("config.json"), serde_json::to_vec(&s).expect("json")).expect("config");
        let mut child = Command::new(env!("CARGO_BIN_EXE_emptyhand"))
            .args(["web", "--json", "--no-open"])
            .current_dir(cwd)
            .env("EMPTYHAND_HOME", &home)
            .env_remove("OPENAI_API_KEY")
            .env_remove("EMPTYHAND_WEB_DIR")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("emptyhand web");
        let mut line = String::new();
        BufReader::new(child.stdout.take().expect("stdout")).read_line(&mut line).expect("address");
        let v: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("not JSON: {line:?}"));
        let url = v["url"].as_str().expect("url").to_string();
        let port = url.split(':').nth(2).and_then(|r| r.split('/').next()).and_then(|p| p.parse().ok()).expect("port");
        let token = url.split("token=").nth(1).expect("token").to_string();
        let cwd = std::fs::canonicalize(cwd).map(strip).unwrap_or_else(|_| cwd.to_path_buf());
        Self { child, port, token, home, cwd }
    }

    /// A GET without the token, reading only the status line (an event stream never ends).
    fn status_line(&self, path: &str) -> u16 {
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).expect("connect");
        s.set_read_timeout(Some(Duration::from_secs(30))).expect("timeout");
        s.write_all(format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n", self.port).as_bytes()).expect("send");
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line).expect("status");
        line.split(' ').nth(1).and_then(|c| c.parse().ok()).expect("code")
    }

    fn raw(&self, method: &str, path: &str, body: Option<&[u8]>, headers: &[(&str, &str)], token: bool) -> Reply {
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).expect("connect");
        s.set_read_timeout(Some(Duration::from_secs(30))).expect("timeout");
        let mut head = format!("{method} {path} HTTP/1.1\r\n");
        let have = |k: &str| headers.iter().any(|(h, _)| h.eq_ignore_ascii_case(k));
        if !have("host") {
            head.push_str(&format!("Host: 127.0.0.1:{}\r\n", self.port));
        }
        if token && !have("authorization") {
            head.push_str(&format!("Authorization: Bearer {}\r\n", self.token));
        }
        if body.is_some() && !have("content-type") {
            head.push_str("Content-Type: application/json\r\n");
        }
        for (k, v) in headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str(&format!("Content-Length: {}\r\nConnection: close\r\n\r\n", body.map_or(0, <[u8]>::len)));
        s.write_all(head.as_bytes()).expect("write");
        if let Some(b) = body {
            s.write_all(b).expect("body");
        }
        let mut raw = Vec::new();
        let _ = s.read_to_end(&mut raw);
        let at = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("a reply");
        let head = String::from_utf8_lossy(&raw[..at]).into_owned();
        let mut lines = head.lines();
        let status = lines.next().and_then(|l| l.split_whitespace().nth(1)).and_then(|c| c.parse().ok()).unwrap_or(0);
        let headers = lines
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
            .collect();
        Reply { status, headers, body: raw[at + 4..].to_vec() }
    }

    fn get(&self, path: &str) -> (u16, Value) {
        let r = self.raw("GET", path, None, &[], true);
        (r.status, r.json())
    }

    fn post(&self, path: &str, body: Value) -> (u16, Value) {
        let r = self.raw("POST", path, Some(serde_json::to_string(&body).expect("json").as_bytes()), &[], true);
        (r.status, r.json())
    }

    fn q(&self) -> String {
        format!("cwd={}", enc(&self.cwd.to_string_lossy()))
    }

    fn trust(&self) {
        assert_eq!(self.post("/api/trust", json!({"trusted": true, "cwd": self.cwd.to_string_lossy()})).0, 200);
    }

    fn create(&self) -> String {
        let (status, made) = self.post("/api/sessions", json!({"cwd": self.cwd.to_string_lossy()}));
        assert_eq!(status, 200, "{made}");
        made["id"].as_str().expect("id").to_string()
    }

    /// Read the session's event stream into a list until the test ends.
    fn events(&self, sid: &str, after: Option<u64>) -> Arc<Mutex<Vec<Value>>> {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).expect("connect");
        let extra = after.map(|a| format!("Last-Event-ID: {a}\r\n")).unwrap_or_default();
        write!(
            s,
            "GET /api/sessions/{sid}/events HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\n{extra}\r\n",
            self.port, self.token
        )
        .expect("write");
        let got = Arc::clone(&seen);
        std::thread::spawn(move || {
            for line in BufReader::new(s).lines() {
                let Ok(line) = line else { return };
                if let Some(d) = line.strip_prefix("data: ")
                    && let Ok(v) = serde_json::from_str::<Value>(d)
                {
                    got.lock().expect("lock").push(v);
                }
            }
        });
        let probe = Arc::clone(&seen);
        wait_until("the event stream", || probe.lock().expect("lock").first().is_some_and(|e| e["type"] == "hello"));
        seen
    }
}

fn strip(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy().into_owned();
    s.strip_prefix(r"\\?\").map(PathBuf::from).unwrap_or(p)
}

fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"_.-~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn kinds(seen: &Arc<Mutex<Vec<Value>>>) -> Vec<String> {
    seen.lock().expect("lock").iter().map(|e| e["type"].as_str().unwrap_or("").to_string()).collect()
}

fn idle(seen: &Arc<Mutex<Vec<Value>>>) -> bool {
    kinds(seen).iter().any(|k| k == "idle")
}

fn call(command: &str) -> Value {
    json!([{"call": {"name": "bash", "args": {"command": command, "description": "run it"}}}])
}

fn say(text: &str) -> Value {
    json!([{"say": text}])
}

#[test]
fn a_session_is_created_run_and_read_back_through_the_api() {
    let fake = Fake::start(
        "openai-responses",
        vec![call("echo hi > made.txt && cat made.txt"), say("Made **made.txt**."), say("Second answer.")],
        vec![],
    );
    let web = Web::start(json!({"api_base": fake.url}));
    web.trust();
    let (status, state) = web.get(&format!("/api/state?{}", web.q()));
    assert_eq!(status, 200);
    assert_eq!(state["cwd"], json!(web.cwd.to_string_lossy()));
    assert_eq!(state["sessions"], json!([]));
    // before there is a session, the input shows the model and the effort one would get
    assert!(state["efforts"].as_array().expect("efforts").contains(&state["reasoning_effort"]));

    let sid = web.create();
    let seen = web.events(&sid, None);
    assert_eq!(
        web.post(&format!("/api/sessions/{sid}/message"), json!({"text": "make a file"})),
        (200, json!({"result": "started"}))
    );
    wait_until("the turn to end", || idle(&seen));

    let k = kinds(&seen);
    assert_eq!(&k[..2], ["hello", "user"]);
    assert!(k.contains(&"tool_start".to_string()));
    assert_eq!(&k[k.len() - 2..], ["turn_end", "idle"]);
    let events = seen.lock().expect("lock").clone();
    let tool = events.iter().find(|e| e["type"] == "tool_end").expect("tool_end");
    assert_eq!(tool["output"], "hi");
    assert_eq!(tool["ok"], true);
    let text: String =
        events.iter().filter(|e| e["type"] == "text").map(|e| e["delta"].as_str().unwrap_or("")).collect();
    assert_eq!(text, "Made **made.txt**.");
    assert_eq!(events[events.len() - 2]["status"], "replied");
    assert_eq!(events[events.len() - 1]["state"]["busy"], false);
    let seqs: Vec<u64> = events[1..].iter().map(|e| e["seq"].as_u64().expect("seq")).collect();
    let mut sorted = seqs.clone();
    sorted.sort_unstable();
    assert_eq!(seqs, sorted);
    assert_eq!(std::fs::read_to_string(web.cwd.join("made.txt")).expect("made").replace("\r\n", "\n"), "hi\n");
    let first = fake.seen.lock().expect("seen").requests[0]["input"][0]["content"][0]["text"]
        .as_str()
        .expect("text")
        .to_string();
    assert!(first.starts_with("<context>\n<environment>") && first.ends_with("make a file"));

    let (_, data) = web.get(&format!("/api/sessions/{sid}"));
    let types: Vec<&str> =
        data["history"].as_array().expect("history").iter().map(|e| e["type"].as_str().unwrap_or("")).collect();
    assert_eq!(types, ["user", "tool", "assistant", "changes"]);
    assert!(data["history"][3]["files"].as_array().expect("files").iter().any(|f| f["path"] == "made.txt"));
    assert_eq!(data["history"][1]["output"], "hi");
    assert_eq!(data["history"][2]["text"], "Made **made.txt**.");
    let times: Vec<f64> =
        data["history"].as_array().expect("history")[..3].iter().map(|e| e["at"].as_f64().expect("at")).collect();
    assert!(times.windows(2).all(|w| w[0] <= w[1]) && times[0] > 1e9);
    assert_eq!(data["state"]["title"], "make a file");
    assert_eq!(data["state"]["model_calls"], 2);
    let (_, state) = web.get(&format!("/api/state?{}", web.q()));
    assert_eq!(
        state["sessions"].as_array().expect("sessions").iter().map(|s| s["id"].clone()).collect::<Vec<_>>(),
        [json!(sid)]
    );
    let records: Value = serde_json::from_slice(
        &std::fs::read(web.home.join("sessions").join(&sid).join("messages.json")).expect("messages"),
    )
    .expect("json");
    assert_eq!(records[0]["text"], "make a file");
    assert_eq!(records[0]["items"], 0); // what Esc Esc goes back to
}

#[test]
fn a_new_folder_is_asked_about_and_no_credentials_is_said_before_a_turn() {
    let web = Web::start(json!({}));
    let cwd = web.cwd.to_string_lossy().into_owned();
    let (status, err) = web.post("/api/sessions", json!({"cwd": cwd}));
    assert_eq!(status, 409);
    assert_eq!(err["code"], "needs_trust");
    assert_eq!(web.post("/api/trust", json!({"trusted": false, "cwd": cwd})), (200, json!({"ok": true})));
    let sid = web.create();
    let (status, err) = web.post(&format!("/api/sessions/{sid}/message"), json!({"text": "hello"}));
    assert_eq!(status, 409);
    assert!(err["error"].as_str().unwrap_or("").contains("API key"), "{err}");
    let (_, data) = web.get(&format!("/api/sessions/{sid}"));
    assert_eq!(data["history"], json!([]));
    assert_eq!(data["state"]["busy"], false);
    assert_eq!(web.get("/api/sessions/nope").0, 404);
    assert_eq!(web.get("/api/sessions/..").0, 404);
}

#[test]
fn only_the_page_that_holds_the_token_is_answered() {
    let web = Web::start(json!({}));
    assert_eq!(web.raw("GET", "/api/state", None, &[], false).status, 403);
    assert_eq!(web.raw("GET", "/api/state", None, &[("Authorization", "Bearer wrong")], false).status, 403);
    assert_eq!(web.raw("GET", "/api/state", None, &[("Host", "evil.example:80")], true).status, 403); // DNS rebinding
    let body = br#"{"trusted": true}"#;
    assert_eq!(web.raw("POST", "/api/trust", Some(body), &[("Origin", "https://evil.example")], true).status, 403);
    assert_eq!(web.raw("POST", "/api/trust", Some(body), &[("Content-Type", "text/plain")], true).status, 403);
    let page = web.raw("GET", &format!("/?token={}", web.token), None, &[], false);
    assert_eq!(page.status, 200);
    assert!(String::from_utf8_lossy(&page.body).contains("<title>Emptyhand</title>"));
    assert!(page.header("Content-Security-Policy").unwrap_or("").contains("default-src 'self'"));
    assert!(page.header("Set-Cookie").is_none());
    assert_eq!(web.raw("GET", "/?token=wrong", None, &[], false).status, 403);
    assert_eq!(web.raw("GET", "/", None, &[("Host", "evil.example:80")], false).status, 403);
    assert!(web.get("/api/state").1["version"].is_string());
}

#[test]
fn a_short_lived_ticket_authorizes_only_asset_routes() {
    use base64::Engine;
    let web = Web::start(json!({}));
    web.trust();
    std::fs::write(web.cwd.join("dot.png"), base64::engine::general_purpose::STANDARD.decode(PNG).expect("png"))
        .expect("write");
    let sid = web.create();
    let (_, data) = web.get(&format!("/api/sessions/{sid}"));
    let ticket = data["asset_ticket"].as_str().expect("ticket").to_string();
    assert!(data["asset_ticket_expires_in"].as_f64().expect("ttl") > 0.0);
    let img = web.raw("GET", &format!("/api/sessions/{sid}/file?path=dot.png&ticket={ticket}"), None, &[], false);
    assert_eq!(img.status, 200);
    assert!(img.body.starts_with(b"\x89PNG"));
    // F-09: the asset ticket does not open the live stream; the events ticket opens nothing else
    let events = data["events_ticket"].as_str().expect("events ticket").to_string();
    assert_ne!(events, ticket);
    assert_eq!(web.status_line(&format!("/api/sessions/{sid}/events?ticket={events}")), 200);
    assert_eq!(web.status_line(&format!("/api/sessions/{sid}/events?ticket={ticket}")), 403);
    for path in [
        format!("/api/sessions/{sid}/file?path=dot.png&ticket={events}"),
        format!("/api/sessions/{sid}/images/x.png?ticket={events}"),
        format!("/api/sessions/{sid}/context?ticket={events}"),
    ] {
        assert_eq!(web.raw("GET", &path, None, &[], false).status, 403, "{path}");
    }
    for path in [format!("/api/sessions/{sid}/context"), format!("/api/sessions/{sid}/export"), "/api/state".into()] {
        assert_eq!(web.raw("GET", &format!("{path}?ticket={ticket}"), None, &[], false).status, 403, "{path}");
    }
    assert_eq!(
        web.raw("POST", &format!("/api/trust?ticket={ticket}"), Some(br#"{"trusted": true}"#), &[], false).status,
        403
    );
    // a fresh ticket for the same scope; a held one is renewed, not replaced; another session gets its own
    let scope = enc(&format!("/api/sessions/{sid}/"));
    let (status, fresh) = web.get(&format!("/api/ticket?scope={scope}&held={ticket}"));
    assert_eq!(status, 200);
    assert_eq!(fresh["ticket"], json!(ticket));
    assert_eq!(web.get("/api/ticket?scope=%2Fapi%2Fstate").0, 400);
    // only the page can ask: a ticket cannot keep itself alive
    assert_eq!(
        web.raw("GET", &format!("/api/ticket?scope={scope}&held={ticket}&ticket={ticket}"), None, &[], false).status,
        403
    );
    let other = web.create();
    assert_eq!(
        web.raw("GET", &format!("/api/sessions/{other}/file?path=dot.png&ticket={ticket}"), None, &[], false).status,
        403
    );
}

#[test]
fn missed_events_are_replayed_from_the_last_event_id() {
    let fake = Fake::start("openai-responses", vec![say("one two three")], vec![]);
    let web = Web::start(json!({"api_base": fake.url}));
    web.trust();
    let sid = web.create();
    let seen = web.events(&sid, None);
    web.post(&format!("/api/sessions/{sid}/message"), json!({"text": "count"}));
    wait_until("the turn to end", || idle(&seen));
    let all = seen.lock().expect("lock").clone();
    let first = all[1]["seq"].as_u64().expect("seq");
    let again = web.events(&sid, Some(first));
    let later: Vec<u64> = all[2..].iter().map(|e| e["seq"].as_u64().expect("seq")).collect();
    wait_until("the replay", || again.lock().expect("lock").len() > later.len());
    let replay = again.lock().expect("lock").clone();
    assert_eq!(replay[0]["type"], "hello");
    assert_eq!(replay[0]["resumed"], true);
    assert_eq!(replay[1..=later.len()].iter().map(|e| e["seq"].as_u64().expect("seq")).collect::<Vec<_>>(), later);
    // a gap too old (or a number from another server) gets the state alone
    let fresh = web.events(&sid, Some(999_999));
    assert_eq!(fresh.lock().expect("lock")[0]["resumed"], false);
}

#[test]
fn messages_while_the_model_works_are_queued_and_can_be_taken_back() {
    let fake =
        Fake::start("openai-responses", vec![call("sleep 3"), say("done with the first"), say("second turn")], vec![]);
    let web = Web::start(json!({"api_base": fake.url}));
    web.trust();
    let sid = web.create();
    let seen = web.events(&sid, None);
    web.post(&format!("/api/sessions/{sid}/message"), json!({"text": "first"}));
    wait_until("the command to start", || kinds(&seen).iter().any(|k| k == "tool_start"));
    let (status, r) =
        web.post(&format!("/api/sessions/{sid}/message"), json!({"text": "later, please", "mode": "queue"}));
    assert_eq!((status, r), (200, json!({"result": "queued"})));
    let (status, r) = web.post(&format!("/api/sessions/{sid}/message"), json!({"text": "never mind", "mode": "queue"}));
    assert_eq!((status, r), (200, json!({"result": "queued"})));
    let (_, data) = web.get(&format!("/api/sessions/{sid}"));
    let waiting = data["state"]["queued_messages"].as_array().expect("waiting").clone();
    assert_eq!(waiting.len(), 2);
    let id = waiting[1]["id"].as_str().expect("id");
    let (status, r) = web.post(&format!("/api/sessions/{sid}/unqueue"), json!({"text": "never mind", "queue_id": id}));
    assert_eq!(status, 200, "{r}");
    assert_eq!(r["state"]["queued"], json!(["later, please"]));
    wait_until("both turns to end", || {
        let s = seen.lock().expect("lock");
        s.iter().filter(|e| e["type"] == "turn_end").count() == 2 && s.last().is_some_and(|e| e["type"] == "idle")
    });
    let users: Vec<String> = seen
        .lock()
        .expect("lock")
        .iter()
        .filter(|e| e["type"] == "user")
        .map(|e| e["text"].as_str().unwrap_or("").to_string())
        .collect();
    assert_eq!(users, ["first", "later, please"]);
    assert!(seen.lock().expect("lock").iter().any(|e| e["type"] == "unqueued" && e["text"] == "never mind"));
}

#[test]
fn a_running_command_is_stopped_and_the_session_goes_on() {
    let fake = Fake::start("openai-responses", vec![call("sleep 20"), say("after the stop")], vec![]);
    let web = Web::start(json!({"api_base": fake.url}));
    web.trust();
    let sid = web.create();
    let seen = web.events(&sid, None);
    web.post(&format!("/api/sessions/{sid}/message"), json!({"text": "wait"}));
    wait_until("the command to start", || kinds(&seen).iter().any(|k| k == "tool_start"));
    let started = Instant::now();
    assert_eq!(web.post(&format!("/api/sessions/{sid}/interrupt"), json!({})).0, 200);
    wait_until("the turn to stop", || idle(&seen));
    assert!(started.elapsed() < Duration::from_secs(15));
    let events = seen.lock().expect("lock").clone();
    let k: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap_or("")).collect();
    assert!(k.contains(&"stopping"));
    let end = events.iter().find(|e| e["type"] == "turn_end").expect("turn_end");
    assert_eq!(end["status"], "interrupted");
    assert_eq!(end["state"]["busy"], false); // the receipt says rewind is safe
    web.post(&format!("/api/sessions/{sid}/message"), json!({"text": "go on"}));
    wait_until("the second turn", || seen.lock().expect("lock").iter().filter(|e| e["type"] == "idle").count() == 2);
}

#[test]
fn rewind_takes_back_the_conversation_and_the_files() {
    let fake = Fake::start(
        "openai-responses",
        vec![call("printf one > a.txt"), say("wrote one"), call("printf two > a.txt"), say("wrote two")],
        vec![],
    );
    let web = Web::start(json!({"api_base": fake.url}));
    web.trust();
    let sid = web.create();
    let seen = web.events(&sid, None);
    for (n, text) in ["write one", "write two"].iter().enumerate() {
        web.post(&format!("/api/sessions/{sid}/message"), json!({"text": text}));
        wait_until("the turn to end", || {
            seen.lock().expect("lock").iter().filter(|e| e["type"] == "idle").count() == n + 1
        });
    }
    assert_eq!(std::fs::read_to_string(web.cwd.join("a.txt")).expect("a"), "two");
    let (status, preview) = web.get(&format!("/api/sessions/{sid}/rewind-preview?n=1"));
    assert_eq!(status, 200, "{preview}");
    assert!(preview["files"].as_array().expect("files").iter().any(|f| f["path"] == "a.txt"), "{preview}");
    let (status, done) = web.post(&format!("/api/sessions/{sid}/rewind"), json!({"n": 1, "what": "both"}));
    assert_eq!(status, 200, "{done}");
    assert_eq!(done["text"], "write two");
    assert_eq!(done["conversation"], true);
    assert_eq!(std::fs::read_to_string(web.cwd.join("a.txt")).expect("a"), "one");
    let users = done["history"].as_array().expect("history").iter().filter(|e| e["type"] == "user").count();
    assert_eq!(users, 1);
    // undo puts the files back as they were before the remaining message
    let (status, undone) = web.post(&format!("/api/sessions/{sid}/undo"), json!({}));
    assert_eq!(status, 200, "{undone}");
    assert!(!web.cwd.join("a.txt").exists());
}

#[test]
fn shell_commands_run_in_the_folder_and_are_shared_with_the_model() {
    let fake = Fake::start("openai-responses", vec![say("I saw it.")], vec![]);
    let web = Web::start(json!({"api_base": fake.url}));
    web.trust();
    let sid = web.create();
    let (status, ran) = web.post(&format!("/api/sessions/{sid}/shell"), json!({"command": "echo from the shell"}));
    assert_eq!(status, 200, "{ran}");
    assert_eq!(ran["rc"], 0);
    assert_eq!(ran["output"], "from the shell");
    let seen = web.events(&sid, None);
    web.post(&format!("/api/sessions/{sid}/message"), json!({"text": "did you see it?"}));
    wait_until("the turn to end", || idle(&seen));
    let body = serde_json::to_string(&fake.seen.lock().expect("seen").requests[0]).expect("json");
    assert!(body.contains("I ran this command myself:") && body.contains("from the shell"));
}

#[test]
fn sessions_are_titled_pinned_archived_found_and_deleted() {
    let fake = Fake::start("openai-responses", vec![say("about parsing"), say("about the release")], vec![]);
    let web = Web::start(json!({"api_base": fake.url}));
    web.trust();
    let (a, b) = (web.create(), web.create());
    for (sid, text) in [(&a, "parse the numbers"), (&b, "ship the release")] {
        let seen = web.events(sid, None);
        web.post(&format!("/api/sessions/{sid}/message"), json!({"text": text}));
        wait_until("the turn to end", || idle(&seen));
    }
    let (status, r) = web.post(&format!("/api/sessions/{a}/title"), json!({"title": "  Parsing   work "}));
    assert_eq!(status, 200);
    assert_eq!(r["state"]["title"], "Parsing work");
    assert_eq!(web.post(&format!("/api/sessions/{b}/flag"), json!({"name": "pinned", "on": true})).0, 200);
    let (_, state) = web.get(&format!("/api/state?{}", web.q()));
    assert_eq!(
        state["pinned"].as_array().expect("pinned").iter().map(|s| s["id"].clone()).collect::<Vec<_>>(),
        [json!(b)]
    );
    assert_eq!(state["sessions"][0]["id"], json!(b)); // pinned first in its project
    let (_, found) = web.get("/api/search?q=release");
    assert_eq!(found["hits"].as_array().expect("hits").iter().map(|h| h["id"].clone()).collect::<Vec<_>>(), [json!(b)]);
    let (_, found) = web.get("/api/search?q=parsing");
    assert_eq!(found["hits"][0]["id"], json!(a));
    assert_eq!(web.post(&format!("/api/sessions/{a}/flag"), json!({"name": "archived", "on": true})).0, 200);
    let (_, state) = web.get(&format!("/api/state?{}", web.q()));
    assert_eq!(state["sessions"].as_array().expect("sessions").len(), 1);
    let (_, archived) = web.get(&format!("/api/archived?path={}", enc(&web.cwd.to_string_lossy())));
    assert_eq!(archived["hits"][0]["id"], json!(a));
    assert_eq!(web.post(&format!("/api/sessions/{a}/delete"), json!({})).0, 200);
    assert!(web.home.join("trash").join(&a).is_dir());
    assert_eq!(web.get(&format!("/api/sessions/{a}")).0, 404);
    let (_, trash) = web.get("/api/workbench/trash");
    assert_eq!(trash["items"][0]["id"], json!(a));
    assert_eq!(web.post("/api/workbench/restore", json!({"id": a})).0, 200);
    assert_eq!(web.get(&format!("/api/sessions/{a}")).0, 200);
}

#[test]
fn settings_projects_files_and_commands() {
    let web = Web::start(json!({}));
    web.trust();
    std::fs::write(web.cwd.join("notes.md"), "n").expect("notes");
    std::fs::create_dir_all(web.cwd.join("src")).expect("src");
    std::fs::write(web.cwd.join("src").join("main.rs"), "fn main() {}").expect("main");
    let (_, files) = web.get(&format!("/api/files?{}&q=main", web.q()));
    assert_eq!(files["files"], json!(["src/main.rs"]));
    let (status, s) = web.post("/api/settings", json!({"key": "web_theme", "value": "light"}));
    assert_eq!(status, 200);
    assert_eq!(s["values"]["web_theme"], "light");
    assert_eq!(web.post("/api/settings", json!({"key": "web_theme", "value": "pink"})).0, 400);
    assert_eq!(web.post("/api/settings", json!({"key": "api_base", "value": "http://x"})).0, 400);
    let page = web.raw("GET", "/", None, &[], false);
    assert!(String::from_utf8_lossy(&page.body).contains("data-theme=\"light\""));
    let other = temp_root();
    let (status, p) = web.post("/api/projects", json!({"path": other.to_string_lossy()}));
    assert_eq!(status, 200, "{p}");
    let (_, state) = web.get(&format!("/api/state?{}", web.q()));
    assert!(
        state["projects"].as_array().expect("projects").iter().any(|p| p["path"] == json!(other.to_string_lossy()))
    );
    assert_eq!(web.post("/api/projects", json!({"path": other.to_string_lossy(), "remove": true})).0, 200);
    let (_, state) = web.get(&format!("/api/state?{}", web.q()));
    assert!(
        !state["projects"].as_array().expect("projects").iter().any(|p| p["path"] == json!(other.to_string_lossy()))
    );
    let (_, cmds) = web.get(&format!("/api/commands?{}", web.q()));
    let names: Vec<&str> =
        cmds["commands"].as_array().expect("commands").iter().filter_map(|c| c["name"].as_str()).collect();
    assert!(names.contains(&"init") && names.contains(&"review"));
    // the page's own state is kept, merged draft by draft, and read back by the bootstrap script
    assert_eq!(web.post("/api/workbench/state", json!({"changes": {"emptyhand.drafts": {"s1": "half a message"}, "theme": "dark"}, "client": "tab1", "seq": 1})).0, 200);
    assert_eq!(
        web.post(
            "/api/workbench/state",
            json!({"changes": {"emptyhand.drafts": {"s1": "older"}}, "client": "tab1", "seq": 1})
        )
        .0,
        200
    );
    let (_, st) = web.get("/api/workbench/state");
    assert_eq!(st["theme"], "dark");
    assert_eq!(
        serde_json::from_str::<Value>(st["emptyhand.drafts"].as_str().expect("drafts")).expect("json"),
        json!({"s1": "half a message"})
    );
    assert_eq!(web.post("/api/workbench/state", json!({"changes": {"stranger": "x"}})).0, 400);
}

#[test]
fn the_workbench_shows_git_changes_and_runs_a_terminal() {
    let web = Web::start(json!({}));
    web.trust();
    let git = |args: &[&str]| {
        let ok = Command::new("git").args(args).current_dir(&web.cwd).output().expect("git").status.success();
        assert!(ok, "git {args:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(web.cwd.join("a.txt"), "one\n").expect("a");
    git(&["add", "-A"]);
    git(&["-c", "user.name=Ada", "-c", "user.email=ada@example.com", "commit", "-qm", "first"]);
    std::fs::write(web.cwd.join("a.txt"), "two\n").expect("a");
    let sid = web.create();
    let (status, st) = web.get(&format!("/api/workbench/git?session={sid}"));
    assert_eq!(status, 200, "{st}");
    assert_eq!(st["branch"], "main");
    assert_eq!(st["files"][0]["path"], "a.txt");
    let (_, diff) = web.get(&format!("/api/workbench/git-diff?session={sid}&path=a.txt"));
    assert!(diff["patch"].as_str().expect("patch").contains("+two"));
    let (_, summary) = web.get(&format!("/api/workbench/git-summary?session={sid}"));
    assert_eq!(summary["changes"], 1);
    assert_eq!(summary["quick"]["action"], "commit");
    let (_, files) = web.get(&format!("/api/workbench/files?session={sid}"));
    assert!(files["items"].as_array().expect("items").iter().any(|f| f["name"] == "a.txt"));
    assert_eq!(web.get(&format!("/api/workbench/files?session={sid}&path=..")).0, 403);
    let (status, term) = web.post("/api/workbench/terminal", json!({"session": sid, "action": "start"}));
    assert_eq!(status, 200, "{term}");
    let id = term["id"].as_str().expect("id").to_string();
    assert_eq!(
        web.post(
            "/api/workbench/terminal",
            json!({"session": sid, "action": "input", "id": id, "text": "echo marker-$((40+2))\r"})
        )
        .0,
        200
    );
    let mut last = String::new();
    let end = Instant::now() + Duration::from_secs(30);
    while !last.contains("marker-42") && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(100));
        let (_, t) = web.get(&format!("/api/workbench/terminals?session={sid}&id={id}"));
        last = t["items"][0]["output"].as_str().unwrap_or("").to_string();
    }
    assert!(last.contains("marker-42"), "the terminal said: {last:?}");
    assert_eq!(web.post("/api/workbench/terminal", json!({"session": sid, "action": "close", "id": id})).0, 200);
}

#[test]
fn a_session_the_terminal_runs_is_followed_and_continued_here() {
    // The exit of Phase 8: a session started in the terminal continues in the page.
    let fake = Fake::start("openai-responses", vec![say("from the terminal"), say("from the page")], vec![]);
    let web = Web::start(json!({"api_base": fake.url}));
    web.trust();
    let out = Command::new(env!("CARGO_BIN_EXE_emptyhand"))
        .args(["-p", "start here", "--json"])
        .current_dir(&web.cwd)
        .env("EMPTYHAND_HOME", &web.home)
        .env_remove("OPENAI_API_KEY")
        .output()
        .expect("emptyhand -p");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let sid = std::fs::read_dir(web.home.join("sessions"))
        .expect("sessions")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .next()
        .expect("a session");
    // headless sessions are not the interface's list; resuming one interactively makes it so (as `emptyhand -c`)
    let path = web.home.join("sessions").join(&sid).join("session.json");
    let mut info: Value = serde_json::from_slice(&std::fs::read(&path).expect("session.json")).expect("json");
    info["interactive"] = json!(true);
    std::fs::write(&path, serde_json::to_vec(&info).expect("json")).expect("write");
    let (_, state) = web.get(&format!("/api/state?{}", web.q()));
    assert!(state["sessions"].as_array().expect("sessions").iter().any(|s| s["id"] == json!(sid)), "{state}");
    let (_, data) = web.get(&format!("/api/sessions/{sid}"));
    assert!(
        data["history"]
            .as_array()
            .expect("history")
            .iter()
            .any(|e| e["type"] == "assistant" && e["text"] == "from the terminal")
    );
    let seen = web.events(&sid, None);
    assert_eq!(web.post(&format!("/api/sessions/{sid}/message"), json!({"text": "and now here"})).0, 200);
    wait_until("the turn to end", || idle(&seen));
    let text: String = seen
        .lock()
        .expect("lock")
        .iter()
        .filter(|e| e["type"] == "text")
        .map(|e| e["delta"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(text, "from the page");
    let body = serde_json::to_string(&fake.seen.lock().expect("seen").requests[1]).expect("json");
    assert!(body.contains("start here") && body.contains("from the terminal") && body.contains("and now here"));
}
