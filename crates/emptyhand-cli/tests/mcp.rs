//! Upstream's test_mcp.py through the command line: servers added, listed and removed in config.json; tools listed and
//! called over stdin/stdout (both pages, the server's notification passed over, its own request declined, its
//! environment expanded) and over HTTP (JSON and event-stream answers, headers from the environment, the session id
//! and protocol version sent back); a server that does not start or dies says why; a session is told the servers;
//! the model reaches one with a command. The fake servers are upstream's own Python scripts (skipped without Python).

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use emptyhand_api::{Value, json};
use emptyhand_core::home::shown;

const STDIO_SERVER: &str = r#"
import json, os, sys

def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()

print("starting up", file=sys.stderr)
for line in sys.stdin:
    m = json.loads(line)
    method, params = m.get("method"), m.get("params") or {}
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": m["id"], "result": {"protocolVersion": params["protocolVersion"],
              "capabilities": {"tools": {}}, "serverInfo": {"name": "fake", "version": "1"}}})
    elif method == "tools/list":
        if not params.get("cursor"):
            send({"jsonrpc": "2.0", "id": m["id"], "result": {"nextCursor": "page-2", "tools": [
                {"name": "echo", "description": "Say it back.\nSecond line.", "inputSchema": {
                    "type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}}]}})
        else:
            send({"jsonrpc": "2.0", "id": m["id"], "result": {"tools": [
                {"name": "fail", "description": "Always fails."}]}})
    elif method == "tools/call":
        send({"jsonrpc": "2.0", "method": "notifications/message", "params": {"level": "info", "data": "working"}})
        send({"jsonrpc": "2.0", "id": "srv-1", "method": "roots/list"})          # the server asks something itself
        answer = json.loads(sys.stdin.readline())
        args = params.get("arguments") or {}
        if params["name"] == "echo":
            text = f"{args.get('text')} | roots: {answer['error']['code']} | token: {os.environ.get('FAKE_TOKEN')}"
            send({"jsonrpc": "2.0", "id": m["id"], "result": {"content": [{"type": "text", "text": text}]}})
        elif params["name"] == "fail":
            send({"jsonrpc": "2.0", "id": m["id"], "result": {"isError": True, "content": [
                {"type": "text", "text": "it broke"}]}})
        else:
            send({"jsonrpc": "2.0", "id": m["id"], "error": {
                "code": -32602, "message": "Unknown tool: " + params["name"]}})
"#;

const HTTP_SERVER: &str = r#"
import json, sys, threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
seen = []
class Handler(BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def answer(self, status, body=b"", kind="application/json", extra=None):
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        for k, v in (extra or {}).items():
            self.send_header(k, v)
        self.end_headers()
        self.wfile.write(body)
    def do_GET(self):
        self.answer(200, json.dumps(seen).encode())
    def do_POST(self):
        m = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        seen.append({"method": m.get("method"), "auth": self.headers.get("Authorization"),
                     "session": self.headers.get("Mcp-Session-Id"), "version": self.headers.get("MCP-Protocol-Version")})
        if self.headers.get("Authorization") != "Bearer tok-9":
            self.answer(401, b'{"error": "no"}')
        elif m["method"] == "initialize":
            self.answer(200, json.dumps({"jsonrpc": "2.0", "id": m["id"], "result": {
                "protocolVersion": "2025-03-26", "capabilities": {}}}).encode(), extra={"Mcp-Session-Id": "s-1"})
        elif "id" not in m:
            self.answer(202)
        elif m["method"] == "tools/list":
            self.answer(200, json.dumps({"jsonrpc": "2.0", "id": m["id"], "result": {"tools": [
                {"name": "search", "description": "Search the docs."}]}}).encode())
        else:
            events = [{"jsonrpc": "2.0", "method": "notifications/progress", "params": {"progress": 1}},
                      {"jsonrpc": "2.0", "id": m["id"], "result": {"content": [
                          {"type": "text", "text": "found: " + m["params"]["arguments"]["q"]}]}}]
            body = "".join(f"event: message\ndata: {json.dumps(e)}\n\n" for e in events).encode()
            self.answer(200, body, "text/event-stream")
httpd = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
print(httpd.server_address[1], flush=True)
httpd.serve_forever()
"#;

fn python() -> Option<String> {
    ["python3", "python"]
        .into_iter()
        .find(|p| Command::new(p).args(["-c", "print(1)"]).output().is_ok_and(|o| o.status.success()))
        .map(str::to_string)
}

struct Env {
    root: PathBuf,
    home: PathBuf,
}

impl Env {
    fn new() -> Self {
        let root = emptyhand_testkit::temp_root();
        let home = root.join("home");
        std::fs::create_dir_all(&home).expect("home");
        Self { root, home }
    }

    fn run(&self, args: &[&str], envs: &[(&str, &str)], stdin: Option<&str>) -> Output {
        let mut c = Command::new(env!("CARGO_BIN_EXE_emptyhand"));
        c.args(args)
            .env("EMPTYHAND_HOME", &self.home)
            .current_dir(&self.root)
            .env_remove("EMPTYHAND_SESSION")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in envs {
            c.env(k, v);
        }
        let mut child = c.spawn().expect("run");
        if let Some(s) = stdin {
            use std::io::Write;
            let _ = child.stdin.take().expect("stdin").write_all(s.as_bytes());
        } else {
            drop(child.stdin.take());
        }
        child.wait_with_output().expect("output")
    }

    fn settings(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.home.join("config.json")).unwrap_or_default()).unwrap_or(json!({}))
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).replace("\r\n", "\n")
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).replace("\r\n", "\n")
}

fn code(o: &Output) -> i32 {
    o.status.code().unwrap_or(-1)
}

fn add_stdio(e: &Env, py: &str) -> PathBuf {
    let script = e.root.join("fake_mcp.py");
    std::fs::write(&script, STDIO_SERVER).expect("script");
    let o = e.run(&["mcp", "add", "files", "--env", "FAKE_TOKEN=${MY_SECRET}", "--", py, &shown(&script)], &[], None);
    assert_eq!(code(&o), 0, "{}", err(&o));
    script
}

#[test]
fn a_server_is_added_listed_and_removed_in_config_json() {
    let Some(py) = python() else { return };
    let e = Env::new();
    let script = add_stdio(&e, &py);
    assert_eq!(
        e.settings()["mcp_servers"]["files"],
        json!({"command": py, "args": [shown(&script)], "env": {"FAKE_TOKEN": "${MY_SECRET}"}})
    );
    let o = e.run(&["mcp"], &[], None);
    assert!(code(&o) == 0 && out(&o).contains(&format!("files  {py} {}", shown(&script))), "{}", out(&o));
    assert_eq!(code(&e.run(&["mcp", "add", "both", "--url", "http://x", "--", "cmd"], &[], None)), 2);
    assert_eq!(code(&e.run(&["mcp", "add", "bad name", "--url", "http://x"], &[], None)), 2);
    assert_eq!(code(&e.run(&["mcp", "remove", "files"], &[], None)), 0);
    assert_eq!(e.settings()["mcp_servers"], json!({}));
    let o = e.run(&["mcp", "tools", "files"], &[], None);
    assert!(code(&o) == 2 && err(&o).contains("No MCP server is called 'files'"), "{}", err(&o));
}

#[test]
fn tools_are_listed_and_called_over_standard_input_and_output() {
    let Some(py) = python() else { return };
    let e = Env::new();
    add_stdio(&e, &py);
    let secret = [("MY_SECRET", "secret-1")];
    let o = e.run(&["mcp", "tools", "files"], &secret, None);
    assert_eq!((code(&o), out(&o)), (0, "echo  Say it back.\nfail  Always fails.\n".into()), "{}", err(&o));
    let o = e.run(&["mcp", "tools", "files", "echo"], &secret, None);
    assert!(
        code(&o) == 0 && out(&o).contains("Second line.") && out(&o).contains("\"required\": [\n  \"text\"\n ]"),
        "{}",
        out(&o)
    );
    let o = e.run(&["mcp", "tools", "files", "nope"], &secret, None);
    assert!(code(&o) == 1 && err(&o).contains("it has: echo, fail"), "{}", err(&o));
    let o = e.run(&["mcp", "call", "files", "echo", r#"{"text": "hi"}"#], &secret, None);
    assert_eq!((code(&o), out(&o)), (0, "hi | roots: -32601 | token: secret-1\n".into()), "{}", err(&o));
    let o = e.run(&["mcp", "call", "files", "echo", "-"], &secret, Some(r#"{"text": "from stdin"}"#));
    assert!(code(&o) == 0 && out(&o).contains("from stdin |"));
    let o = e.run(&["mcp", "call", "files", "fail"], &secret, None);
    assert_eq!((code(&o), out(&o)), (1, "it broke\n".into()));
    let o = e.run(&["mcp", "call", "files", "nope"], &secret, None);
    assert!(code(&o) == 1 && err(&o).contains("files: Unknown tool: nope"), "{}", err(&o));
    assert_eq!(code(&e.run(&["mcp", "call", "files", "echo", "[1]"], &secret, None)), 2);
    assert_eq!(code(&e.run(&["mcp", "call", "files", "echo", "{not json"], &secret, None)), 2);
}

#[test]
fn a_server_that_does_not_start_or_dies_says_why() {
    let Some(py) = python() else { return };
    let e = Env::new();
    let missing = shown(&e.root.join("no-such-command"));
    assert_eq!(code(&e.run(&["mcp", "add", "gone", "--", &missing], &[], None)), 0);
    let o = e.run(&["mcp", "tools", "gone"], &[], None);
    assert!(code(&o) == 1 && err(&o).contains("gone: could not start"), "{}", err(&o));
    let script = e.root.join("dies.py");
    std::fs::write(&script, "import sys\nprint('missing API key', file=sys.stderr)\nsys.exit(3)\n").expect("script");
    assert_eq!(code(&e.run(&["mcp", "add", "dies", "--", &py, &shown(&script)], &[], None)), 0);
    let o = e.run(&["mcp", "tools", "dies"], &[], None);
    assert!(
        code(&o) == 1 && err(&o).contains("dies: the server stopped") && err(&o).contains("missing API key"),
        "{}",
        err(&o)
    );
}

#[test]
fn tools_are_listed_and_called_over_http_with_json_and_event_stream_answers() {
    let Some(py) = python() else { return };
    let e = Env::new();
    let mut server = Command::new(&py).args(["-c", HTTP_SERVER]).stdout(Stdio::piped()).spawn().expect("server");
    let mut port = String::new();
    BufReader::new(server.stdout.take().expect("stdout")).read_line(&mut port).expect("port");
    let url = format!("http://127.0.0.1:{}/mcp", port.trim());
    assert_eq!(
        code(&e.run(
            &["mcp", "add", "docs", "--url", &url, "--header", "Authorization=Bearer ${DOCS_TOKEN}"],
            &[],
            None
        )),
        0
    );
    let o = e.run(&["mcp", "tools", "docs"], &[], None);
    assert!(code(&o) == 1 && err(&o).contains("docs: the server answered HTTP 401"), "{}", err(&o));
    let tok = [("DOCS_TOKEN", "tok-9")];
    let o = e.run(&["mcp", "tools", "docs"], &tok, None);
    assert_eq!((code(&o), out(&o)), (0, "search  Search the docs.\n".into()), "{}", err(&o));
    let o = e.run(&["mcp", "call", "docs", "search", r#"{"q": "sandbox"}"#], &tok, None);
    assert_eq!((code(&o), out(&o)), (0, "found: sandbox\n".into()), "{}", err(&o));
    // A guessed, non-JSON argument ends with where the tools and their arguments are.
    let o = e.run(&["mcp", "call", "docs", "deal", "status", "--latest=3"], &tok, None);
    assert!(code(&o) == 2 && err(&o).trim_end().ends_with("mcp tools docs [TOOL]"), "{}", err(&o));
    assert!(!e.settings().to_string().contains("tok-9"));
    let cancel = emptyhand_api::Cancel::default();
    let mut r = emptyhand_providers::http::get(
        &format!("http://127.0.0.1:{}/", port.trim()),
        &[],
        std::time::Duration::from_secs(5),
        &cancel,
    )
    .expect("seen");
    let seen: Value = serde_json::from_slice(&r.read_all().expect("body")).expect("json");
    let last = seen.as_array().and_then(|a| a.last()).cloned().expect("last");
    assert_eq!(
        (last["method"].as_str(), last["session"].as_str(), last["version"].as_str()),
        (Some("tools/call"), Some("s-1"), Some("2025-03-26"))
    );
    // One tool as JSON is that tool alone, not the whole list.
    let o = e.run(&["mcp", "tools", "docs", "search", "--json"], &tok, None);
    let one: Value = serde_json::from_str(&out(&o)).expect("one tool as JSON");
    assert_eq!((code(&o), one["name"].as_str()), (0, Some("search")), "{}", out(&o));
    // A tool name that does not exist: the nearest real ones, then the hint.
    let o = e.run(&["mcp", "call", "docs", "serch", "{}"], &tok, None);
    assert!(code(&o) == 1 && err(&o).contains("Nearest: search"), "{}", err(&o));
    assert!(err(&o).trim_end().ends_with("mcp tools docs [TOOL]"), "{}", err(&o));
    let _ = server.kill();
    let _ = server.wait();
}

#[test]
fn the_model_reaches_a_server_with_a_command() {
    let Some(py) = python() else { return };
    let e = Env::new();
    add_stdio(&e, &py);
    let work = e.root.join("work");
    std::fs::create_dir_all(&work).expect("work");
    let me = shown(Path::new(env!("CARGO_BIN_EXE_emptyhand")));
    let me = if me.contains(' ') { format!("'{me}'") } else { me };
    let command = format!(r#"{me} mcp call files echo '{{"text": "from the model"}}'"#);
    let fake = emptyhand_testkit::Fake::start(
        "openai-responses",
        vec![
            json!([{"call": {"name": "bash", "args": {"command": command, "description": "Call the tool"}}}]),
            json!([{"say": "Called it."}]),
        ],
        vec![],
    );
    let mut c = Command::new(env!("CARGO_BIN_EXE_emptyhand"));
    // MCP behind bash only: the opt-out from the hybrid default
    c.args(["--api-base", &fake.url, "--model", "fake", "--no-mcp-native", "-p", "use the echo tool"])
        .current_dir(&work)
        .env("EMPTYHAND_HOME", &e.home)
        .env("MY_SECRET", "secret-1")
        .env("OPENAI_API_KEY", "sk-test")
        .env_remove("EMPTYHAND_SESSION");
    let o = c.output().expect("run");
    assert_eq!(code(&o), 0, "{}", err(&o));
    let seen = fake.seen.lock().expect("seen");
    let first = seen.requests[0]["input"][0]["content"][0]["text"].as_str().unwrap_or("").to_string();
    // Each server's tools, one line each, so the model need not spend a turn listing them.
    assert!(
        first.contains("<mcp_servers>") && first.contains("\n- files:\n  - echo(text: string) Say it back."),
        "{first}"
    );
    // Long arguments go on standard input: a command line has an OS length limit (about 32 KB on Windows).
    assert!(first.contains("call <server> <tool> - < args.json"), "{first}");
    assert!(first.contains("List a server's tools before calling one"), "{first}");
    // own_command(): `emptyhand` when that name on PATH is this program (cargo puts the build folder on PATH on
    // Windows), else the program's path
    assert!(
        first.contains(&format!("`{me} mcp call <server> <tool> '<JSON arguments>'`"))
            || first.contains("`emptyhand mcp call <server> <tool> '<JSON arguments>'`"),
        "{first}"
    );
    let tools: Vec<&str> =
        seen.requests[0]["tools"].as_array().expect("tools").iter().filter_map(|t| t["name"].as_str()).collect();
    assert_eq!(tools, ["bash"], "no tool was added");
    let output = seen.requests[1]["input"]
        .as_array()
        .expect("input")
        .iter()
        .find(|i| i["type"] == "function_call_output")
        .and_then(|i| i["output"].as_str())
        .unwrap_or("")
        .to_string();
    assert!(output.starts_with("from the model | roots: -32601 | token: secret-1\n[exit 0"), "{output}");
}

#[test]
fn help_is_the_usage_not_a_server_name() {
    let e = Env::new();
    for sub in ["tools", "call", "add"] {
        let o = e.run(&["mcp", sub, "--help"], &[], None);
        assert!(code(&o) == 0 && out(&o).contains("mcp call NAME TOOL"), "{sub}: {}{}", out(&o), err(&o));
        assert!(!err(&o).contains("No MCP server"), "{sub}: {}", err(&o));
    }
}

#[test]
fn an_empty_401_passes_on_what_credential_the_server_wants() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let server = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().expect("accept");
        // Read the whole request (head, then the body its Content-Length names) before answering: answering early
        // and closing with unread bytes resets the connection on Windows.
        let mut got = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            let n = s.read(&mut buf).unwrap_or(0);
            got.extend_from_slice(&buf[..n]);
            if let Some(end) = got.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&got[..end]).to_ascii_lowercase();
                let len = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                if got.len() >= end + 4 + len {
                    break;
                }
            }
            if n == 0 {
                break;
            }
        }
        let _ = s.write_all(
            b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Bearer realm=\"example\", error=\"invalid_token\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        let _ = s.flush();
        let _ = s.shutdown(std::net::Shutdown::Write);
        let _ = s.read(&mut buf);
    });
    let e = Env::new();
    let url = format!("http://127.0.0.1:{port}/mcp");
    assert_eq!(code(&e.run(&["mcp", "add", "door", "--url", &url], &[], None)), 0);
    let o = e.run(&["mcp", "tools", "door", "--timeout", "5"], &[], None);
    assert!(code(&o) == 1 && err(&o).contains("HTTP 401: WWW-Authenticate: Bearer realm=\"example\""), "{}", err(&o));
    let _ = server.join();
}

#[test]
fn a_tools_only_session_offers_the_servers_tools_and_no_shell() {
    let Some(py) = python() else { return };
    let e = Env::new();
    add_stdio(&e, &py);
    let work = e.root.join("work");
    std::fs::create_dir_all(&work).expect("work");
    let fake = emptyhand_testkit::Fake::start(
        "openai-responses",
        vec![
            // The model calls the server's tool directly, then tries bash, which this session does not have.
            json!([{"call": {"name": "files__echo", "args": {"text": "direct"}}}]),
            json!([{"call": {"name": "bash", "args": {"command": "echo hi", "description": "try a shell"}}}]),
            json!([{"say": "Done."}]),
        ],
        vec![],
    );
    let mut c = Command::new(env!("CARGO_BIN_EXE_emptyhand"));
    c.args(["--api-base", &fake.url, "--model", "fake", "--tools-only", "-p", "use the echo tool"])
        .current_dir(&work)
        .env("EMPTYHAND_HOME", &e.home)
        .env("MY_SECRET", "secret-1")
        .env("OPENAI_API_KEY", "sk-test")
        .env_remove("EMPTYHAND_SESSION");
    let o = c.output().expect("run");
    assert_eq!(code(&o), 0, "{}", err(&o));
    let seen = fake.seen.lock().expect("seen");
    // The server's tools are the model's tools, with their schemas; bash is not offered.
    let tools = seen.requests[0]["tools"].as_array().expect("tools");
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    assert!(names.contains(&"files__echo") && !names.contains(&"bash"), "{names:?}");
    let echo = tools.iter().find(|t| t["name"] == "files__echo").expect("echo");
    assert!(echo["parameters"]["properties"].get("text").is_some(), "{echo}");
    // No note about reaching servers from bash, and a prompt that names no shell.
    let first = seen.requests[0]["input"][0]["content"][0]["text"].as_str().unwrap_or("").to_string();
    assert!(!first.contains("<mcp_servers>"), "{first}");
    let system = seen.requests[0]["instructions"].as_str().unwrap_or("");
    assert!(system.contains("There is no shell") && !system.contains("Tool: bash."), "{system}");
    let outputs: Vec<String> = seen
        .requests
        .iter()
        .flat_map(|r| r["input"].as_array().cloned().unwrap_or_default())
        .filter(|i| i["type"] == "function_call_output")
        .filter_map(|i| i["output"].as_str().map(str::to_string))
        .collect();
    assert!(outputs.iter().any(|o| o.starts_with("direct | roots: -32601 | token: secret-1")), "{outputs:?}");
    assert!(outputs.iter().any(|o| o.contains("unknown tool bash: this session has no shell")), "{outputs:?}");
}

#[test]
fn by_default_a_session_with_mcp_servers_offers_bash_and_their_tools_as_its_own() {
    let Some(py) = python() else { return };
    let e = Env::new();
    add_stdio(&e, &py);
    let work = e.root.join("work");
    std::fs::create_dir_all(&work).expect("work");
    let fake = emptyhand_testkit::Fake::start(
        "openai-responses",
        vec![
            // An MCP call made directly, held to its schema; then a shell command, which this session still has.
            json!([{"call": {"name": "files__echo", "args": {"text": "native"}}}]),
            json!([{"call": {"name": "bash", "args": {"command": "echo from-bash", "description": "a shell command"}}}]),
            json!([{"say": "Done."}]),
        ],
        vec![],
    );
    let mut c = Command::new(env!("CARGO_BIN_EXE_emptyhand"));
    // no flag: hybrid is the default once an MCP server is set up
    c.args(["--api-base", &fake.url, "--model", "fake", "-p", "use the echo tool"])
        .current_dir(&work)
        .env("EMPTYHAND_HOME", &e.home)
        .env("MY_SECRET", "secret-1")
        .env("OPENAI_API_KEY", "sk-test")
        .env_remove("EMPTYHAND_SESSION");
    let o = c.output().expect("run");
    assert_eq!(code(&o), 0, "{}", err(&o));
    let seen = fake.seen.lock().expect("seen");
    let names: Vec<&str> =
        seen.requests[0]["tools"].as_array().expect("tools").iter().filter_map(|t| t["name"].as_str()).collect();
    assert!(names.contains(&"bash") && names.contains(&"files__echo"), "{names:?}");
    // The tools are the model's own, so the first message names no servers to reach from bash.
    let first = seen.requests[0]["input"][0]["content"][0]["text"].as_str().unwrap_or("").to_string();
    assert!(!first.contains("<mcp_servers>"), "{first}");
    let outputs: Vec<String> = seen
        .requests
        .iter()
        .flat_map(|r| r["input"].as_array().cloned().unwrap_or_default())
        .filter(|i| i["type"] == "function_call_output")
        .filter_map(|i| i["output"].as_str().map(str::to_string))
        .collect();
    assert!(outputs.iter().any(|o| o.starts_with("native | roots: -32601 | token: secret-1")), "{outputs:?}");
    assert!(outputs.iter().any(|o| o.contains("from-bash")), "{outputs:?}");
}
