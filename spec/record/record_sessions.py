#!/usr/bin/env python3
"""Record P6 fixtures: real Freehand sessions, made and continued through upstream's own headless command line.

Usage (in WSL, with upstream installed in a venv: `pip install -e <checkout>`):
    python record_sessions.py [scenario names...]

A session scenario (spec/sessions/scenarios/<name>.json) names a P2 scenario as its base (provider, config, env, files,
task and the script of the first run) and adds `then`: the messages a person sends afterwards, each with the script
that answers it. For each one, in a scratch Freehand home:

1. `freehand -p <task> --json` (cli.run_print): upstream creates the session and runs the task.
2. The session directory is kept as it is now: `before`, the directory Emptyhand imports.
3. `freehand --resume <id> -p <message> --json` for each message.
4. What upstream then says about the session: its info, first words, timeline and Markdown export, and the requests
   and --json events of step 3.

Paths are written as <SESSION>, <WORK>, <TMP> and <HOME>, and the session id as <SID>, so the test can lay the
directory out anywhere. Emptyhand's test (crates/emptyhand-session/tests/import.rs) imports `before`, continues it
against the same script, and must send the same requests and say the same things about it.
"""
from __future__ import annotations

import base64
import contextlib
import io
import json
import os
import re
import shutil
import sys
import tempfile
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
SPEC = HERE.parent
sys.path.insert(0, str(HERE))
import fake  # noqa: E402

from freehand import cli, export, session  # noqa: E402

SESSION_PATH_CHARS = 160
SID_CHARS = 22                                        # 20261209-200108-abcdef
INFO_KEYS = ("id", "cwd", "project", "interactive", "title", "turns", "has_messages")


def normalise(value: Any, paths: list[tuple[str, str]]) -> Any:
    if isinstance(value, str):
        for raw, name in paths:
            value = value.replace(raw, name)
        value = re.sub(r"\(bash -lc\) as .*? in the workdir", "(bash -lc) as <USER> in the workdir", value)
        value = re.sub(r"\d+\.\d min elapsed", "<T> min elapsed", value)
        value = re.sub(r"\[exit (-?\d+), \d+\.\ds\]", r"[exit \1, <D>s]", value)
        value = re.sub(r"compaction-(\d{4})-[0-9a-f]{8}\.json", r"compaction-\1-<ID>.json", value)
        value = value.replace("`freehand login`", "`emptyhand login`")
        return value
    if isinstance(value, list):
        return [normalise(v, paths) for v in value]
    if isinstance(value, dict):
        return {k: ("<SID>" if k == "prompt_cache_key" else normalise(v, paths)) for k, v in value.items()}
    return value


def only_paths(text: str, paths: list[tuple[str, str]]) -> str:
    for raw, name in paths:
        text = text.replace(raw, name)
    return text


def snapshot(d: Path, paths: list[tuple[str, str]]) -> dict[str, Any]:
    """Every file of the directory: text with its paths and the session id named (nothing else changed: this is
    what is imported, and hashes of it are kept in the meta), anything else as base64."""
    out: dict[str, Any] = {}
    for p in sorted(d.rglob("*")):
        if not p.is_file() or p.name == "session.lock":
            continue
        raw = p.read_bytes()
        rel = p.relative_to(d).as_posix()
        try:
            out[rel] = only_paths(raw.decode("utf-8"), paths)
        except UnicodeDecodeError:
            out[rel] = {"base64": base64.b64encode(raw).decode()}
    return out


def headless(task: str, cwd: Path, overrides: dict[str, Any], resume: str | None = None) -> tuple[int, list[Any]]:
    out = io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(io.StringIO()):
        rc = cli.run_print(task, cwd, overrides, as_json=True, resume=resume)
    return rc, [json.loads(line) for line in out.getvalue().splitlines() if line.strip()]


def run(name: str) -> dict[str, Any]:
    sc = json.loads((SPEC / "sessions" / "scenarios" / f"{name}.json").read_text(encoding="utf-8"))
    base = json.loads((SPEC / "scenarios" / f"{sc['base']}.json").read_text(encoding="utf-8"))
    tmp = Path(tempfile.mkdtemp(prefix="eh-p6-")).resolve()
    # The session directory's path is SESSION_PATH_CHARS long (the home's name padded): the prompt names the
    # transcript's path, so context estimates count its length, and the test lays the session out at that length too.
    pad = SESSION_PATH_CHARS - len(f"{tmp}/home/sessions/") - SID_CHARS
    home, work = tmp / ("home" + "_" * pad), tmp / "work"
    home.mkdir()
    work.mkdir()
    for rel, content in (base.get("files") or {}).items():
        (work / rel).parent.mkdir(parents=True, exist_ok=True)
        (work / rel).write_text(content, encoding="utf-8")
    first = list(base["script"])
    script = first + [entry for step in sc["then"] for entry in step["script"]]
    # <SESSION> is not known until upstream makes the session: looked up when the fake answers (one session per home)
    class Repl(dict):
        def items(self):  # type: ignore[override]
            found = sorted((home / "sessions").glob("*")) if (home / "sessions").is_dir() else []
            return [("<WORK>", str(work)), ("<SESSION>", str(found[0]) if found else "<SESSION>")]

    repl = Repl()
    srv = fake.Fake(base["provider"], script, repl)
    old_env, old_cwd = dict(os.environ), os.getcwd()
    try:
        os.environ.update({"FREEHAND_HOME": str(home), "EH_FAKE_KEY": "sk-fake"})
        os.environ.update(base.get("env") or {})
        os.chdir(work)
        overrides = {"provider": base["provider"], "api_base": srv.url, "model": "fake", "api_key_env": "EH_FAKE_KEY",
                     **fake.subst(base.get("config") or {}, {"<WORK>": str(work)})}
        rc0, _ = headless(base.get("task", "Create hello.txt containing hello.\n").strip(), work, overrides)
        found = session.all_sessions() or [session.info(p) for p in session.sessions_dir().iterdir()]
        d = Path(found[0]["path"])
        sid = d.name
        assert len(str(d)) == SESSION_PATH_CHARS, (len(str(d)), str(d))
        paths = [(str(d), "<SESSION>"), (str(work), "<WORK>"), (str(home), "<HOME>"), (str(tmp), "<TMP>"), (sid, "<SID>")]
        before = snapshot(d, paths)
        work_before = snapshot(work, paths)
        n_first = len(srv.requests)
        steps = []
        for step in sc["then"]:
            k = len(srv.requests)
            rc, events = headless(step["message"], work, {}, resume=sid)
            steps.append({"exit": rc, "requests": srv.requests[k:], "events": events})
        info = session.info(d)
        record = {
            "session": name,
            "base": sc["base"],
            "provider": base["provider"],
            "first_exit": rc0,
            "first_requests": n_first,
            "before": before,
            "work_before": work_before,
            "steps": steps,
            "info": {k: info.get(k) for k in INFO_KEYS},
            "first_user_text": session.first_user_text(d),
            "timeline": [{k: v for k, v in e.items() if k != "ts"} for e in export.timeline(d)],
            "markdown": session.export_markdown(d),
            "after": snapshot(d, paths),
            "work_after": snapshot(work, paths),
        }
        snaps = {k: record.pop(k) for k in ("before", "work_before", "after", "work_after")}
        return {**normalise(record, paths), **snaps}
    finally:
        srv.close()
        os.chdir(old_cwd)
        os.environ.clear()
        os.environ.update(old_env)
        shutil.rmtree(tmp, ignore_errors=True)


def main() -> int:
    names = sys.argv[1:] or sorted(p.stem for p in (SPEC / "sessions" / "scenarios").glob("*.json"))
    out = SPEC / "sessions" / "fixtures"
    out.mkdir(parents=True, exist_ok=True)
    failed = 0
    for name in names:
        try:
            rec = run(name)
        except Exception as exc:  # noqa: BLE001
            import traceback
            print(f"FAIL {name}: {exc}\n{traceback.format_exc()}", file=sys.stderr)
            failed += 1
            continue
        (out / f"{name}.json").write_text(json.dumps(rec, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")
        print(f"ok   {name}: first exit {rec['first_exit']}, {rec['first_requests']} + "
              f"{[len(s['requests']) for s in rec['steps']]} requests, {len(rec['timeline'])} timeline entries")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
