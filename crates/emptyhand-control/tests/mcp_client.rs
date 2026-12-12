//! Upstream's MCP transport tests (test_mcp_closed_stdout, test_mcp_pagination, test_mcp_stdout_json,
//! test_mcp_sse_completion, the image part of test_mcp), against the same fake servers (Python scripts, run with the
//! system's Python; skipped where there is none).

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::Instant;

use emptyhand_api::{Obj, Value, json};
use emptyhand_control::mcp;

fn python() -> Option<String> {
    for p in ["python3", "python"] {
        if Command::new(p).arg("-c").arg("print(1)").output().is_ok_and(|o| o.status.success()) {
            return Some(p.to_string());
        }
    }
    None
}

fn obj(v: Value) -> Obj {
    v.as_object().cloned().unwrap_or_default()
}

#[test]
fn closed_stdout_without_exiting_is_an_error_and_later_receives_fail_at_once() {
    let Some(py) = python() else { return };
    let mut t =
        mcp::StdioProbe::start(&json!({"command": py, "args": ["-c", "import os,time; os.close(1); time.sleep(15)"]}))
            .expect("start");
    let e = t.receive(5.0).expect_err("closed");
    assert!(e.0.contains("closed") && e.0.contains("output"), "{e}");
    assert!(t.running());
    let started = Instant::now();
    let e = t.receive(5.0).expect_err("closed again");
    assert!(e.0.contains("closed") && e.0.contains("output"), "{e}");
    assert!(started.elapsed().as_secs_f64() < 1.0);
    t.kill();
    let e = t.receive(1.0).expect_err("stopped");
    assert!(e.0.contains("stopped"), "{e}");
}

#[test]
fn pagination_errors_instead_of_duplicates_or_silent_truncation() {
    let same = obj(json!({"tools": [{"name": "echo"}], "nextCursor": "same"}));
    let e = mcp::client_with_pages(vec![same; 50]).tools().expect_err("cursor");
    assert!(e.0.contains("cursor"), "{e}");
    let pages: Vec<Obj> =
        (0..50).map(|n| obj(json!({"tools": [{"name": format!("tool-{n}")}], "nextCursor": n.to_string()}))).collect();
    let e = mcp::client_with_pages(pages).tools().expect_err("pages");
    assert!(e.0.contains("page"), "{e}");
    let mut pages: Vec<Obj> =
        (0..49).map(|n| obj(json!({"tools": [{"name": format!("tool-{n}")}], "nextCursor": n.to_string()}))).collect();
    pages.push(obj(json!({"tools": [{"name": "last"}]})));
    assert_eq!(mcp::client_with_pages(pages).tools().expect("complete").len(), 50);
}

#[test]
fn json_diagnostics_on_stdout_do_not_break_a_later_reply() {
    let Some(py) = python() else { return };
    for diagnostic in ["null", "[]", "\"starting\"", "42", "true"] {
        let script = format!(
            "import json, sys\nprint({diagnostic:?}, flush=True)\nfor line in sys.stdin:\n    request = json.loads(line)\n    \
                              if 'id' in request:\n        print(json.dumps({{'jsonrpc':'2.0','id':request['id'],'result':{{'ok':True}}}}), flush=True)\n"
        );
        let mut c =
            mcp::Client::open("diagnostics", &json!({"command": py, "args": ["-c", script]}), 1.0).expect("open");
        assert_eq!(c.request("tools/list", None).expect("reply"), obj(json!({"ok": true})), "diagnostic {diagnostic}");
    }
}

const SSE_SERVER: &str = r#"
import json, sys, threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
failed = sys.argv[1] == "1"
release = threading.Event()
class H(BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def do_POST(self):
        m = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.send_response(200); self.send_header("Content-Type", "text/event-stream"); self.end_headers()
        reply = {"error": {"code": -32603, "message": "tool failed"}} if failed else {"result": {"ok": True}}
        for e in [{"jsonrpc": "2.0", "method": "notifications/progress"}, {"jsonrpc": "2.0", "id": 999, "result": {"wrong": True}},
                  {"jsonrpc": "2.0", "id": m["id"], **reply}]:
            self.wfile.write(f"data: {json.dumps(e)}\n\n".encode())
        self.wfile.flush()
        release.wait(3)
s = ThreadingHTTPServer(("127.0.0.1", 0), H)
print(s.server_port, flush=True)
s.serve_forever()
"#;

#[test]
fn http_returns_the_matching_reply_before_a_long_lived_stream_closes() {
    let Some(py) = python() else { return };
    for failed in [false, true] {
        let mut server = Command::new(&py)
            .args(["-c", SSE_SERVER, if failed { "1" } else { "0" }])
            .stdout(Stdio::piped())
            .spawn()
            .expect("server");
        let mut port = String::new();
        BufReader::new(server.stdout.take().expect("stdout")).read_line(&mut port).expect("port");
        let url = format!("http://127.0.0.1:{}/mcp", port.trim());
        let started = Instant::now();
        // the transport's timeout is 0.25 s and the server holds the stream for 3: the reply must come from the stream
        let mut c = mcp::Client::open_http_without_handshake("stream", &json!({"url": url}), 0.25);
        let r = c.request("tools/call", None);
        if failed {
            assert_eq!(r.expect_err("failed").0, "tool failed");
        } else {
            assert_eq!(r.expect("ok"), obj(json!({"ok": true})));
        }
        assert!(started.elapsed().as_secs_f64() < 2.5, "waited for the stream to close");
        let _ = server.kill();
        let _ = server.wait();
    }
}

#[test]
fn a_tool_s_image_is_saved_and_its_path_is_what_the_model_gets() {
    let dir = std::env::temp_dir().join(format!("eh-mcp-img-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";
    let text = mcp::result_text(
        &obj(json!({"content": [{"type": "text", "text": "a chart"},
        {"type": "image", "data": png, "mimeType": "image/png"}]})),
        Some(&dir),
    );
    assert_eq!(text, format!("a chart\n[image (image/png) saved to {}]", dir.join("image-2.png").display()));
    assert!(std::fs::read(dir.join("image-2.png")).expect("png").starts_with(b"\x89PNG"));
    assert_eq!(mcp::result_text(&obj(json!({"content": [], "structuredContent": {"n": 1}})), None), "{\n \"n\": 1\n}");
    let _ = std::fs::remove_dir_all(&dir);
}
