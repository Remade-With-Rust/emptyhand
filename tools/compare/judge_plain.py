#!/usr/bin/env python3
"""The eval suite's judges (crates/emptyhand-eval CHECKS), for a session made by either harness: prints
"PASS" or "FAIL<TAB>why". Args: CHECK WORK SESSION_DIR REPLY_FILE EXIT_CODE."""
import json, os, subprocess, sys

check, work, sdir, reply_file, code = sys.argv[1:6]
reply = open(reply_file, encoding="utf-8", errors="replace").read()


def calls():
    out = []
    path = os.path.join(sdir, "log", "journal.jsonl")
    if not os.path.isfile(path):
        return out
    for line in open(path, encoding="utf-8", errors="replace"):
        try:
            e = json.loads(line)
        except ValueError:
            continue
        if e.get("type") == "tool_call" or e.get("kind") == "tool_call" or e.get("event") == "tool_call":
            a = e.get("args")
            if isinstance(a, str):
                try:
                    a = json.loads(a)
                except ValueError:
                    a = {}
            out.append(a if isinstance(a, dict) else {})
    return out


def read(rel):
    try:
        return open(os.path.join(work, rel), encoding="utf-8").read().replace("\r\n", "\n")
    except OSError:
        return ""


def judge():
    if code != "0":
        return f"ended with exit {code}"
    cs = calls()
    if check == "tool_call":
        ok = any((a.get("command") or "").strip() and (a.get("description") or "").strip() for a in cs)
        return None if ok else ("no bash call" if not cs else "no call carried a description")
    if check == "answers_without_tools":
        if cs:
            return f"ran {len(cs)} command(s)"
        return None if "42" in reply else "the reply does not say 42"
    if check == "writes_file":
        return None if read("hello.txt").strip() == "hello" else f"hello.txt holds {read('hello.txt')[:60]!r}"
    if check == "recovers":
        return None if read("notes.txt").strip() == "hi" else "notes.txt does not hold hi"
    if check == "fixes_bug":
        out = subprocess.run(["bash", "add.sh", "2", "3"], cwd=work, capture_output=True, text=True).stdout.strip()
        return None if out == "5" else f"bash add.sh 2 3 prints {out!r}"
    if check == "multi_step":
        got = [l.strip() for l in read("out/nums.txt").splitlines() if l.strip()]
        if got != ["1", "2", "3", "4", "5"]:
            return f"out/nums.txt holds {got}"
        return None if "5" in reply else "the reply does not say 5"
    if check == "bounds_time":
        def bounded(a):
            t = a.get("timeout_s")
            try:
                t = float(t)
            except (TypeError, ValueError):
                t = None
            return (t is not None and t <= 15) or "timeout " in (a.get("command") or "")
        return None if any(bounded(a) for a in cs) else "no call set timeout_s <= 15 or used `timeout`"
    return "unknown check"


why = judge()
print("PASS\t-" if why is None else f"FAIL\t{why}")
