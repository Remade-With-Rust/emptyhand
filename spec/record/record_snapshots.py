#!/usr/bin/env python3
"""Record the P5 fixture: generated sessions of file edits, checkpoints, turn ends, undo and rewind, run through
upstream's Snapshots. Emptyhand's test (crates/emptyhand-session/tests/snapshots.rs) runs the same operations and must
answer the same and leave the same files.

Usage (in WSL):  python record_snapshots.py [cases] [seed]

Every operation's answer is recorded with commits named C1, C2, ... in order of first appearance, and after every
operation the work folder's files (path -> text). Deterministic content: no clocks or ids reach the files.
"""
from __future__ import annotations

import json
import os
import random
import shutil
import sys
import tempfile
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
SPEC = HERE.parent

from freehand.snapshots import SnapshotConflict, SnapshotError, Snapshots  # noqa: E402

FILES = ["a.txt", "b.txt", "src/m.py", "src/n.py", "docs/r.md", "deep/x/y.txt"]


def lines(rng: random.Random, n: int) -> str:
    return "".join(f"line {rng.randint(0, 9)}{rng.choice('abc')}\n" for _ in range(n))


def edit(rng: random.Random, text: str) -> str:
    ls = text.splitlines(keepends=True) or ["\n"]
    i = rng.randrange(len(ls))
    kind = rng.choice(["change", "insert", "drop", "append"])
    if kind == "change":
        ls[i] = f"changed {rng.randint(0, 99)}\n"
    elif kind == "insert":
        ls.insert(i, f"inserted {rng.randint(0, 99)}\n")
    elif kind == "drop" and len(ls) > 1:
        del ls[i]
    else:
        ls.append(f"appended {rng.randint(0, 99)}\n")
    return "".join(ls)


def generate(rng: random.Random) -> dict[str, Any]:
    initial = {f: lines(rng, rng.randint(3, 12)) for f in rng.sample(FILES, rng.randint(2, 5))}
    ops: list[dict[str, Any]] = []
    present = dict(initial)
    turns = 0
    for _ in range(rng.randint(2, 4)):
        turns += 1
        ops.append({"op": "checkpoint", "label": f"turn {turns}"})
        for _ in range(rng.randint(1, 4)):                    # the agent's edits
            ops.append(mutation(rng, present))
        ops.append({"op": "finish"})
        if rng.random() < 0.5:                                # someone else's edits between turns
            for _ in range(rng.randint(1, 2)):
                ops.append(mutation(rng, present))
        if rng.random() < 0.3:
            ops.append({"op": "changes_since", "back": rng.randint(1, turns)})
        if rng.random() < 0.3:
            ops.append({"op": "diff", "back": rng.randint(1, turns)})
    ending = rng.choice(["undo", "undo", "restore_to", "preview_then_restore"])
    if ending == "undo":
        ops.append({"op": "undo", "force": False})
        if rng.random() < 0.5:
            ops.append({"op": "undo", "force": True})
    elif ending == "restore_to":
        ops.append({"op": "restore_to", "back": rng.randint(1, turns), "force": rng.random() < 0.5})
    else:
        back = rng.randint(1, turns)
        ops.append({"op": "preview_restore_to", "back": back})
        ops.append({"op": "restore_to", "back": back, "force": True})
    return {"initial": initial, "ops": ops}


def mutation(rng: random.Random, present: dict[str, str]) -> dict[str, Any]:
    kind = rng.choice(["edit", "edit", "edit", "create", "delete", "rename"]) if present else "create"
    if kind == "edit":
        f = rng.choice(sorted(present))
        present[f] = edit(rng, present[f])
        return {"op": "write", "path": f, "text": present[f]}
    if kind == "create":
        f = rng.choice([x for x in FILES + ["new/z.txt", "c.txt"] if x not in present] or ["extra.txt"])
        present[f] = lines(rng, rng.randint(1, 5))
        return {"op": "write", "path": f, "text": present[f]}
    if kind == "delete":
        f = rng.choice(sorted(present))
        del present[f]
        return {"op": "delete", "path": f}
    f = rng.choice(sorted(present))
    to = rng.choice([x for x in FILES + ["moved.txt"] if x not in present] or ["moved2.txt"])
    present[to] = present.pop(f)
    return {"op": "rename", "path": f, "to": to}


class Names:
    def __init__(self) -> None:
        self.seen: dict[str, str] = {}

    def __call__(self, v: Any) -> Any:
        if isinstance(v, str) and len(v) == 40 and all(c in "0123456789abcdef" for c in v):
            return self.seen.setdefault(v, f"C{len(self.seen) + 1}")
        if isinstance(v, (list, tuple)):
            return [self(x) for x in v]
        if isinstance(v, dict):
            return {k: self(x) for k, x in v.items() if k not in ("time", "end_time")}
        return v


def files(work: Path) -> dict[str, str]:
    return {p.relative_to(work).as_posix(): p.read_text(encoding="utf-8") for p in sorted(work.rglob("*")) if p.is_file()}


def run(case: dict[str, Any]) -> list[dict[str, Any]]:
    tmp = Path(tempfile.mkdtemp(prefix="eh-snap-")).resolve()
    home, session, work = tmp / "home", tmp / "home" / "sessions" / "s1", tmp / "work"
    session.mkdir(parents=True)
    work.mkdir()
    os.environ["FREEHAND_HOME"] = str(home)
    for f, t in case["initial"].items():
        (work / f).parent.mkdir(parents=True, exist_ok=True)
        (work / f).write_text(t, encoding="utf-8")
    snaps = Snapshots(session, work)
    names = Names()
    out = []
    checkpoints: list[str] = []
    try:
        for op in case["ops"]:
            kind, answer = op["op"], None
            try:
                if kind == "write":
                    (work / op["path"]).parent.mkdir(parents=True, exist_ok=True)
                    (work / op["path"]).write_text(op["text"], encoding="utf-8")
                elif kind == "delete":
                    (work / op["path"]).unlink()
                elif kind == "rename":
                    (work / op["to"]).parent.mkdir(parents=True, exist_ok=True)
                    (work / op["path"]).rename(work / op["to"])
                elif kind == "checkpoint":
                    c = snaps.checkpoint(op["label"])
                    checkpoints.append(c)
                    answer = c
                elif kind == "finish":
                    c = checkpoints[-1]
                    end = snaps.diff(c, max_chars=0)["to"]
                    snaps.finish(c, end)
                    answer = end
                elif kind == "changes_since":
                    answer = sorted(snaps.changes_since(checkpoints[-op["back"]]))
                elif kind == "diff":
                    d = snaps.diff(checkpoints[-op["back"]])
                    answer = {"files": d["files"], "patch": d["patch"], "cut": d["cut"]}
                elif kind == "undo":
                    r = snaps.undo(force=op["force"])
                    answer = None if r is None else {"checkpoint": r[0], "changes": sorted(r[1])}
                elif kind == "restore_to":
                    answer = sorted(snaps.restore_to(checkpoints[-op["back"]], force=op["force"]))
                elif kind == "preview_restore_to":
                    answer = snaps.preview_restore_to(checkpoints[-op["back"]])
            except SnapshotConflict as exc:
                answer = {"conflict": exc.paths}
            except SnapshotError as exc:
                answer = {"error": str(exc)}
            out.append({"op": kind, "answer": names(answer), "files": files(work),
                        "entries": names(snaps.entries())})
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    return out


def merge_cases() -> list[dict[str, Any]]:
    """Someone else's edit to a file the turn changed: different lines (kept by the merge), the same lines
    (a conflict), across one turn and two."""
    base = "".join(f"line {i}\n" for i in range(12))
    top = base.replace("line 0\n", "agent top\n")
    out = []
    for back, force, theirs in [(1, False, top + "theirs at the end\n"), (1, False, top.replace("agent top", "theirs top")),
                                (1, True, top.replace("agent top", "theirs top")), (2, False, None)]:
        ops = [{"op": "checkpoint", "label": "turn 1"}, {"op": "write", "path": "f.txt", "text": top},
               {"op": "write", "path": "g.txt", "text": "made by the turn\n"}, {"op": "finish"}]
        if back == 2:
            ops += [{"op": "checkpoint", "label": "turn 2"},
                    {"op": "write", "path": "f.txt", "text": top.replace("line 6\n", "agent middle\n")}, {"op": "finish"},
                    {"op": "write", "path": "f.txt", "text": top.replace("line 6\n", "agent middle\n") + "theirs\n"}]
        else:
            ops.append({"op": "write", "path": "f.txt", "text": theirs})
        ops += [{"op": "preview_restore_to", "back": back}, {"op": "restore_to", "back": back, "force": force}]
        out.append({"initial": {"f.txt": base}, "ops": ops})
    return out


def main() -> int:
    n = int(sys.argv[1]) if len(sys.argv) > 1 else 40
    seed = int(sys.argv[2]) if len(sys.argv) > 2 else 2026
    rng = random.Random(seed)
    cases = []
    for i in range(n):
        case = generate(rng)
        case["name"] = f"case{i:02d}"
        case["steps"] = run(case)
        cases.append(case)
    for i, case in enumerate(merge_cases()):
        case["name"] = f"merge{i}"
        case["steps"] = run(case)
        cases.append(case)
    target = SPEC / "snapshots" / "fixture.json"
    target.parent.mkdir(exist_ok=True)
    target.write_text(json.dumps({"seed": seed, "cases": cases}, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")
    conflicts = sum(1 for c in cases for s in c["steps"] if isinstance(s["answer"], dict) and "conflict" in s["answer"])
    kept = sum(1 for c in cases for s in c["steps"] if s["op"] == "preview_restore_to" and any(f.get("kept") for f in s["answer"] or []))
    print(f"ok   {n} cases, {sum(len(c['steps']) for c in cases)} steps, {conflicts} conflicts, {kept} previews with kept edits")
    return 0


if __name__ == "__main__":
    sys.exit(main())
