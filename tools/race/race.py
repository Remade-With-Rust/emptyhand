#!/usr/bin/env python3
"""Race Emptyhand's runtime against upstream Freehand's over the P2 scenario corpus.

Usage (Linux, e.g. WSL):
    python3 tools/race/race.py --up <freehand checkout> --ours <emptyhand-runtime> [--rounds N] [--null ours|up]
                               [--core C] [--json out.json] [scenario ...]

Both arms are whole processes, as a benchmark container runs them (upstream: `python3 runtime/agent.py`; ours: the
`emptyhand-runtime` binary), each on a fresh session directory laid out as spec/record/record.py lays it out, each
answered by the SAME fake model server (spec/record/fake.py, in this process), so the server's cost is identical.

Method, printed with the results:
  - each arm process (and the bash it starts) pinned to one core; this process and the fake to another
  - arms alternate the leading position every round (A B, B A, ...), N rounds per scenario
  - wall from a monotonic clock around spawn..exit; first-request latency from the fake's own clock;
    CPU (user+sys) and peak RSS from wait4's rusage, which folds in the children the arm waited for
  - work parity: a run counts only when its request count, exit code and status equal upstream's recorded
    fixture (spec/fixtures); anything else is reported and dropped, never averaged in
  - --null runs one arm against itself: that spread is the resolution of everything else
"""
from __future__ import annotations

import argparse
import json
import math
import os
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
SPEC = ROOT / "spec"
sys.path.insert(0, str(SPEC / "record"))
import fake  # noqa: E402

TEST_PRICING = {"input": 1e-5, "cached_input": 1e-6, "output": 5e-5}
DEFAULT_TASK = "Create hello.txt containing hello.\n"


def in_process_only(sc: dict[str, Any]) -> str | None:
    """Scenarios a separate process cannot reproduce: they need a person typing into the running agent."""
    if sc.get("steer") or sc.get("steerable"):
        return "steers (needs the in-process queue)"
    return None


class Arm:
    def __init__(self, name: str, kind: str, cmd: list[str]) -> None:
        self.name, self.kind, self.cmd = name, kind, cmd

    def env(self, h: Path, home: Path) -> dict[str, str]:
        if self.kind == "up":
            return {"FREEHAND_SESSION": str(h), "FREEHAND_HOME": str(home)}
        return {"EMPTYHAND_SESSION": str(h), "EMPTYHAND_HOME": str(home)}


def one_run(arm: Arm, name: str, sc: dict[str, Any], prompt: Path, core: int) -> dict[str, Any]:
    tmp = Path(tempfile.mkdtemp(prefix="eh-race-")).resolve()
    h, work, home = tmp / "session", tmp / "work", tmp / "home"
    for d in (h, work, home):
        d.mkdir(parents=True)
    for rel, content in (sc.get("files") or {}).items():
        (work / rel).parent.mkdir(parents=True, exist_ok=True)
        (work / rel).write_text(content, encoding="utf-8")
    repl = {"<SESSION>": str(h), "<WORK>": str(work)}
    srv = fake.Fake(sc["provider"], sc["script"], repl, ws_refuse=sc.get("ws_refuse"))
    try:
        shutil.copyfile(prompt, h / "prompt.md")
        (h / "task.md").write_text(sc.get("task", DEFAULT_TASK), encoding="utf-8")
        cfg = {"api_base": srv.url, "model": "fake", "workdir": str(work), "bash_timeout_s": 20,
               "api_key_env": None, "pricing_per_token": TEST_PRICING, "provider": sc["provider"]}
        cfg.update(fake.subst(sc.get("config") or {}, repl))
        (h / "config.json").write_text(json.dumps(cfg), encoding="utf-8")
        env = {k: v for k, v in os.environ.items()
               if not k.startswith(("FREEHAND_", "EMPTYHAND_", "OPENAI", "ANTHROPIC"))}
        env.update(arm.env(h, home))
        env.update(sc.get("env") or {})
        t0 = time.perf_counter()
        p = subprocess.Popen(arm.cmd, env=env, cwd=str(h), stdin=subprocess.DEVNULL,
                             stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
                             preexec_fn=lambda: os.sched_setaffinity(0, {core}))
        _, status, ru = os.wait4(p.pid, 0)
        wall = time.perf_counter() - t0
        p.returncode = os.waitstatus_to_exitcode(status)
        err = p.stderr.read().decode(errors="replace") if p.stderr else ""
        meta_path = h / ".state" / "meta.json"
        meta = json.loads(meta_path.read_text(encoding="utf-8")) if meta_path.exists() else {}
        return {"wall": wall, "first": (srv.times[0] - t0) if srv.times else math.nan,
                "cpu": ru.ru_utime + ru.ru_stime, "rss_kb": ru.ru_maxrss, "requests": len(srv.requests),
                "exit": p.returncode, "status": meta.get("status"), "stderr": err[-400:]}
    finally:
        srv.close()
        shutil.rmtree(tmp, ignore_errors=True)


def parity(run: dict[str, Any], fx: dict[str, Any]) -> str | None:
    want = (len(fx["requests"]), fx["exit"], fx["status"])
    got = (run["requests"], run["exit"], run["status"])
    return None if want == got else f"requests/exit/status {got} != fixture {want}"


def z(wins: int, n: int) -> float:
    return (wins - n / 2) / (0.5 * math.sqrt(n)) if n else math.nan


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--up", required=True, help="upstream Freehand checkout (pinned commit)")
    ap.add_argument("--ours", required=True, help="emptyhand-runtime binary")
    ap.add_argument("--python", default=sys.executable, help="python for upstream's runtime")
    ap.add_argument("--rounds", type=int, default=10)
    ap.add_argument("--null", choices=["ours", "up"], help="race this arm against itself")
    ap.add_argument("--core", type=int, default=2, help="core the arms run on; the fake runs on core+1")
    ap.add_argument("--json", help="write every sample here")
    ap.add_argument("names", nargs="*")
    a = ap.parse_args()

    up_dir = Path(a.up).resolve()
    prompt = up_dir / "src" / "freehand" / "prompt.md"
    up = Arm("freehand", "up", [a.python, str(up_dir / "src" / "freehand" / "runtime" / "agent.py")])
    ours = Arm("emptyhand", "ours", [str(Path(a.ours).resolve())])
    if a.null == "ours":
        arms = (ours, Arm("emptyhand'", "ours", ours.cmd))
    elif a.null == "up":
        arms = (up, Arm("freehand'", "up", up.cmd))
    else:
        arms = (up, ours)
    os.sched_setaffinity(0, {a.core + 1})

    names = a.names or sorted(p.stem for p in (SPEC / "scenarios").glob("*.json"))
    samples: dict[str, Any] = {}
    skipped: dict[str, str] = {}
    for name in names:
        sc = json.loads((SPEC / "scenarios" / f"{name}.json").read_text(encoding="utf-8"))
        fx = json.loads((SPEC / "fixtures" / f"{name}.json").read_text(encoding="utf-8"))
        why = in_process_only(sc)
        if why:
            skipped[name] = why
            continue
        runs: dict[str, list[dict[str, Any]]] = {arms[0].name: [], arms[1].name: []}
        bad = None
        for r in range(a.rounds):
            order = arms if r % 2 == 0 else arms[::-1]
            for arm in order:
                run = one_run(arm, name, sc, prompt, a.core)
                miss = parity(run, fx)
                if miss:
                    bad = f"{arm.name}: {miss}; stderr: {run['stderr'].strip()[-200:]}"
                    break
                runs[arm.name].append(run)
            if bad:
                break
        if bad:
            skipped[name] = bad
            print(f"SKIP {name}: {bad}", flush=True)
            continue
        samples[name] = runs
        A, B = (runs[arms[0].name], runs[arms[1].name])
        ma, mb = statistics.median(x["wall"] for x in A), statistics.median(x["wall"] for x in B)
        wins = sum(1 for x, y in zip(A, B) if y["wall"] < x["wall"])
        print(f"{name:34s} {arms[0].name} {ma*1000:8.1f} ms  {arms[1].name} {mb*1000:8.1f} ms  "
              f"x{ma/mb:5.2f}  {arms[1].name} faster {wins}/{len(A)}", flush=True)

    report(arms, samples, skipped, a)
    if a.json:
        Path(a.json).write_text(json.dumps({"arms": [x.name for x in arms], "samples": samples,
                                            "skipped": skipped}, indent=1))
    return 0


def report(arms: tuple[Arm, Arm], samples: dict[str, Any], skipped: dict[str, str], a: Any) -> None:
    na, nb = arms[0].name, arms[1].name
    print()
    print(f"method: whole processes, each arm pinned to core {a.core} (fake + harness on core {a.core + 1}); "
          f"leading arm alternates every round; {a.rounds} rounds per scenario; wall = perf_counter around "
          f"spawn..exit (resolution {time.get_clock_info('perf_counter').resolution:g} s); CPU and peak RSS from "
          f"wait4 rusage; a run counts only if requests, exit and status equal upstream's fixture")
    print(f"scenarios raced {len(samples)}, skipped {len(skipped)}")
    for k, v in skipped.items():
        print(f"  skipped {k}: {v}")
    if not samples:
        return
    ratios, cpu_ratios, first_ratios, rss_a, rss_b = [], [], [], [], []
    wins = n = 0
    tot_a = tot_b = 0.0
    for runs in samples.values():
        A, B = runs[na], runs[nb]
        ma, mb = statistics.median(x["wall"] for x in A), statistics.median(x["wall"] for x in B)
        ratios.append(ma / mb)
        tot_a += ma
        tot_b += mb
        ca, cb = statistics.median(x["cpu"] for x in A), statistics.median(x["cpu"] for x in B)
        if ca > 0 and cb > 0:
            cpu_ratios.append(ca / cb)
        fa, fb = statistics.median(x["first"] for x in A), statistics.median(x["first"] for x in B)
        if fa > 0 and fb > 0:
            first_ratios.append(fa / fb)
        rss_a.append(max(x["rss_kb"] for x in A))
        rss_b.append(max(x["rss_kb"] for x in B))
        for x, y in zip(A, B):
            n += 1
            wins += y["wall"] < x["wall"]

    def gm(v: list[float]) -> float:
        return math.exp(sum(math.log(x) for x in v) / len(v)) if v else math.nan

    print(f"wall:  geomean {na}/{nb} = {gm(ratios):.3f}x  (per-scenario medians; min {min(ratios):.3f}, "
          f"max {max(ratios):.3f}); corpus total {tot_a:.2f} s vs {tot_b:.2f} s")
    print(f"pairs: {nb} faster in {wins}/{n}, z = {z(wins, n):+.2f}")
    print(f"CPU:   geomean {na}/{nb} = {gm(cpu_ratios):.3f}x over {len(cpu_ratios)} scenarios")
    print(f"first request (startup to the first model call): geomean {na}/{nb} = {gm(first_ratios):.3f}x")
    print(f"peak RSS: median {na} {statistics.median(rss_a)/1024:.1f} MB, {nb} {statistics.median(rss_b)/1024:.1f} MB")


if __name__ == "__main__":
    sys.exit(main())
