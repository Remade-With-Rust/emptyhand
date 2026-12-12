#!/usr/bin/env python3
"""Take the screenshot scenes against upstream Freehand's page or Emptyhand's, with headless Edge or Chrome.

Usage (Windows):
    python shoot.py upstream [scene...]                 # upstream's server in WSL (Ubuntu, /root/eh-venv)
    python shoot.py ours <emptyhand.exe> [scene...]     # our `emptyhand web`
    python shoot.py compare                             # out/compare.html: the pictures side by side

Pictures go to tools/ui-shots/out/<impl>/<name>.png (out/ is not committed).
"""
from __future__ import annotations

import base64
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
OUT = HERE / "out"
sys.path.insert(0, str(HERE))
import scenes  # noqa: E402

UPSTREAM = Path(os.environ["EH_UPSTREAM"])
_spec = importlib.util.spec_from_file_location("wsclient", UPSTREAM / "src/freehand/runtime/wsclient.py")
wsclient = importlib.util.module_from_spec(_spec)  # type: ignore[arg-type]
_spec.loader.exec_module(wsclient)  # type: ignore[union-attr]

BROWSERS = [os.environ.get("EH_CHROME", ""),
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Google\Chrome\Application\chrome.exe"]
KEYS = {"Enter": 13, "Escape": 27, "Tab": 9, "ArrowDown": 40, "ArrowUp": 38, "Backspace": 8}


class Page:
    def __init__(self) -> None:
        browser = next(b for b in BROWSERS if b and Path(b).is_file())
        self.user_dir = tempfile.mkdtemp(prefix="eh-cdp-")
        self.proc = subprocess.Popen([browser, "--headless=new", "--remote-debugging-port=0",
                                      "--remote-allow-origins=*", f"--user-data-dir={self.user_dir}",
                                      "--no-first-run", "--no-default-browser-check", "--disable-gpu",
                                      "--disable-extensions", "--hide-scrollbars", "--window-size=1280,860",
                                      "--force-device-scale-factor=1", "about:blank"],
                                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        port_file = Path(self.user_dir) / "DevToolsActivePort"
        deadline = time.time() + 30
        while not (port_file.is_file() and port_file.read_text().split()):
            if time.time() > deadline:
                raise RuntimeError("the browser did not start")
            time.sleep(0.05)
        port = int(port_file.read_text().split()[0])
        ws_url = ""
        while not ws_url:
            try:
                with urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list", timeout=2) as r:
                    ws_url = next((t["webSocketDebuggerUrl"] for t in json.loads(r.read())
                                   if t.get("type") == "page"), "")
            except OSError:
                time.sleep(0.05)
        self.ws = wsclient.WebSocket(ws_url, {}, timeout=60.0)
        self.seq = 0
        self.errors: list[str] = []
        for m in ("Runtime.enable", "Page.enable"):
            self.call(m)
        self.scheme("light")
        self.viewport(1280, 860)

    def call(self, method: str, params: dict | None = None) -> dict:
        self.seq += 1
        want = self.seq
        self.ws.send_json({"id": want, "method": method, "params": params or {}})
        while True:
            msg = self.ws.recv_json()
            if not isinstance(msg, dict):
                continue
            if msg.get("method") == "Runtime.consoleAPICalled" and msg["params"].get("type") == "error":
                self.errors.append(" ".join(str(a.get("value") or a.get("description") or "") for a in msg["params"].get("args") or []))
            if msg.get("method") == "Runtime.exceptionThrown":
                d = msg["params"].get("exceptionDetails") or {}
                self.errors.append(str((d.get("exception") or {}).get("description") or d.get("text")))
            if msg.get("id") == want:
                if msg.get("error"):
                    raise RuntimeError(f"{method}: {msg['error']}")
                return msg.get("result") or {}

    def eval(self, expr: str):
        res = self.call("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True})
        if res.get("exceptionDetails"):
            raise RuntimeError(f"eval {expr[:80]}: {res['exceptionDetails']}")
        return (res.get("result") or {}).get("value")

    def wait(self, expr: str, timeout: float = 20) -> None:
        deadline = time.time() + timeout
        while time.time() < deadline:
            try:
                if self.eval(expr):
                    return
            except RuntimeError:
                pass
            time.sleep(0.1)
        raise RuntimeError(f"timed out waiting for {expr}; page errors: {self.errors[:3]}")

    def scheme(self, which: str) -> None:
        self.call("Emulation.setEmulatedMedia",
                  {"features": [{"name": "prefers-reduced-motion", "value": "no-preference"},
                                {"name": "prefers-color-scheme", "value": which}]})

    def viewport(self, w: int, h: int) -> None:
        self.call("Emulation.setDeviceMetricsOverride", {"width": w, "height": h, "deviceScaleFactor": 1,
                                                         "mobile": w < 600})

    def key(self, name: str) -> None:
        code = KEYS.get(name, 0)
        for kind in ("keyDown", "keyUp"):
            self.call("Input.dispatchKeyEvent", {"type": kind, "key": name, "code": name,
                                                 "windowsVirtualKeyCode": code})

    def type(self, text: str) -> None:
        self.eval("document.getElementById('input').focus()")
        self.call("Input.insertText", {"text": text})

    def click(self, css: str) -> None:
        self.wait(f"Boolean(document.querySelector({json.dumps(css)}))")
        box = self.eval(f"(() => {{const r = document.querySelector({json.dumps(css)}).getBoundingClientRect();"
                        "return [r.x + r.width / 2, r.y + r.height / 2]})()")
        for kind in ("mousePressed", "mouseReleased"):
            self.call("Input.dispatchMouseEvent", {"type": kind, "x": box[0], "y": box[1], "button": "left",
                                                   "clickCount": 1})

    def shot(self, path: Path) -> None:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(base64.b64decode(self.call("Page.captureScreenshot", {"format": "png"})["data"]))

    def close(self) -> None:
        try:
            self.ws.close()
        finally:
            self.proc.kill()
            self.proc.wait()
            shutil.rmtree(self.user_dir, ignore_errors=True)


def start_server(impl: str, name: str, binary: str | None):
    if impl == "upstream":
        root = f"/tmp/eh-shots/{name}"
        here = "/mnt/" + HERE.as_posix()[0].lower() + HERE.as_posix()[2:]
        cmd = ["wsl", "-d", "Ubuntu", "--", "bash", "-lc",
               f"rm -rf {root} && mkdir -p {root} && cd {root} && /root/eh-venv/bin/python {here}/serve.py "
               f"upstream {name} {root}"]
    else:
        root = Path(tempfile.mkdtemp(prefix=f"eh-shot-{name}-"))
        cmd = [sys.executable, str(HERE / "serve.py"), "ours", name, str(root), str(binary)]
    proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
    assert proc.stdout is not None
    line = proc.stdout.readline()
    if not line.startswith("{"):
        proc.kill()
        raise RuntimeError(f"{impl} server for {name} did not start: {line!r}")
    return proc, json.loads(line)["url"]


def run_scene(impl: str, name: str, binary: str | None) -> None:
    scene = scenes.SCENES[name]
    proc, url = start_server(impl, name, binary)
    page = Page()
    page.scheme(scene.get("theme", "light"))
    try:
        page.call("Page.navigate", {"url": url})
        page.wait("document.readyState === 'complete' && Boolean(document.getElementById('app'))")
        for step in scene["steps"]:
            (kind, arg), = step.items()
            if kind == "viewport":
                page.viewport(*arg)
            elif kind == "sleep":
                time.sleep(arg)
            elif kind == "type":
                page.type(arg)
            elif kind == "send":
                page.type(arg)
                time.sleep(0.2)
                page.key("Enter")
            elif kind == "key":
                page.key(arg)
            elif kind == "click":
                page.click(arg)
            elif kind == "wait":
                page.wait(f"Boolean(document.querySelector({json.dumps(arg)}))")
            elif kind == "wait_text":
                page.wait(f"document.body.innerText.includes({json.dumps(arg)})", 40)
            elif kind == "idle":
                time.sleep(1.5)
            elif kind == "shot":
                page.shot(OUT / impl / f"{arg}.png")
                print(f"  {impl}/{arg}.png", flush=True)
        if page.errors:
            print(f"  page errors: {page.errors[:5]}", flush=True)
    except Exception:
        page.shot(OUT / impl / f"FAIL-{name}.png")
        raise
    finally:
        page.close()
        try:
            assert proc.stdin is not None
            proc.stdin.close()
            proc.wait(timeout=10)
        except Exception:  # noqa: BLE001
            proc.kill()


def compare() -> None:
    names = sorted({p.stem for d in ("upstream", "ours") for p in (OUT / d).glob("*.png")})
    rows = "\n".join(f"<h2>{n}</h2><div class=row><figure><img src='upstream/{n}.png'><figcaption>Freehand"
                     f"</figcaption></figure><figure><img src='ours/{n}.png'><figcaption>Emptyhand</figcaption>"
                     "</figure></div>" for n in names)
    (OUT / "compare.html").write_text(
        "<!doctype html><meta charset=utf-8><title>UI compare</title><style>body{font:14px system-ui;margin:16px}"
        ".row{display:flex;gap:12px}figure{margin:0;flex:1}img{width:100%;border:1px solid #ccc}</style>"
        + rows, encoding="utf-8")
    print(OUT / "compare.html")


def main() -> None:
    impl = sys.argv[1]
    if impl == "compare":
        compare()
        return
    binary = sys.argv[2] if impl == "ours" else None
    wanted = sys.argv[3:] if impl == "ours" else sys.argv[2:]
    for name in wanted or list(scenes.SCENES):
        print(name, flush=True)
        try:
            run_scene(impl, name, binary)
        except Exception as exc:  # noqa: BLE001
            print(f"  FAILED: {exc}", flush=True)


if __name__ == "__main__":
    main()
