#!/usr/bin/env python3
"""A recording proxy for an OpenAI-compatible server: every request body and every response (streamed or not) is
forwarded unchanged and appended to a JSONL log, one line per exchange. Used to compare what two harnesses send to the
same model, and what comes back.

    python record_proxy.py LISTEN_HOST LISTEN_PORT UPSTREAM_BASE LOG

UPSTREAM_BASE is like http://127.0.0.1:11434 (no /v1). Stdlib only.
"""
import json, sys, threading, time, urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

HOST, PORT, UPSTREAM, LOG = sys.argv[1], int(sys.argv[2]), sys.argv[3].rstrip("/"), sys.argv[4]
lock = threading.Lock()


def record(entry):
    with lock, open(LOG, "a", encoding="utf-8") as f:
        f.write(json.dumps(entry) + "\n")


class Proxy(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *a):
        pass

    def forward(self, method):
        n = int(self.headers.get("Content-Length") or 0)
        body = self.rfile.read(n) if n else None
        headers = {k: v for k, v in self.headers.items() if k.lower() not in ("host", "content-length", "connection")}
        req = urllib.request.Request(UPSTREAM + self.path, data=body, headers=headers, method=method)
        t0 = time.time()
        chunks = []
        try:
            resp = urllib.request.urlopen(req, timeout=900)
            status, rheaders = resp.status, resp.getheaders()
        except urllib.error.HTTPError as e:
            resp, status, rheaders = e, e.code, e.headers.items()
        self.send_response(status)
        for k, v in rheaders:
            if k.lower() not in ("transfer-encoding", "content-length", "connection"):
                self.send_header(k, v)
        self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()
        while True:
            c = resp.read1(65536) if hasattr(resp, "read1") else resp.read(65536)
            if not c:
                break
            chunks.append(c)
            self.wfile.write(b"%x\r\n%s\r\n" % (len(c), c))
            self.wfile.flush()
        self.wfile.write(b"0\r\n\r\n")
        self.wfile.flush()
        try:
            req_json = json.loads(body) if body else None
        except ValueError:
            req_json = body.decode("utf-8", "replace") if body else None
        record({"t": t0, "seconds": round(time.time() - t0, 3), "method": method, "path": self.path, "status": status,
                "request": req_json, "response": b"".join(chunks).decode("utf-8", "replace")})

    def do_GET(self):
        self.forward("GET")

    def do_POST(self):
        self.forward("POST")


ThreadingHTTPServer((HOST, PORT), Proxy).serve_forever()
