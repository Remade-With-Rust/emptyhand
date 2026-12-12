#!/usr/bin/env python3
"""Start one screenshot scene's server: a scratch home, the shared fake model, and either upstream's web server
(in process, from WSL with upstream installed) or Emptyhand's (`emptyhand web`, as a child process).

Usage:
    python serve.py upstream <scene> <root>            # in WSL, upstream's venv
    python serve.py ours <scene> <root> <emptyhand>    # on Windows (or anywhere), our binary

Prints one JSON line {"url": ...} once the page can be opened, then serves until stdin closes.
<root> is an empty scratch folder; the scene's home, work folder and sessions go under it.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
import threading
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parents[1] / "spec" / "record"))
sys.path.insert(0, str(HERE))

import fake  # noqa: E402  (spec/record/fake.py, the shared scripted model)
import scenes  # noqa: E402


def models_too(fk: fake.Fake) -> None:
    """The pickers ask the service for its models: the fake answers with a short list."""
    handler = fk.httpd.RequestHandlerClass
    plain_get = handler.do_GET

    def do_get(self):  # type: ignore[no-untyped-def]
        if self.path.split("?")[0].rstrip("/").endswith("/models"):
            fake.send_json(self, 200, {"object": "list", "data": [
                {"id": name, "object": "model", "created": 1765000000, "owned_by": "fake"} for name in scenes.MODELS]})
            return
        plain_get(self)

    handler.do_GET = do_get


def main() -> None:
    impl, name, root = sys.argv[1], sys.argv[2], Path(sys.argv[3])
    scene = scenes.SCENES[name]
    home, work = root / "home", root / "work"
    home.mkdir(parents=True, exist_ok=True)
    work.mkdir(parents=True, exist_ok=True)
    for rel, text in scene.get("files", {}).items():
        p = work / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text, encoding="utf-8", newline="")
    if scene.get("git"):
        for cmd in (["git", "init", "-q", "-b", "main"], ["git", "add", "-A"],
                    ["git", "-c", "user.name=Ada", "-c", "user.email=ada@example.com", "commit", "-qm", "first"]):
            subprocess.run(cmd, cwd=work, check=True, stdout=subprocess.DEVNULL)
        for rel, text in scene.get("edits", {}).items():
            (work / rel).write_text(text, encoding="utf-8", newline="")
    fk = fake.Fake("openai-responses", scene.get("script", []),
                   {"<WORK>": work.as_posix(), "<SESSION>": ""})
    models_too(fk)
    settings = {"api_base": fk.url, "model": "fake", "api_key_env": None, "session_titles": "off",
                "web_theme": scene.get("theme", "light"), **scene.get("settings", {})}
    (home / "config.json").write_text(json.dumps(settings, indent=2), encoding="utf-8")
    if impl == "upstream":
        os.environ["FREEHAND_HOME"] = str(home)
        os.environ.pop("OPENAI_API_KEY", None)
        os.chdir(work)
        from freehand import server, session
        session.set_trust(work, True)
        httpd, hub = server.make_server(work, 0)
        threading.Thread(target=httpd.serve_forever, daemon=True).start()
        print(json.dumps({"url": server.address(httpd, hub), "work": str(work)}), flush=True)
        sys.stdin.read()
        httpd.shutdown()
    else:
        binary = sys.argv[4]
        env = {**os.environ, "EMPTYHAND_HOME": str(home)}
        env.pop("OPENAI_API_KEY", None)
        subprocess.run([binary, "trust", str(work)], env=env, cwd=work, check=False,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        proc = subprocess.Popen([binary, "web", "--no-open"], env=env, cwd=work,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        assert proc.stdout is not None
        deadline = time.time() + 30
        url = ""
        while time.time() < deadline and not url:
            line = proc.stdout.readline()
            if not line:
                break
            for word in line.split():
                if word.startswith("http://127.0.0.1:"):
                    url = word
        if not url:
            proc.kill()
            raise SystemExit("emptyhand web printed no address: " + (proc.stderr.read() if proc.stderr else ""))
        print(json.dumps({"url": url, "work": str(work)}), flush=True)
        sys.stdin.read()
        proc.kill()
    fk.close()


if __name__ == "__main__":
    main()
