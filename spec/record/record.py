#!/usr/bin/env python3
"""Record P2 fixtures: run every scenario in spec/scenarios against upstream Freehand's runtime and write what it sent.

Usage (POSIX Python, e.g. in WSL):  python3 record.py <freehand checkout> [scenario names...]

For each scenario: a fresh session directory laid out as container mode lays it out (upstream tests/fakes.py), the
fake server of spec/FAKE.md, then upstream's own Agent(root).run(). The fixture holds the normalised request bodies,
the run's status, exit code and summary, its journal kinds, chosen meta counters, the final transcript and the files
the run left in the work directory. Emptyhand's replay test (crates/emptyhand-core/tests/replay.rs) produces the same
record and must match it exactly.
"""
from __future__ import annotations

import importlib.util
import json
import os
import re
import shutil
import sys
import tempfile
import threading
import traceback
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
SPEC = HERE.parent
sys.path.insert(0, str(HERE))
import fake  # noqa: E402

UP = Path(sys.argv[1]).resolve()
RUNTIME = UP / "src" / "freehand" / "runtime"
PROMPT = UP / "src" / "freehand" / "prompt.md"
TEST_PRICING = {"input": 1e-5, "cached_input": 1e-6, "output": 5e-5}
DEFAULT_TASK = "Create hello.txt containing hello.\n"
META_KEYS = ("turn", "status", "finish_summary", "model_calls", "input_tokens", "cached_tokens", "cache_write_tokens",
             "output_tokens", "reasoning_tokens", "cost_usd", "last_context_tokens", "tool_calls", "bash_calls",
             "transcript_edits", "cost_known")


def normalise(value: Any, paths: list[tuple[str, str]]) -> Any:
    if isinstance(value, str):
        for raw, name in paths:
            value = value.replace(raw, name)
        value = re.sub(r"(<SESSION>|<WORK>|<TMP>)((?:\\[^\\\s\"'\]]+)+)",
                       lambda m: m.group(1) + m.group(2).replace("\\", "/"), value)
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


def load_runtime(n: int) -> Any:
    name = f"freehand_runtime_{n}"
    spec = importlib.util.spec_from_file_location(name, RUNTIME / "agent.py")
    mod = importlib.util.module_from_spec(spec)
    sys.modules[name] = mod
    spec.loader.exec_module(mod)
    return mod


def run(name: str, n: int) -> dict[str, Any]:
    sc = json.loads((SPEC / "scenarios" / f"{name}.json").read_text(encoding="utf-8"))
    tmp = Path(tempfile.mkdtemp(prefix="eh-rec-")).resolve()
    h, work, home = tmp / "session", tmp / "work", tmp / "home"
    for d in (h, work, home):
        d.mkdir(parents=True)
    for rel, content in (sc.get("files") or {}).items():
        (work / rel).parent.mkdir(parents=True, exist_ok=True)
        (work / rel).write_text(content, encoding="utf-8")
    repl = {"<SESSION>": str(h), "<WORK>": str(work)}
    srv = fake.Fake(sc["provider"], sc["script"], repl, ws_refuse=sc.get("ws_refuse"))
    old_env = dict(os.environ)
    try:
        shutil.copyfile(PROMPT, h / "prompt.md")
        (h / "task.md").write_text(sc.get("task", DEFAULT_TASK), encoding="utf-8")
        cfg = {"api_base": srv.url, "model": "fake", "workdir": str(work), "bash_timeout_s": 20,
               "api_key_env": None, "pricing_per_token": TEST_PRICING, "provider": sc["provider"]}
        cfg.update(fake.subst(sc.get("config") or {}, repl))
        (h / "config.json").write_text(json.dumps(cfg), encoding="utf-8")
        os.environ.update({"FREEHAND_SESSION": str(h), "FREEHAND_HOME": str(home)})
        os.environ.update(sc.get("env") or {})
        mod = load_runtime(n)
        agent = mod.Agent(h)
        agent.log_to_stderr = False
        if sc.get("steerable"):
            agent.steerable = True                 # an interface someone types into (the WebSocket mode)
        if sc.get("steer"):
            def steer_when_held() -> None:         # the person types while the response is held
                if srv.holding.wait(10):
                    agent.queue_message(sc["steer"])
            threading.Thread(target=steer_when_held, daemon=True).start()
        try:
            rc = agent.run()
        except BaseException:  # noqa: BLE001  (as runtime main(): a crash is exit 1 and a recorded error)
            raise RuntimeError(f"{name}: upstream crashed\n{traceback.format_exc()}") from None
        meta = json.loads((h / ".state" / "meta.json").read_text(encoding="utf-8"))
        transcript = json.loads((h / "transcript.json").read_text(encoding="utf-8"))["items"]
        journal = [json.loads(line)["kind"] for line in
                   (h / "log" / "journal.jsonl").read_text(encoding="utf-8").splitlines() if line.strip()]
        files = {p.relative_to(work).as_posix(): p.read_text(encoding="utf-8", errors="replace")
                 for p in sorted(work.rglob("*")) if p.is_file()}
        paths = [(str(h), "<SESSION>"), (str(work), "<WORK>"), (str(tmp), "<TMP>")]
        record = {
            "scenario": name,
            "requests": srv.requests,
            "paths": srv.paths,
            **({"steers": srv.steers} if sc.get("steerable") else {}),
            "auth_headers": ["authorization" in hd for hd in srv.headers],
            "exit": rc,
            "status": meta.get("status"),
            "summary": meta.get("finish_summary"),
            "journal": journal,
            "meta": {k: meta.get(k) for k in META_KEYS},
            "transcript": transcript,
            "files": files,
            "outputs": sorted(p.name for p in (h / "log" / "outputs").iterdir()),
        }
        return normalise(record, paths)
    finally:
        srv.close()
        os.environ.clear()
        os.environ.update(old_env)
        shutil.rmtree(tmp, ignore_errors=True)


def main() -> int:
    names = sys.argv[2:] or sorted(p.stem for p in (SPEC / "scenarios").glob("*.json"))
    out = SPEC / "fixtures"
    out.mkdir(exist_ok=True)
    failed = 0
    for n, name in enumerate(names):
        try:
            rec = run(name, n)
        except Exception as exc:  # noqa: BLE001
            print(f"FAIL {name}: {exc}", file=sys.stderr)
            failed += 1
            continue
        (out / f"{name}.json").write_text(json.dumps(rec, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")
        print(f"ok   {name}: {rec['status']} exit {rec['exit']}, {len(rec['requests'])} requests")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
