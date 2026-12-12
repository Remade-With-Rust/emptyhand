"""The scripted fake model servers of spec/FAKE.md, for recording fixtures from upstream Freehand. Standard library only."""
from __future__ import annotations

import base64
import hashlib
import json
import queue
import struct
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any

POLL = 0.02


def subst(value: Any, repl: dict[str, str]) -> Any:
    if isinstance(value, str):
        for k, v in repl.items():
            value = value.replace(k, v)
        return value
    if isinstance(value, list):
        return [subst(v, repl) for v in value]
    if isinstance(value, dict):
        return {k: subst(v, repl) for k, v in value.items()}
    return value


def send_json(h: BaseHTTPRequestHandler, status: int, payload: Any, headers: dict[str, str] | None = None) -> None:
    data = json.dumps(payload).encode()
    h.send_response(status)
    h.send_header("Content-Type", "application/json")
    h.send_header("Content-Length", str(len(data)))
    for k, v in (headers or {}).items():
        h.send_header(k, str(v))
    h.end_headers()
    h.wfile.write(data)


def start_sse(h: BaseHTTPRequestHandler) -> None:
    h.send_response(200)
    h.send_header("Content-Type", "text/event-stream")
    h.send_header("Connection", "close")
    h.end_headers()


def sse(h: BaseHTTPRequestHandler, event: str | None, data: Any) -> None:
    text = data if isinstance(data, str) else json.dumps(data)
    head = f"event: {event}\n" if event else ""
    h.wfile.write(f"{head}data: {text}\n\n".encode())
    h.wfile.flush()


def responses_item(item: dict[str, Any], k: int, n: list[int]) -> dict[str, Any]:
    if "say" in item:
        return {"type": "message", "id": "msg1", "role": "assistant", "status": "completed",
                "content": [{"type": "output_text", "text": item["say"], "annotations": []}]}
    if "call" in item:
        c = item["call"]
        i = n[0]
        n[0] += 1
        args = c["raw_args"] if "raw_args" in c else json.dumps(c.get("args", {}))
        return {"type": "function_call", "id": f"fc_{k}_{i}", "call_id": f"call_{k}_{i}", "name": c["name"],
                "arguments": args}
    if "refusal" in item:
        return {"type": "message", "id": "msg1", "role": "assistant", "status": "completed",
                "content": [{"type": "refusal", "refusal": item["refusal"]}]}
    return item


GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"


def ws_frame(obj: Any) -> bytes:
    data = json.dumps(obj).encode()
    n = len(data)
    head = struct.pack("!BB", 0x81, n) if n < 126 else (struct.pack("!BBH", 0x81, 126, n) if n < 65536
                                                         else struct.pack("!BBQ", 0x81, 127, n))
    return head + data


def ws_read(rfile: Any) -> tuple[int, bytes]:
    b1, b2 = rfile.read(2)
    n = b2 & 0x7F
    if n == 126:
        n = struct.unpack("!H", rfile.read(2))[0]
    elif n == 127:
        n = struct.unpack("!Q", rfile.read(8))[0]
    mask = rfile.read(4) if b2 & 0x80 else b"\0\0\0\0"
    data = bytes(b ^ mask[i % 4] for i, b in enumerate(rfile.read(n)))
    return b1 & 0x0F, data


def responses_events(k: int, entry: Any, id_base: int | None = None) -> list[dict[str, Any]]:
    """The Responses stream events for a script entry, as the SSE route sends them (the WebSocket mode's frames)."""
    if isinstance(entry, list):
        entry = {"output": entry}
    kk = k if id_base is None else id_base
    n = [0]
    output = [responses_item(it, kk, n) for it in entry.get("output", [])]
    if entry.get("reasoning", True):
        output = [{"type": "reasoning", "id": f"rs{kk}", "summary": [], "encrypted_content": f"enc{kk}"}] + output
    usage = entry.get("usage") or {"input_tokens": 1000 + kk, "input_tokens_details": {"cached_tokens": 900},
                                   "output_tokens": 50, "output_tokens_details": {"reasoning_tokens": 20}}
    status = entry.get("status", "completed")
    resp: dict[str, Any] = {"id": f"resp{kk}", "status": status, "model": "fake", "output": output, "usage": usage}
    events: list[dict[str, Any]] = [{"type": "response.created",
                                     "response": {"id": resp["id"], "status": "in_progress", "output": []}}]
    for i, item in enumerate(output):
        events.append({"type": "response.output_item.added", "output_index": i, "item": {**item, "status": "in_progress"}})
        if item.get("type") == "message":
            for part in item.get("content", []):
                events.append({"type": "response.output_text.delta", "output_index": i, "delta": part.get("text", "")})
        events.append({"type": "response.output_item.done", "output_index": i, "item": item})
    final = "response.incomplete" if status == "incomplete" else "response.completed"
    events.append({"type": final, "response": {**resp, "output": []}})
    return events


class Fake:
    def __init__(self, provider: str, script: list[Any], repl: dict[str, str], ws_refuse: int | None = None) -> None:
        self.provider, self.script, self.repl = provider, script, repl
        self.ws_refuse = ws_refuse
        self.holding = threading.Event()             # a held response waits for a steer
        self.steers: list[dict[str, Any]] = []
        self.requests: list[dict[str, Any]] = []
        self.times: list[float] = []                 # perf_counter() at each POST (tools/race reads it)
        self.paths: list[str] = []
        self.headers: list[dict[str, str]] = []
        srv = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.0"

            def log_message(self, *a: Any) -> None:
                pass

            def do_GET(self) -> None:
                if srv.provider != "openai-responses" or "websocket" not in (self.headers.get("Upgrade") or "").lower():
                    send_json(self, 404, {"error": {"message": "not found"}})
                    return
                if srv.ws_refuse:
                    send_json(self, srv.ws_refuse, {"error": {"message": "no WebSocket mode here"}})
                    return
                srv.websocket(self)

            def do_POST(self) -> None:
                n = int(self.headers.get("Content-Length") or 0)
                body = json.loads(self.rfile.read(n))
                srv.times.append(time.perf_counter())
                srv.requests.append(body)
                srv.paths.append(self.path)
                srv.headers.append({k.lower(): v for k, v in self.headers.items()})
                k = len(srv.requests) - 1
                entry = subst(srv.script[k], srv.repl) if k < len(srv.script) else None
                if srv.provider == "openai-chat":
                    srv.chat(self, k, body, entry if entry is not None else {"content": "script exhausted"})
                elif srv.provider == "anthropic":
                    srv.anthropic(self, k, body, entry if entry is not None else [{"text": "script exhausted"}])
                else:
                    srv.responses(self, k, body, entry if entry is not None else [{"say": "script exhausted"}])

        self.httpd = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.httpd.server_address[1]}"
        threading.Thread(target=self.httpd.serve_forever, kwargs={"poll_interval": POLL}, daemon=True).start()

    def close(self) -> None:
        self.httpd.shutdown()
        self.httpd.server_close()

    # ---- Responses ------------------------------------------------------------------------------------------------- #
    def responses(self, h: BaseHTTPRequestHandler, k: int, body: dict[str, Any], entry: Any) -> None:
        if isinstance(entry, list):
            entry = {"output": entry}
        if "http_error" in entry:
            send_json(h, entry["http_error"], entry.get("body", {}), entry.get("headers"))
            return
        stream = bool(body.get("stream"))
        if "stream_error" in entry:
            err = entry["stream_error"]
            if not stream:
                send_json(h, 200, {"error": err})
                return
            start_sse(h)
            sse(h, "response.created", {"type": "response.created",
                                        "response": {"id": f"resp{k}", "status": "in_progress", "output": []}})
            sse(h, "response.failed", {"type": "response.failed",
                                       "response": {"id": f"resp{k}", "status": "failed", "error": err}})
            return
        n = [0]
        output = [responses_item(it, k, n) for it in entry.get("output", [])]
        if entry.get("reasoning", True):
            output = [{"type": "reasoning", "id": f"rs{k}", "summary": [], "encrypted_content": f"enc{k}"}] + output
        usage = entry.get("usage") or {"input_tokens": 1000 + k, "input_tokens_details": {"cached_tokens": 900},
                                       "output_tokens": 50, "output_tokens_details": {"reasoning_tokens": 20}}
        status = entry.get("status", "completed")
        resp: dict[str, Any] = {"id": f"resp{k}", "status": status, "model": "fake", "output": output, "usage": usage}
        if "incomplete_details" in entry:
            resp["incomplete_details"] = entry["incomplete_details"]
        if not stream:
            send_json(h, 200, resp)
            return
        start_sse(h)
        sse(h, "response.created", {"type": "response.created",
                                    "response": {"id": resp["id"], "status": "in_progress", "output": []}})
        if entry.get("cut"):
            return
        for i, item in enumerate(output):
            sse(h, "response.output_item.added", {"type": "response.output_item.added", "output_index": i,
                                                  "item": {**item, "status": "in_progress"}})
            if item.get("type") == "message":
                for part in item.get("content", []):
                    sse(h, "response.output_text.delta", {"type": "response.output_text.delta", "output_index": i,
                                                          "delta": part.get("text", "")})
            sse(h, "response.output_item.done", {"type": "response.output_item.done", "output_index": i,
                                                 "item": item})
        final = "response.incomplete" if status == "incomplete" else "response.completed"
        sse(h, final, {"type": final, "response": {**resp, "output": []}})

    # ---- Chat Completions ------------------------------------------------------------------------------------------ #
    def chat(self, h: BaseHTTPRequestHandler, k: int, body: dict[str, Any], entry: dict[str, Any]) -> None:
        if "http_error" in entry:
            send_json(h, entry["http_error"], entry.get("body", {}), entry.get("headers"))
            return
        usage = entry.get("usage") or {"prompt_tokens": 1000 + k, "completion_tokens": 30,
                                       "prompt_tokens_details": {"cached_tokens": 800},
                                       "completion_tokens_details": {"reasoning_tokens": 5}}
        calls = entry.get("tool_calls") or []
        raws = [c["raw_args"] if "raw_args" in c else json.dumps(c.get("args", {})) for c in calls]
        finish = entry.get("finish") or ("tool_calls" if calls else "stop")
        if not body.get("stream"):
            msg: dict[str, Any] = {"role": "assistant", "content": entry.get("content")}
            if calls:
                msg["tool_calls"] = [{"id": f"call_{k}_{n}", "type": "function",
                                      "function": {"name": c["name"], "arguments": raws[n]}}
                                     for n, c in enumerate(calls)]
            if entry.get("reasoning"):
                msg["reasoning_content"] = entry["reasoning"]
            if entry.get("refusal"):
                msg["refusal"] = entry["refusal"]
            send_json(h, 200, {"model": body.get("model"), "usage": usage,
                               "choices": [{"index": 0, "message": msg, "finish_reason": finish}]})
            return
        chunks: list[Any] = []
        if entry.get("reasoning"):
            chunks.append({"choices": [{"index": 0, "delta": {"reasoning_content": entry["reasoning"]}}]})
        if entry.get("refusal"):
            chunks.append({"choices": [{"index": 0, "delta": {"refusal": entry["refusal"]}}]})
        if entry.get("content"):
            chunks.append({"choices": [{"index": 0, "delta": {"role": "assistant", "content": entry["content"]}}]})
        for n, c in enumerate(calls):
            raw = raws[n]
            chunks.append({"choices": [{"index": 0, "delta": {"tool_calls": [
                {"index": n, "id": f"call_{k}_{n}", "type": "function",
                 "function": {"name": c["name"], "arguments": raw[:5]}}]}}]})
            chunks.append({"choices": [{"index": 0, "delta": {"tool_calls": [
                {"index": n, "function": {"arguments": raw[5:]}}]}}]})
        chunks.append({"choices": [{"index": 0, "delta": {}, "finish_reason": finish}]})
        chunks.append({"choices": [], "usage": usage, "model": body.get("model")})
        start_sse(h)
        if entry.get("cut"):
            sse(h, None, chunks[0])
            return
        for c in chunks:
            sse(h, None, c)
        sse(h, None, "[DONE]")

    # ---- Anthropic Messages ---------------------------------------------------------------------------------------- #
    def anthropic(self, h: BaseHTTPRequestHandler, k: int, body: dict[str, Any], entry: Any) -> None:
        if isinstance(entry, list):
            entry = {"blocks": entry}
        if "http_error" in entry:
            send_json(h, entry["http_error"], entry.get("body", {}), entry.get("headers"))
            return
        blocks, n = [], 0
        for b in entry.get("blocks", []):
            if "text" in b:
                blocks.append({"type": "text", "text": b["text"]})
            elif "thinking" in b:
                blocks.append({"type": "thinking", "thinking": b["thinking"], "signature": b.get("signature", f"sig{k}")})
            elif "redacted" in b:
                blocks.append({"type": "redacted_thinking", "data": b["redacted"]})
            elif "call" in b:
                c = b["call"]
                raw = c["raw_args"] if "raw_args" in c else json.dumps(c.get("args", {}))
                blocks.append({"type": "tool_use", "id": f"toolu_{k}_{n}", "name": c["name"], "raw": raw})
                n += 1
        stop = entry.get("stop") or ("tool_use" if n else "end_turn")
        usage = entry.get("usage") or {"input_tokens": 100 + k, "cache_creation_input_tokens": 50,
                                       "cache_read_input_tokens": 850}
        start_sse(h)
        sse(h, "message_start", {"type": "message_start", "message": {
            "id": f"msg_{k}", "type": "message", "role": "assistant", "model": body.get("model"), "content": [],
            "stop_reason": None, "stop_sequence": None, "usage": {**usage, "output_tokens": 1}}})
        cut = bool(entry.get("cut"))
        for i, b in enumerate(blocks):
            if b["type"] == "text":
                sse(h, "content_block_start", {"type": "content_block_start", "index": i,
                                               "content_block": {"type": "text", "text": ""}})
                sse(h, "content_block_delta", {"type": "content_block_delta", "index": i,
                                               "delta": {"type": "text_delta", "text": b["text"]}})
            elif b["type"] == "thinking":
                sse(h, "content_block_start", {"type": "content_block_start", "index": i,
                                               "content_block": {"type": "thinking", "thinking": "", "signature": ""}})
                sse(h, "content_block_delta", {"type": "content_block_delta", "index": i,
                                               "delta": {"type": "thinking_delta", "thinking": b["thinking"]}})
                if not cut:
                    sse(h, "content_block_delta", {"type": "content_block_delta", "index": i,
                                                   "delta": {"type": "signature_delta", "signature": b["signature"]}})
            elif b["type"] == "redacted_thinking":
                sse(h, "content_block_start", {"type": "content_block_start", "index": i, "content_block": b})
            else:
                sse(h, "content_block_start", {"type": "content_block_start", "index": i, "content_block": {
                    "type": "tool_use", "id": b["id"], "name": b["name"], "input": {}}})
                raw = b["raw"]
                for piece in (raw[: len(raw) // 2], raw[len(raw) // 2:]):
                    sse(h, "content_block_delta", {"type": "content_block_delta", "index": i,
                                                   "delta": {"type": "input_json_delta", "partial_json": piece}})
            sse(h, "content_block_stop", {"type": "content_block_stop", "index": i})
        if "stream_error" in entry:
            sse(h, "error", {"type": "error", "error": entry["stream_error"]})
            return
        if cut:
            return
        delta: dict[str, Any] = {"stop_reason": stop, "stop_sequence": None}
        if entry.get("stop_details"):
            delta["stop_details"] = entry["stop_details"]
        sse(h, "message_delta", {"type": "message_delta", "delta": delta, "usage": {"output_tokens": 40}})
        sse(h, "message_stop", {"type": "message_stop"})

    # ---- Responses over a WebSocket (mid-turn steering) ------------------------------------------------------------ #
    def websocket(self, h: BaseHTTPRequestHandler) -> None:
        """A script entry may hold its response: {"output": [...], "hold": true, "continue": entry or null}. Before
        its final event the response waits (up to 10 s) for a `response.steer`, accepts it, ends, and is continued in
        a new response with the "continue" entry (not continued when it is null, as the service does after a call)."""
        accept = base64.b64encode(hashlib.sha1((h.headers["Sec-WebSocket-Key"] + GUID).encode()).digest()).decode()
        h.wfile.write(("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
                       f"Sec-WebSocket-Accept: {accept}\r\n\r\n").encode())
        h.wfile.flush()
        inbox: queue.Queue = queue.Queue()

        def reader() -> None:
            try:
                while True:
                    op, data = ws_read(h.rfile)
                    if op == 8:
                        break
                    if op == 1:
                        inbox.put(json.loads(data))
            except Exception:  # noqa: BLE001
                pass
            inbox.put(None)
        threading.Thread(target=reader, daemon=True).start()

        def send(ev: Any) -> None:
            h.wfile.write(ws_frame(ev))
            h.wfile.flush()
        while True:
            msg = inbox.get()
            if msg is None or msg.get("type") != "response.create":
                return
            self.requests.append(msg)
            self.paths.append("ws:" + h.path)
            self.headers.append({k.lower(): v for k, v in h.headers.items()})
            k = len(self.requests) - 1
            entry = subst(self.script[k], self.repl) if k < len(self.script) else [{"say": "script exhausted"}]
            spec = entry if isinstance(entry, dict) and "output" in entry else {"output": entry}
            events = responses_events(k, spec)
            for ev in events[:-1]:
                send(ev)
            if not spec.get("hold"):
                send(events[-1])
                continue
            self.holding.set()
            try:
                steer = inbox.get(timeout=10)
            except queue.Empty:
                steer = None
            if steer and steer.get("type") == "response.steer":
                self.steers.append(steer)
                send({"type": "response.steer.accepted",
                      "steer": {"id": "steer1", "previous_response_id": steer.get("previous_response_id")}})
            send(events[-1])
            if steer and spec.get("continue") is not None:
                for ev in responses_events(k, spec["continue"], id_base=1000 + k):
                    send(ev)
