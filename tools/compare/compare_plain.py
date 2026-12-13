#!/usr/bin/env python3
"""Compare what Freehand and Emptyhand sent to the same model, and what came back, on the plain tasks.

    python compare_plain.py RESULTS.tsv PROXY_LOG [PROXY_LOG...]

RESULTS.tsv is run_plain.sh's output (arm, model, check, verdict, why, seconds, exit, t_start, t_end, session). Each
proxy exchange is assigned to the run whose [t_start, t_end] holds it. Request bodies are normalised (temporary paths,
session ids, dates and times blanked) and compared request by request between the two arms of the same model and
check. Prints, per (model, check): both verdicts, the request counts, the first request that differs (and the first
JSON path where it differs), and whether the model's replies were identical.
"""
import json, re, sys
from collections import defaultdict

results, logs = sys.argv[1], sys.argv[2:]
runs = []
for line in open(results, encoding="utf-8"):
    f = line.rstrip("\n").split("\t")
    if len(f) < 9 or f[0] not in ("freehand", "emptyhand"):
        continue
    runs.append({"arm": f[0], "model": f[1], "check": f[2], "verdict": f[3], "why": f[4], "ex": []})
# Runs are sequential, so a model's chat requests, in the order the proxy saw them, split into runs wherever a request
# opens a new conversation (one user message, no assistant turn yet). Clocks are not used: WSL's and Windows' differ.
# Only chat requests count; anything else (a harness probing the server) is listed separately.
chats, other = defaultdict(list), defaultdict(int)
for path in logs:
    for line in open(path, encoding="utf-8"):
        e = json.loads(line)
        req = e.get("request") if isinstance(e.get("request"), dict) else {}
        model = req.get("model")
        if e.get("method") == "POST" and e.get("path", "").endswith("/chat/completions") and model:
            chats[model].append(e)
        elif model:
            other[(model, e.get("path"))] += 1
for model, ex in chats.items():
    ex.sort(key=lambda e: e["t"])
    segs = []
    for e in ex:
        msgs = e["request"].get("messages") or []
        opens = not any(m.get("role") in ("assistant", "tool") for m in msgs)
        if opens or not segs:
            segs.append([])
        segs[-1].append(e)
    mine = [r for r in runs if r["model"] == model]
    if len(segs) != len(mine):
        print(f"# {model}: {len(segs)} conversations in the log, {len(mine)} runs: pairing by order may be off")
    for r, seg in zip(mine, segs):
        r["ex"] = seg
for (model, path), n in sorted(other.items()):
    print(f"# not a chat request: {model} {path} x{n}")

NORM = [
    (re.compile(r"/tmp/plain\.[A-Za-z0-9]+"), "/TMP/RUN"),
    (re.compile(r"\b\d{8}-\d{6}-[0-9a-f]{6}\b"), "SESSION-ID"),
    (re.compile(r"\b\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}(:\d{2}(\.\d+)?)?([+-]\d{2}:?\d{2}|Z)?\b"), "DATETIME"),
    (re.compile(r"\b(Mon|Tue|Wed|Thu|Fri|Sat|Sun)\w* \w+ +\d+ [\d:]+ \w+ \d{4}\b"), "DATETIME"),
    (re.compile(r"\b\d+(\.\d+)?s elapsed\b|\belapsed [\d.:]+\w*"), "ELAPSED"),
    (re.compile(r"\$\d+\.\d+"), "$COST"),
    (re.compile(r"\b\d+(\.\d+)?k? tokens\b"), "N tokens"),
]


def drop_ids(v):
    """Tool-call ids are made up by the server per reply, so they can never match between two runs."""
    if isinstance(v, dict):
        return {k: ("ID" if k in ("id", "tool_call_id") else drop_ids(x)) for k, x in v.items()}
    if isinstance(v, list):
        return [drop_ids(x) for x in v]
    return v


def norm(v):
    s = json.dumps(drop_ids(v), sort_keys=False)
    for rx, rep in NORM:
        s = rx.sub(rep, s)
    return json.loads(s)


def first_diff(a, b, path=""):
    if type(a) is not type(b):
        return path or "/"
    if isinstance(a, dict):
        if list(a) != list(b):
            return f"{path} keys {list(a)} vs {list(b)}"
        for k in a:
            d = first_diff(a[k], b[k], f"{path}/{k}")
            if d:
                return d
        return None
    if isinstance(a, list):
        if len(a) != len(b):
            return f"{path} length {len(a)} vs {len(b)}"
        for i, (x, y) in enumerate(zip(a, b)):
            d = first_diff(x, y, f"{path}/{i}")
            if d:
                return d
        return None
    return None if a == b else (path or "/")


def said(raw):
    """What the model said in one streamed reply: its text and its tool calls (names and arguments), ids dropped."""
    text, calls = [], {}
    for line in raw.splitlines():
        if not line.startswith("data: ") or line.strip() == "data: [DONE]":
            continue
        try:
            d = json.loads(line[6:])
        except ValueError:
            continue
        for ch in d.get("choices") or []:
            delta = ch.get("delta") or ch.get("message") or {}
            if delta.get("content"):
                text.append(delta["content"])
            for tc in delta.get("tool_calls") or []:
                c = calls.setdefault(tc.get("index", 0), {"name": "", "arguments": ""})
                fn = tc.get("function") or {}
                c["name"] += fn.get("name") or ""
                c["arguments"] += fn.get("arguments") or ""
    return {"text": "".join(text), "calls": [calls[k] for k in sorted(calls)]}


pairs = defaultdict(dict)
for r in runs:
    pairs[(r["model"], r["check"])][r["arm"]] = r

print("model\tcheck\tfreehand\temptyhand\trequests F/E\tfirst request\tfirst differing request\treplies identical")
for (model, check), p in sorted(pairs.items()):
    f, e = p.get("freehand"), p.get("emptyhand")
    if not f or not e:
        continue
    rf = [norm(x["request"]) for x in f["ex"]]
    re_ = [norm(x["request"]) for x in e["ex"]]
    first = "same" if rf and re_ and first_diff(rf[0], re_[0]) is None else (
        f"differs at {first_diff(rf[0], re_[0])}" if rf and re_ else "missing")
    diverge = "none"
    for i, (a, b) in enumerate(zip(rf, re_)):
        d = first_diff(a, b)
        if d:
            diverge = f"#{i + 1} at {d}"
            break
    else:
        if len(rf) != len(re_):
            diverge = f"one arm made more requests ({len(rf)} vs {len(re_)})"
    same_replies = [said(x["response"]) for x in f["ex"]] == [said(x["response"]) for x in e["ex"]]
    print(f"{model}\t{check}\t{f['verdict']}\t{e['verdict']}\t{len(rf)}/{len(re_)}\t{first}\t{diverge}\t{same_replies}")
