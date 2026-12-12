"""Harbor adapter: Emptyhand's runtime runs inside the task container, as Freehand's adapter runs Freehand's.

    harbor run -d terminal-bench/terminal-bench-cpu-only -a emptyhand_harbor:EmptyhandAgent -m grok-4.7 \
        --ak reasoning_effort=high --ak api_base=https://api.x.ai/v1 --ak api_key_env=XAI_API_KEY \
        --ae XAI_API_KEY=... --ak runtime=/path/to/emptyhand-runtime

(with this directory on PYTHONPATH). Python only because Harbor's agent interface is Python; the harness itself is
the static `emptyhand-runtime` binary (build: `cargo build --release -p emptyhand-runtime --target
x86_64-unknown-linux-musl`), so a task image needs nothing installed, not even Python.

Everything that makes runs comparable is Freehand's adapter's (src/freehand/integrations/harbor.py at the pinned
commit): the session dir layout (prompt.md, config.json, task.md), the environment note before the instruction, the
fixed transport (one JSON response per request, no prompt_cache_key, the key from the environment), flat prices
($10 / $1 / $50 per million input / cached input / output tokens), the root probe, and the meta.json polling for
Harbor's token and cost fields. The config starts from crates/emptyhand-core/text/default_config.json, which is
Freehand's DEFAULT_CONFIG byte for byte (gate P1).
"""

from __future__ import annotations

import asyncio
import json
import logging
import shlex
import tempfile
import time
from pathlib import Path
from typing import Any

from harbor.agents.base import BaseAgent
from harbor.environments.base import BaseEnvironment
from harbor.models.agent.context import AgentContext

log = logging.getLogger("emptyhand.harbor")
REPO = Path(__file__).resolve().parents[2]
TEXT = REPO / "crates" / "emptyhand-core" / "text"
ENV_NOTE = "<environment>\ncwd: /app (the task's container; you are {user})\n</environment>\n\n"


def _version() -> str:
    for line in (REPO / "Cargo.toml").read_text(encoding="utf-8").splitlines():
        if line.startswith("version = "):
            return line.split('"')[1]
    return "unknown"


def _coerce(raw: str, like: Any) -> Any:
    # as Freehand's adapter coerces --ak values
    bool_words = ("1", "0", "true", "false", "yes", "no", "on", "off")
    if isinstance(like, bool) or (like == "auto" and raw.lower() in bool_words):
        return raw.lower() in ("1", "true", "yes", "on")
    if like is None or isinstance(like, (int, float)):
        try:
            return int(raw) if "." not in raw else float(raw)
        except ValueError:
            return None if raw.lower() in ("null", "none") else raw
    if isinstance(like, (dict, list)):
        return raw if isinstance(raw, (dict, list)) else json.loads(raw)
    return raw


class EmptyhandAgent(BaseAgent):
    SUPPORTS_ATIF = False

    def __init__(self, logs_dir: Path, model_name: str | None = None, logger: logging.Logger | None = None,
                 mcp_servers=None, skills_dir: str | None = None, *args, extra_env=None, load_trajectory=None,
                 environment_logs_dir=None, **kwargs) -> None:
        super().__init__(logs_dir, model_name, logger, mcp_servers, skills_dir, *args, extra_env=extra_env,
                         load_trajectory=load_trajectory, environment_logs_dir=environment_logs_dir)
        self.overrides: dict[str, Any] = dict(kwargs)
        self.root = str(self.overrides.pop("session_root", "/emptyhand"))
        self.runtime = Path(str(self.overrides.pop("runtime", REPO / "target" / "x86_64-unknown-linux-musl" / "release" / "emptyhand-runtime")))
        self._user = "root"
        self._context: AgentContext | None = None
        self._t0 = 0.0

    @staticmethod
    def name() -> str:
        return "emptyhand"

    def version(self) -> str | None:
        return _version()

    def _config(self) -> dict[str, Any]:
        cfg = json.loads((TEXT / "default_config.json").read_text(encoding="utf-8"))
        cfg.update(stream=False, prompt_cache_key=False, auth="api_key")
        cfg.update(pricing_per_token={"input": 1e-5, "cached_input": 1e-6, "output": 5e-5})
        if self.model_name:
            cfg["model"] = self.model_name.split("/", 1)[-1]
        for key, raw in self.overrides.items():
            if key in cfg and key != "_doc":
                cfg[key] = _coerce(raw if isinstance(raw, (dict, list)) else str(raw), cfg[key])
            else:
                self.logger.warning("emptyhand: ignoring unknown agent kwarg %s", key)
        return cfg

    _ROOT_CANDIDATES = ("$HOME/.emptyhand/session", "/tmp/.emptyhand/session", "/var/tmp/.emptyhand/session")

    async def _pick_root(self, environment: BaseEnvironment) -> None:
        cands = [self.root, *(c for c in self._ROOT_CANDIDATES if c != self.root)]
        probe = "; ".join(
            f'r="{c}"; mkdir -p "$r/log" "$r/.state" 2>/dev/null && '
            'touch "$r/.state/.w" 2>/dev/null && { rm -f "$r/.state/.w"; echo "$r"; exit 0; }'
            for c in cands
        )
        r = await environment.exec(f"sh -c {shlex.quote(probe)}")
        picked = (r.stdout or "").strip().splitlines()[-1].strip() if (r.stdout or "").strip() else ""
        if not picked:
            raise RuntimeError(f"emptyhand setup failed: no writable harness root among {cands}: {(r.stderr or '')[-400:]}")
        self.root = picked

    async def setup(self, environment: BaseEnvironment) -> None:
        if not self.runtime.is_file():
            raise RuntimeError(f"emptyhand: no runtime binary at {self.runtime} (pass --ak runtime=PATH)")
        u = await environment.exec("id -un 2>/dev/null || id -u")
        self._user = (u.stdout or "").strip() or "an unknown user"
        await self._pick_root(environment)

    async def run(self, instruction: str, environment: BaseEnvironment, context: AgentContext) -> None:
        self._context = context
        self._t0 = time.time()
        cfg = self._config()
        stage = f"{self.root}.stage"
        await environment.exec(f"rm -rf {shlex.quote(stage)} && mkdir -p {shlex.quote(stage)}")
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            (tmp / "config.json").write_text(json.dumps(cfg, indent=1) + "\n", encoding="utf-8")
            (tmp / "task.md").write_text(ENV_NOTE.format(user=self._user) + instruction.strip() + "\n", encoding="utf-8")
            (tmp / "prompt.md").write_bytes((TEXT / "prompt.md").read_bytes())
            for f in ("config.json", "task.md", "prompt.md"):
                (tmp / f).chmod(0o644)
                await environment.upload_file(tmp / f, f"{stage}/{f}")
        await environment.upload_file(self.runtime, f"{stage}/emptyhand-runtime")
        q, st = shlex.quote(self.root), shlex.quote(stage)
        install = (f"set -ex; cd {q}; mkdir -p log .state; cp {st}/prompt.md {st}/config.json {st}/task.md .; "
                   f"cp {st}/emptyhand-runtime ./emptyhand-runtime; chmod 755 ./emptyhand-runtime; "
                   f"rm -rf {st} 2>/dev/null || true; chmod -R u+rwX .")
        r = await environment.exec(f"sh -c {shlex.quote(install)} 2>&1")
        if r.return_code != 0:
            raise RuntimeError(f"emptyhand: could not install the harness into {self.root}: "
                               f"{((r.stdout or '') + (r.stderr or ''))[-900:]}")
        log.info("emptyhand: model=%s effort=%s api=%s", cfg["model"], cfg["reasoning_effort"], cfg["api_base"])
        poller = asyncio.create_task(self._poll_meta(environment))
        try:
            r = await environment.exec(f"sh -c {shlex.quote(f'cd {q} && exec ./emptyhand-runtime 2>> log/stderr.log')}",
                                       cwd=self.root, env={"EMPTYHAND_SESSION": self.root})
            log.info("emptyhand: runtime exited %s", r.return_code)
        finally:
            poller.cancel()
            try:
                await poller
            except (asyncio.CancelledError, Exception):  # noqa: BLE001
                pass
            try:
                await self._refresh(environment)
                await environment.download_dir(self.root, self.logs_dir / "harness")
            except Exception:  # noqa: BLE001
                log.warning("emptyhand: could not download the harness dir", exc_info=True)

    async def _poll_meta(self, environment: BaseEnvironment) -> None:
        while True:
            await asyncio.sleep(60)
            try:
                await self._refresh(environment)
            except Exception:  # noqa: BLE001
                log.debug("emptyhand: meta poll failed", exc_info=True)

    async def _refresh(self, environment: BaseEnvironment) -> None:
        r = await environment.exec(f"cat {self.root}/.state/meta.json 2>/dev/null")
        if r.return_code != 0 or not (r.stdout or "").strip():
            return
        meta = json.loads(r.stdout)
        ctx = self._context
        if ctx is None:
            return
        ctx.n_input_tokens = int(meta.get("input_tokens") or 0)
        ctx.n_cache_tokens = int(meta.get("cached_tokens") or 0)
        ctx.n_output_tokens = int(meta.get("output_tokens") or 0)
        ctx.cost_usd = float(meta.get("cost_usd") or 0.0)
        ctx.metadata = {"harness": "emptyhand", "version": _version(), **{k: v for k, v in meta.items() if k != "t0"},
                        "run_elapsed_s": round(time.time() - self._t0, 1), "logs": str(self.logs_dir / "harness")}
