#!/usr/bin/env python3
"""A small MCP server over stdio for harness checks: three tools on a notebook. Every call is appended to $NOTES_LOG as
one JSON line, so a judge can see exactly what the model called, with which arguments.

The notebook is kept in $NOTES_FILE when set (a JSON list), else in memory. Use the file: a harness that starts the
server afresh for each call (Emptyhand's bash mode, where no persistent server is available) would otherwise lose
every note between calls, and the count would always be 0."""
import json, os, sys

LOG = os.environ.get("NOTES_LOG")
TOOLS = [
    {"name": "add_note", "description": "Add a note to the notebook.",
     "inputSchema": {"type": "object", "properties": {"text": {"type": "string", "description": "The note's text."}},
                     "required": ["text"], "additionalProperties": False}},
    {"name": "list_notes", "description": "Every note in the notebook, oldest first.",
     "inputSchema": {"type": "object", "properties": {}}},
    {"name": "count_notes", "description": "How many notes the notebook holds.",
     "inputSchema": {"type": "object", "properties": {}}},
]
NOTES_FILE = os.environ.get("NOTES_FILE")


def load():
    if NOTES_FILE and os.path.isfile(NOTES_FILE):
        with open(NOTES_FILE, encoding="utf-8") as f:
            return json.load(f)
    return []


def save(notes):
    if NOTES_FILE:
        with open(NOTES_FILE, "w", encoding="utf-8") as f:
            json.dump(notes, f)


notes = load()


def send(m):
    sys.stdout.write(json.dumps(m) + "\n")
    sys.stdout.flush()


def ok(mid, text):
    send({"jsonrpc": "2.0", "id": mid, "result": {"content": [{"type": "text", "text": text}], "isError": False}})


for line in sys.stdin:
    try:
        m = json.loads(line)
    except ValueError:
        continue
    method, params, mid = m.get("method"), m.get("params") or {}, m.get("id")
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": mid, "result": {"protocolVersion": params.get("protocolVersion", "2025-03-26"),
              "capabilities": {"tools": {}}, "serverInfo": {"name": "notes", "version": "1"}}})
    elif method == "tools/list":
        send({"jsonrpc": "2.0", "id": mid, "result": {"tools": TOOLS}})
    elif method == "tools/call":
        name, args = params.get("name"), params.get("arguments") or {}
        if LOG:
            with open(LOG, "a", encoding="utf-8") as f:
                f.write(json.dumps({"tool": name, "args": args}) + "\n")
        if name == "add_note" and isinstance(args.get("text"), str) and args["text"].strip():
            notes = load() if NOTES_FILE else notes
            notes.append(args["text"])
            save(notes)
            ok(mid, f"added note {len(notes)}")
        elif name == "add_note":
            send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32602, "message": "add_note needs a non-empty text"}})
        elif name == "list_notes":
            ok(mid, json.dumps(load() if NOTES_FILE else notes))
        elif name == "count_notes":
            ok(mid, str(len(load() if NOTES_FILE else notes)))
        else:
            send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32602, "message": f"no tool {name}"}})
    elif mid is not None:
        send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "Method not found"}})
