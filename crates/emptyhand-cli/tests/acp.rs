//! Upstream's test_acp.py: ACP through its real stdio entry point (`emptyhand acp`), with the offline fake model.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use emptyhand_api::{Value, json};
use emptyhand_core::home::shown;
use emptyhand_testkit::Fake;

struct Home {
    root: PathBuf,
    home: PathBuf,
    work: PathBuf,
}

impl Home {
    fn new() -> Self {
        let root = emptyhand_testkit::temp_root();
        let (home, work) = (root.join("home"), root.join("work"));
        std::fs::create_dir_all(&home).expect("home");
        std::fs::create_dir_all(&work).expect("work");
        Self { root, home, work }
    }

    fn configure(&self, url: &str) {
        std::fs::write(
            self.home.join("config.json"),
            json!({"api_base": url, "provider": "openai-responses",
            "api_key_env": "ACP_TEST_KEY", "model": "offline", "session_titles": "off"})
            .to_string(),
        )
        .expect("settings");
    }

    fn sessions(&self) -> PathBuf {
        self.home.join("sessions")
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

struct Peer {
    proc: Child,
    stdin: Option<ChildStdin>,
    inbox: Receiver<Value>,
    seen: Vec<Value>,
    n: i64,
}

impl Peer {
    fn new(h: &Home, with_key: bool) -> Self {
        let mut c = Command::new(env!("CARGO_BIN_EXE_emptyhand"));
        c.arg("acp")
            .env("EMPTYHAND_HOME", &h.home)
            .current_dir(&h.root)
            .env_remove("EMPTYHAND_SESSION")
            .env_remove("OPENAI_API_KEY")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if with_key {
            c.env("ACP_TEST_KEY", "offline-test");
        } else {
            c.env_remove("ACP_TEST_KEY");
        }
        let mut proc = c.spawn().expect("acp");
        let out = proc.stdout.take().expect("stdout");
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines() {
                let Ok(l) = line else { break };
                let _ = tx.send(serde_json::from_str::<Value>(&l).unwrap_or_else(|_| json!({"invalid_stdout": l})));
            }
            let _ = tx.send(json!({"eof": true}));
        });
        let stdin = proc.stdin.take();
        Self { proc, stdin, inbox: rx, seen: Vec::new(), n: 0 }
    }

    fn raw(&mut self, bytes: &[u8]) {
        let s = self.stdin.as_mut().expect("stdin");
        let _ = s.write_all(bytes);
        let _ = s.flush();
    }

    fn send(&mut self, method: &str, params: Value, notification: bool) -> i64 {
        self.n += 1;
        let mut msg = json!({"jsonrpc": "2.0", "method": method, "params": params});
        if !notification {
            msg["id"] = json!(self.n);
        }
        self.raw(format!("{msg}\n").as_bytes());
        self.n
    }

    fn until(&mut self, pred: impl Fn(&Value) -> bool, timeout: f64) -> Value {
        let deadline = Instant::now() + Duration::from_secs_f64(timeout);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let Ok(msg) = self.inbox.recv_timeout(left.max(Duration::from_millis(10))) else {
                let last: Vec<String> = self.seen.iter().rev().take(8).map(|m| m.to_string()).collect();
                panic!("ACP response did not arrive; the last messages, newest first:\n{}", last.join("\n"));
            };
            self.seen.push(msg.clone());
            assert!(msg.get("invalid_stdout").is_none(), "{msg}");
            assert!(msg.get("eof").is_none(), "the agent ended");
            if pred(&msg) {
                return msg;
            }
        }
    }

    fn response(&mut self, rid: i64) -> Value {
        self.until(|m| m.get("id") == Some(&json!(rid)), 30.0)
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let rid = self.send(method, params, false);
        let msg = self.response(rid);
        assert!(msg.get("error").is_none(), "{msg}");
        msg["result"].clone()
    }

    fn initialize(&mut self) -> Value {
        self.request("initialize", json!({"protocolVersion": 1, "clientCapabilities": {}}))
    }

    fn new_session(&mut self, cwd: &Path) -> String {
        self.request("session/new", json!({"cwd": shown(cwd), "mcpServers": []}))["sessionId"]
            .as_str()
            .expect("sid")
            .to_string()
    }

    fn prompt(&mut self, sid: &str, text: &str) -> i64 {
        self.send("session/prompt", json!({"sessionId": sid, "prompt": [{"type": "text", "text": text}]}), false)
    }

    fn updates(&self, kind: &str) -> Vec<Value> {
        self.seen
            .iter()
            .filter(|m| m.get("method") == Some(&json!("session/update")))
            .map(|m| m["params"]["update"].clone())
            .filter(|u| u["sessionUpdate"] == kind)
            .collect()
    }

    fn close(mut self) {
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(Some(st)) = self.proc.try_wait() {
                assert_eq!(st.code(), Some(0), "ACP exited badly");
                return;
            }
            if Instant::now() > deadline {
                let _ = self.proc.kill();
                panic!("ACP did not stop on EOF");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn bash(command: &str) -> Value {
    json!([{"call": {"name": "bash", "args": {"command": command, "description": "Run a command"}}}])
}

fn say(t: &str) -> Value {
    json!([{"say": t}])
}

#[test]
fn initialize_validation_and_stdout() {
    let h = Home::new();
    let mut peer = Peer::new(&h, true);
    let rid = peer.send("session/new", json!({"cwd": shown(&h.work), "mcpServers": []}), false);
    assert_eq!(peer.response(rid)["error"]["code"], -32600);
    let hello = peer.initialize();
    assert_eq!(hello["protocolVersion"], 1);
    assert_eq!(hello["agentCapabilities"]["loadSession"], true);
    assert_eq!(hello["agentCapabilities"]["mcpCapabilities"], json!({"http": true, "sse": false}));
    let rid = peer.send("not/a/method", json!({}), false);
    assert_eq!(peer.response(rid)["error"]["code"], -32601);
    for params in [json!({"cwd": ".", "mcpServers": []}), json!({"cwd": shown(&h.work), "mcpServers": [{}]})] {
        let rid = peer.send("session/new", params, false);
        assert_eq!(peer.response(rid)["error"]["code"], -32602);
    }
    let sid = peer.new_session(&h.work);
    let config: Value =
        serde_json::from_slice(&std::fs::read(h.sessions().join(&sid).join("config.json")).expect("config"))
            .expect("json");
    assert_eq!(config["project_instructions"], false);
    peer.close();
}

#[test]
fn prompt_bash_stream_and_reload() {
    let h = Home::new();
    let fake = Fake::start(
        "openai-responses",
        vec![bash("printf acp-demo > result.txt; printf running"), say("Done ✓"), say("Resumed")],
        vec![],
    );
    h.configure(&fake.url);
    let mut peer = Peer::new(&h, true);
    peer.initialize();
    let sid = peer.new_session(&h.work);
    let rid = peer.prompt(&sid, "write a file");
    assert_eq!(peer.response(rid)["result"], json!({"stopReason": "end_turn"}));
    assert_eq!(std::fs::read_to_string(h.work.join("result.txt")).expect("file"), "acp-demo");
    let said: String = peer
        .updates("agent_message_chunk")
        .iter()
        .map(|u| u["content"]["text"].as_str().unwrap_or("").to_string())
        .collect();
    assert!(said.contains("Done ✓"), "{said}");
    let (starts, ends) = (peer.updates("tool_call"), peer.updates("tool_call_update"));
    assert_eq!(starts[0]["kind"], "execute");
    assert_eq!(ends.last().expect("end")["toolCallId"], starts[0]["toolCallId"]);
    assert_eq!(ends.last().expect("end")["status"], "completed");
    peer.close();
    let mut resumed = Peer::new(&h, true);
    resumed.initialize();
    resumed.request("session/load", json!({"sessionId": sid, "cwd": shown(&h.work), "mcpServers": []}));
    assert!(!resumed.updates("user_message_chunk").is_empty() && !resumed.updates("tool_call").is_empty());
    assert_eq!(fake.seen.lock().expect("seen").requests.len(), 2);
    let rid = resumed.prompt(&sid, "continue");
    assert_eq!(resumed.response(rid)["result"]["stopReason"], "end_turn");
    assert_eq!(fake.seen.lock().expect("seen").requests.len(), 3);
    resumed.close();
}

#[test]
fn cancel_running_command_and_continue() {
    let h = Home::new();
    let fake = Fake::start(
        "openai-responses",
        vec![bash("printf started; sleep 20; touch should-not-exist"), say("Again")],
        vec![],
    );
    h.configure(&fake.url);
    let mut peer = Peer::new(&h, true);
    peer.initialize();
    let sid = peer.new_session(&h.work);
    let rid = peer.prompt(&sid, "wait");
    peer.until(|m| m["params"]["update"]["sessionUpdate"] == "tool_call", 30.0);
    peer.until(
        |m| {
            m["params"]["update"]["content"]
                .as_array()
                .is_some_and(|c| c.iter().any(|x| x["content"]["text"] == "started"))
        },
        30.0,
    );
    let busy_rid = peer.prompt(&sid, "must not steer");
    assert!(peer.response(busy_rid).get("error").is_some());
    peer.send("session/cancel", json!({"sessionId": sid}), true);
    assert_eq!(peer.response(rid)["result"], json!({"stopReason": "cancelled"}));
    std::thread::sleep(Duration::from_millis(300));
    assert!(!h.work.join("should-not-exist").exists());
    let rid = peer.prompt(&sid, "continue");
    assert_eq!(peer.response(rid)["result"]["stopReason"], "end_turn");
    peer.close();
}

#[test]
fn image_and_embedded_context_survive_reload() {
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";
    let h = Home::new();
    let fake = Fake::start("openai-responses", vec![say("Saw context")], vec![]);
    h.configure(&fake.url);
    let mut peer = Peer::new(&h, true);
    peer.initialize();
    let sid = peer.new_session(&h.work);
    let blocks = json!([{"type": "image", "mimeType": "image/png", "data": png},
                        {"type": "resource", "resource": {"uri": "file:///demo.py", "text": "print('demo')"}},
                        {"type": "resource_link", "uri": "file:///reference.md", "name": "reference"}]);
    peer.request("session/prompt", json!({"sessionId": sid, "prompt": blocks}));
    {
        let seen = fake.seen.lock().expect("seen");
        let parts = seen.requests[0]["input"][0]["content"].as_array().expect("parts").clone();
        assert!(parts.iter().any(|p| p["type"] == "input_image"));
        let text = parts[0]["text"].as_str().unwrap_or("");
        assert!(text.contains("print('demo')") && text.contains("file:///reference.md"), "{text}");
    }
    peer.close();
    let mut peer = Peer::new(&h, true);
    peer.initialize();
    peer.request("session/load", json!({"sessionId": sid, "cwd": shown(&h.work), "mcpServers": []}));
    assert!(peer.updates("user_message_chunk").iter().any(|u| u["content"]["data"] == png));
    peer.close();
}

#[test]
fn load_replays_a_history_longer_than_the_output_queue() {
    let h = Home::new();
    let mut peer = Peer::new(&h, true);
    peer.initialize();
    let sid = peer.new_session(&h.work);
    peer.close();
    let turns = 150; // 300 replayed messages, more than the 128 the output queue holds at once
    let journal = h.sessions().join(&sid).join("log");
    std::fs::create_dir_all(&journal).expect("log");
    let mut lines = String::new();
    for n in 0..turns {
        lines.push_str(&format!(
            "{}\n{}\n",
            json!({"kind": "user", "text": format!("question {n}")}),
            json!({"kind": "assistant", "text": format!("answer {n}")})
        ));
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(journal.join("journal.jsonl"))
        .expect("journal")
        .write_all(lines.as_bytes())
        .expect("write");
    let mut resumed = Peer::new(&h, true);
    resumed.initialize();
    assert_eq!(
        resumed.request("session/load", json!({"sessionId": sid, "cwd": shown(&h.work), "mcpServers": []})),
        json!({})
    );
    let asked: Vec<String> = resumed
        .updates("user_message_chunk")
        .iter()
        .map(|u| u["content"]["text"].as_str().unwrap_or("").to_string())
        .collect();
    let answered: Vec<String> = resumed
        .updates("agent_message_chunk")
        .iter()
        .map(|u| u["content"]["text"].as_str().unwrap_or("").to_string())
        .collect();
    assert_eq!(asked, (0..turns).map(|n| format!("question {n}")).collect::<Vec<_>>());
    assert_eq!(answered, (0..turns).map(|n| format!("answer {n}")).collect::<Vec<_>>());
    resumed.close();
}

#[test]
fn prompt_rejects_bad_content_and_load_rejects_traversal() {
    let h = Home::new();
    let mut peer = Peer::new(&h, false);
    peer.initialize();
    let sid = peer.new_session(&h.work);
    for blocks in [
        json!([]),
        json!([{"type": "audio", "data": "AA==", "mimeType": "audio/wav"}]),
        json!([{"type": "image", "data": "not base64", "mimeType": "image/png"}]),
        json!([{"type": "text", "text": 1}]),
        json!([{"type": "resource", "resource": {}}]),
    ] {
        let rid = peer.send("session/prompt", json!({"sessionId": sid, "prompt": blocks}), false);
        assert_eq!(peer.response(rid)["error"]["code"], -32602);
    }
    for bad in ["../elsewhere", "..", "/tmp", "not-found"] {
        let rid = peer.send("session/load", json!({"sessionId": bad, "cwd": shown(&h.work), "mcpServers": []}), false);
        assert_eq!(peer.response(rid)["error"]["code"], -32602, "{bad}");
    }
    let elsewhere = h.root.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("dir");
    let rid = peer.send("session/load", json!({"sessionId": sid, "cwd": shown(&elsewhere), "mcpServers": []}), false);
    assert_eq!(peer.response(rid)["error"]["code"], -32602);
    let rid = peer.prompt(&sid, "no credentials");
    assert_eq!(peer.response(rid)["error"]["code"], -32000);
    peer.close();
}

#[test]
fn eof_during_a_command_stops_it() {
    let h = Home::new();
    let fake = Fake::start("openai-responses", vec![bash("sleep 20; touch should-not-exist")], vec![]);
    h.configure(&fake.url);
    let mut peer = Peer::new(&h, true);
    peer.initialize();
    let sid = peer.new_session(&h.work);
    peer.prompt(&sid, "wait");
    peer.until(|m| m["params"]["update"]["sessionUpdate"] == "tool_call", 30.0);
    peer.close();
    assert!(!h.work.join("should-not-exist").exists());
}

#[test]
fn bad_json_notifications_and_large_frame() {
    let h = Home::new();
    let mut peer = Peer::new(&h, true);
    peer.raw(b"{bad json}\n[]\n");
    assert_eq!(peer.until(|m| m["error"]["code"] == -32700, 15.0)["id"], Value::Null);
    assert_eq!(peer.until(|m| m["error"]["code"] == -32600, 15.0)["id"], Value::Null);
    peer.initialize();
    peer.send("unknown/notification", json!({}), true);
    peer.send("session/cancel", json!({"sessionId": "not-found"}), true);
    let before = peer.seen.len();
    let rid = peer.send("unknown/request", json!({}), false);
    assert_eq!(peer.response(rid)["error"]["code"], -32601);
    assert_eq!(peer.seen.len(), before + 1);
    peer.raw(&vec![b' '; 16 * 1024 * 1024 + 1]);
    assert_eq!(peer.until(|m| m["error"]["code"] == -32600, 30.0)["id"], Value::Null);
    peer.close();
}

#[test]
fn cancel_while_waiting_for_model_response() {
    let h = Home::new();
    let (entered, release) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let calls = Arc::new(Mutex::new(0));
    let fake = {
        let (entered, release, calls) = (Arc::clone(&entered), Arc::clone(&release), Arc::clone(&calls));
        Fake::responding("openai-responses", move |_, _| {
            let n = {
                let mut c = calls.lock().expect("calls");
                *c += 1;
                *c
            };
            if n == 1 {
                entered.store(true, Ordering::SeqCst);
                let start = Instant::now();
                while !release.load(Ordering::SeqCst) && start.elapsed().as_secs() < 5 {
                    std::thread::sleep(Duration::from_millis(10));
                }
                return say("late");
            }
            say("continued")
        })
    };
    h.configure(&fake.url);
    let mut peer = Peer::new(&h, true);
    peer.initialize();
    let sid = peer.new_session(&h.work);
    let rid = peer.prompt(&sid, "wait for model");
    let start = Instant::now();
    while !entered.load(Ordering::SeqCst) && start.elapsed().as_secs() < 5 {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(entered.load(Ordering::SeqCst));
    peer.send("session/cancel", json!({"sessionId": sid}), true);
    assert_eq!(peer.response(rid)["result"]["stopReason"], "cancelled");
    release.store(true, Ordering::SeqCst);
    let rid = peer.prompt(&sid, "continue");
    assert_eq!(peer.response(rid)["result"]["stopReason"], "end_turn");
    peer.close();
}

#[test]
fn a_client_that_does_not_read_stdout_cannot_hold_the_agent_open() {
    let h = Home::new();
    let mut proc = Command::new(env!("CARGO_BIN_EXE_emptyhand"))
        .arg("acp")
        .env("EMPTYHAND_HOME", &h.home)
        .current_dir(&h.root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("acp");
    let payload = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"unknown\"}\n".repeat(2000);
    {
        let mut stdin = proc.stdin.take().expect("stdin");
        let _ = stdin.write_all(payload.as_bytes());
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Ok(Some(st)) = proc.try_wait() {
            assert_eq!(st.code(), Some(0));
            break;
        }
        assert!(Instant::now() < deadline, "the agent stayed open with an unread stdout");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Client-supplied MCP servers need the broker's Unix sockets (as upstream's do).
#[cfg(unix)]
mod session_mcp {
    use super::*;

    fn python() -> Option<String> {
        ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).args(["-c", "print(1)"]).output().is_ok_and(|o| o.status.success()))
            .map(str::to_string)
    }

    const STDIO_SERVER: &str = include_str!("support/fake_mcp.py");

    #[test]
    fn session_mcp_stdio_is_real_private_and_literal() {
        let Some(py) = python() else { return };
        let h = Home::new();
        let script = h.root.join("mcp.py");
        std::fs::write(&script, STDIO_SERVER).expect("script");
        let me = shown(Path::new(env!("CARGO_BIN_EXE_emptyhand")));
        let command = format!(r#"{me} mcp call host echo '{{"text": "from ACP"}}'"#);
        let fake = Fake::start("openai-responses", vec![bash(&command), say("Called host")], vec![]);
        h.configure(&fake.url);
        let mut peer = Peer::new(&h, true);
        peer.initialize();
        let sid = peer.request(
            "session/new",
            json!({"cwd": shown(&h.work), "mcpServers": [{"name": "host", "command": py,
            "args": [shown(&script)], "env": [{"name": "FAKE_TOKEN", "value": "${LOCAL_VALUE}"}]}]}),
        )["sessionId"]
            .as_str()
            .expect("sid")
            .to_string();
        let rid = peer.prompt(&sid, "use host");
        assert_eq!(peer.response(rid)["result"]["stopReason"], "end_turn");
        {
            let seen = fake.seen.lock().expect("seen");
            let output = seen.requests[1]["input"]
                .as_array()
                .expect("input")
                .iter()
                .find(|i| i["type"] == "function_call_output")
                .and_then(|i| i["output"].as_str())
                .unwrap_or("")
                .to_string();
            assert!(output.contains("from ACP | roots: -32601 | token: ${LOCAL_VALUE}"), "{output}");
            let initial = seen.requests[0]["input"][0]["content"][0]["text"].as_str().unwrap_or("").to_string();
            assert!(initial.contains("\n- host\n") && !initial.contains("FAKE_TOKEN"), "{initial}");
        }
        let dir = h.sessions().join(&sid);
        assert!(!std::fs::read_to_string(dir.join("config.json")).expect("config").contains("FAKE_TOKEN"));
        assert!(!std::fs::read_to_string(dir.join(".state/acp-mcp.json")).expect("marker").contains("FAKE_TOKEN"));
        peer.close();
        let o = Command::new(env!("CARGO_BIN_EXE_emptyhand"))
            .args(["mcp", "tools", "host"])
            .env("EMPTYHAND_HOME", &h.home)
            .env("EMPTYHAND_SESSION", &dir)
            .output()
            .expect("run");
        assert_eq!(o.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&o.stderr).contains("reconnect"));
    }

    #[test]
    fn load_refreshes_only_session_mcp_names() {
        let Some(py) = python() else { return };
        let h = Home::new();
        let fake = Fake::start("openai-responses", vec![say("First"), say("Second"), say("Third")], vec![]);
        h.configure(&fake.url);
        let before = std::fs::read(h.home.join("config.json")).expect("settings");
        let spec = |name: &str| json!({"name": name, "command": py, "args": ["-c", "pass"], "env": []});
        let mut peer = Peer::new(&h, true);
        peer.initialize();
        let sid = peer.request("session/new", json!({"cwd": shown(&h.work), "mcpServers": [spec("old")]}))["sessionId"]
            .as_str()
            .expect("sid")
            .to_string();
        let rid = peer.prompt(&sid, "one");
        peer.response(rid);
        peer.request("session/load", json!({"sessionId": sid, "cwd": shown(&h.work), "mcpServers": [spec("new")]}));
        let rid = peer.prompt(&sid, "two");
        peer.response(rid);
        let latest = |k: usize| -> String {
            let seen = fake.seen.lock().expect("seen");
            seen.requests[k]["input"]
                .as_array()
                .expect("input")
                .iter()
                .rfind(|i| i["role"] == "user")
                .and_then(|i| i["content"][0]["text"].as_str())
                .unwrap_or("")
                .to_string()
        };
        let l = latest(1);
        assert!(l.contains("\n- new\n") && !l.contains("\n- old\n") && l.ends_with("two"), "{l}");
        peer.request("session/load", json!({"sessionId": sid, "cwd": shown(&h.work), "mcpServers": []}));
        let rid = peer.prompt(&sid, "three");
        peer.response(rid);
        let l = latest(2);
        assert!(l.contains("No MCP servers.") && l.ends_with("three"), "{l}");
        assert_eq!(std::fs::read(h.home.join("config.json")).expect("settings"), before);
        peer.close();
    }
}
