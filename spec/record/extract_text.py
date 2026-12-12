#!/usr/bin/env python3
"""Dump Freehand's model-visible text and default config from an upstream checkout into Emptyhand's frozen text dir.

Usage (from WSL or any POSIX Python 3.9+):  python3 extract_text.py <freehand checkout> <out dir>

Everything written here is byte-for-byte what upstream sends; Emptyhand includes these files with include_str! and
spec/manifest.json pins their SHA-256 (gate P1). Run again only when re-syncing to a new upstream commit.
"""
from __future__ import annotations

import hashlib
import json
import subprocess
import sys
from pathlib import Path

up = Path(sys.argv[1]).resolve()
out = Path(sys.argv[2]).resolve()
out.mkdir(parents=True, exist_ok=True)
sys.path.insert(0, str(up / "src" / "freehand" / "runtime"))

import agent  # noqa: E402  (the runtime, imported the way container mode imports it)
import compaction  # noqa: E402
import progress  # noqa: E402

files: dict[str, str] = {
    "prompt.md": (up / "src" / "freehand" / "prompt.md").read_text(encoding="utf-8"),
    # {user} stays a placeholder: the description names the account commands run as.
    "tool_specs.json": json.dumps(agent.tool_specs("{user}"), indent=1, ensure_ascii=False) + "\n",
    "progress_prompt.txt": progress.PROMPT,
    "progress_reminder.txt": progress.REMINDER,
    "compaction_prefix.txt": compaction.PREFIX,
    "compaction_suffix.txt": compaction.SUFFIX,
    "compaction_system.txt": compaction.SYSTEM,
    "compaction_format.txt": compaction.FORMAT,
    "compaction_split_format.txt": compaction.SPLIT_FORMAT,
    "no_result.txt": agent.NO_RESULT,
    "image_removed.txt": agent._providers.IMAGE_REMOVED,
    "default_config.json": json.dumps(agent.DEFAULT_CONFIG, indent=1, ensure_ascii=False) + "\n",
    "pricing.json": json.dumps(agent.PRICING, indent=1) + "\n",
}

# session.py's notes are module constants; read them without importing the package (it pulls in UI dependencies).
src = (up / "src" / "freehand" / "session.py").read_text(encoding="utf-8")
ns: dict[str, object] = {}
for name in ("DISPLAY_NOTE", "INTERACTIVE_NOTE"):
    start = src.index(f"{name} = (")
    depth, i = 0, src.index("(", start)
    for j in range(i, len(src)):
        depth += {"(": 1, ")": -1}.get(src[j], 0)
        if depth == 0:
            exec(f"{name} = " + src[i:j + 1], ns)  # noqa: S102  (a literal string expression from upstream)
            break
files["interactive_note.txt"] = str(ns["INTERACTIVE_NOTE"])
files["display_note.txt"] = str(ns["DISPLAY_NOTE"])

manifest = {"upstream": "https://github.com/microsoft/FreeHand",
            "commit": subprocess.run(["git", "-C", str(up), "rev-parse", "HEAD"], capture_output=True,
                                     text=True, check=True).stdout.strip(),
            "version": agent.VERSION, "files": {}}
for name, text in sorted(files.items()):
    raw = text.encode("utf-8")
    (out / name).write_bytes(raw)
    manifest["files"][name] = hashlib.sha256(raw).hexdigest()
print(json.dumps(manifest, indent=1))
