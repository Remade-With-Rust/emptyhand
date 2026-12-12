#!/usr/bin/env python3
"""Record the config fixture: what upstream's session module answers for a matrix of settings, overrides, presets and
catalogs. Emptyhand's test (crates/emptyhand-session/tests/config.rs) asks the same questions and must get the same
answers.

Usage (in WSL, upstream pip-installed in the venv):  python record_config.py

Each case runs in a fresh scratch FREEHAND_HOME holding the case's config.json (and models.json). Paths are written
as <HOME> and <WORK>; generated connection ids as <ID1>, <ID2>, ... in order of appearance; times as <TIME>.
"""
from __future__ import annotations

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

from freehand import session  # noqa: E402

GW = {"api_base": "http://127.0.0.1:4000/v1", "api_key_env": "GW_KEY", "accounts": {"gw-": "team-a"}}
CATALOG = {
    "openai": {"api": "https://api.openai.com/v1", "models": {
        "gpt-test-1": {"name": "GPT Test 1", "limit": {"context": 400000, "output": 128000},
                       "modalities": {"input": ["text", "image"]}, "reasoning": True,
                       "reasoning_options": [{"type": "effort", "values": ["low", "medium", "high"]}],
                       "cost": {"input": 1.25, "output": 10, "cache_read": 0.125}},
        "plain-1": {"name": "Plain", "limit": {"context": 8192}, "reasoning_options": []}}},
    "anthropic": {"models": {
        "claude-test-9": {"name": "Claude Test 9", "limit": {"context": 1000000, "output": 64000},
                          "reasoning_options": [{"type": "toggle"}],
                          "cost": {"input": 5, "output": 25, "cache_read": 0.5, "cache_write": 6.25}}}},
    "openrouter": {"api": "https://openrouter.ai/api/v1", "models": {
        "vendor/gpt-test-1": {"limit": {"context": 200000, "output": 64000}},
        "other/thing": {"limit": {"context": 32000}}}},
}

CONFIG_CASES: list[dict[str, Any]] = [
    {"name": "empty"},
    {"name": "interactive", "interactive": True},
    {"name": "anthropic_default", "settings": {"provider": "anthropic"}},
    {"name": "chat_settings", "settings": {"provider": "openai-chat", "api_base": "http://127.0.0.1:8080/v1",
                                           "model": "qwen3", "context_window": 32768, "bash_timeout_s": 90}},
    {"name": "chat_settings_override_responses", "settings": {"provider": "openai-chat", "api_base": "http://x/v1",
                                                              "model": "qwen3", "bash_timeout_s": 90},
     "overrides": {"provider": "openai-responses"}},
    {"name": "gateway_claude", "settings": {"gateway": GW, "model": "claude-opus-5-5"}},
    {"name": "gateway_gpt", "settings": {"gateway": GW}, "overrides": {"model": "gw-gpt-6-astra"}},
    {"name": "gateway_gemini", "settings": {"gateway": GW}, "overrides": {"model": "gemini-4-neon"}},
    {"name": "gateway_with_anthropic_base", "settings": {"gateway": {**GW, "anthropic_api_base": "http://127.0.0.1:4001"},
                                                         "model": "claude-sonnet-5-5"}},
    {"name": "gateway_provider_override", "settings": {"gateway": GW}, "overrides": {"provider": "openai-chat",
                                                                                    "api_base": "http://y/v1"}},
    {"name": "model_options", "settings": {"model": "gpt-6-astra", "reasoning_effort": "high",
                                           "model_options": {"gpt-6-astra": {"reasoning_effort": "low",
                                                                             "max_output_tokens": 9000}}}},
    {"name": "model_options_other", "settings": {"model_options": {"gpt-6-astra": {"reasoning_effort": "low"}}},
     "overrides": {"model": "gpt-6-luna"}},
    {"name": "effort_fit", "settings": {"provider": "anthropic", "model": "claude-haiku-4-5", "reasoning_effort": "xhigh"}},
    {"name": "effort_override", "overrides": {"reasoning_effort": "none", "model": "gpt-6-astra"}},
    {"name": "models_cache_window", "settings": {"provider": "openai-chat", "api_base": "http://z/v1", "model": "custom-1"},
     "models": {"models": {"custom-1": {"context_window": 77777}}}},
    {"name": "unknown_model", "overrides": {"model": "my-own-model"}},
    {"name": "active_connection", "settings": {"active_connection": "abc", "connections": {"abc": {"name": "x",
                                               "config": {"provider": "openai-responses"}}}}},
]

SERVICE_CASES: list[dict[str, Any]] = [
    {"service": "bedrock"}, {"service": "bedrock", "places": {"region": "eu-west-2"}},
    {"service": "bedrock", "places": {"region": "nope"}},
    {"service": "bedrock-openai", "env": {"AWS_REGION": "ap-southeast-1"}},
    {"service": "azure", "places": {"resource": "my-res"}, "model": "my-deploy"},
    {"service": "azure"}, {"service": "azure-claude", "places": {"resource": "team-x"}},
    {"service": "vertex", "places": {"project": "my-project-1"}},
    {"service": "vertex-claude", "env": {"GOOGLE_CLOUD_PROJECT": "env-project"}},
    {"service": "openrouter"}, {"service": "openai"}, {"service": "mistral", "model": "codestral-x"},
]

SERVICE_OF_CASES = [
    ("anthropic", "https://bedrock-runtime.eu-west-2.amazonaws.com/anthropic"),
    ("openai-chat", "https://openrouter.ai/api/v1"), ("openai-chat", "https://openrouter.ai/api/v1/"),
    ("openai-responses", "https://api.openai.com/v1"), ("anthropic", "https://api.anthropic.com"),
    ("openai-responses", "https://my-res.openai.azure.com/openai/v1"), ("openai-chat", "http://127.0.0.1:8080/v1"),
    ("anthropic", "https://aiplatform.googleapis.com/v1/projects/my-project-1/locations/global"),
    ("openai-chat", "https://bedrock-runtime.evil.com/openai/v1"),
]

DEFAULT_SEQUENCES: list[dict[str, Any]] = [
    {"name": "fresh_anthropic", "settings": {}, "steps": [["anthropic", {}]]},
    {"name": "chat_then_back", "settings": {"model": "gpt-6-astra", "bash_timeout_s": 30},
     "steps": [["openai-chat", {"api_base": "https://openrouter.ai/api/v1", "api_key_env": "OPENROUTER_API_KEY",
                                "model": "anthropic/claude-opus-5.5"}], ["openai-responses", {}]]},
    {"name": "same_twice", "settings": {"provider": "anthropic"}, "steps": [["anthropic", {}], ["anthropic", {}]]},
]

EFFORT_CASES = [
    ({"api_base": "https://api.openai.com/v1"}, "gpt-6-astra"), ({"api_base": "https://api.anthropic.com"}, "claude-haiku-4-5"),
    ({"api_base": "https://api.anthropic.com"}, "claude-opus-5-5"), ({"api_base": "http://127.0.0.1:4000/v1"}, "anything"),
    ({}, "gpt-6-astra"), ({"api_base": "https://openrouter.ai/api/v1"}, "anthropic/claude-opus-5.5"),
]
FIT_CASES = [("max", ["low", "medium", "high"]), ("none", ["low", "high"]), ("medium", []), ("xhigh", ["none", "high"]),
             ("bogus", ["low", "high", "max"]), ("low", ["low", "medium"])]


class Names:
    def __init__(self) -> None:
        self.ids: dict[str, str] = {}

    def norm(self, v: Any, paths: list[tuple[str, str]]) -> Any:
        if isinstance(v, str):
            for raw, name in paths:
                v = v.replace(raw, name)
            if re.fullmatch(r"[0-9a-f]{12}", v):
                v = self.ids.setdefault(v, f"<ID{len(self.ids) + 1}>")
            return v
        if isinstance(v, list):
            return [self.norm(x, paths) for x in v]
        if isinstance(v, dict):
            out = {}
            for k, x in v.items():
                k2 = self.norm(k, paths) if isinstance(k, str) else k
                out[k2] = "<TIME>" if k in ("fetched", "catalog_synced") else self.norm(x, paths)
            return out
        return v


def scratch(settings: dict[str, Any] | None, models: dict[str, Any] | None) -> tuple[Path, Path]:
    tmp = Path(tempfile.mkdtemp(prefix="eh-cfg-")).resolve()
    home, work = tmp / "home", tmp / "work"
    home.mkdir()
    work.mkdir()
    if settings is not None:
        (home / "config.json").write_text(json.dumps(settings), encoding="utf-8")
    if models is not None:
        (home / "models.json").write_text(json.dumps(models), encoding="utf-8")
    os.environ["FREEHAND_HOME"] = str(home)
    return home, work


def main() -> int:
    keep = dict(os.environ)
    for k in ("AWS_REGION", "AWS_DEFAULT_REGION", "GOOGLE_CLOUD_PROJECT", "CLOUDSDK_CORE_PROJECT", "GCLOUD_PROJECT"):
        os.environ.pop(k, None)
    out: dict[str, Any] = {"new_config": {}, "service_settings": [], "service_of": [], "set_default_provider": {},
                           "model_efforts": [], "fit_effort": [], "sync_catalog": None}
    for case in CONFIG_CASES:
        home, work = scratch(case.get("settings"), case.get("models"))
        cfg = session.new_config(work, interactive=bool(case.get("interactive")), overrides=case.get("overrides"))
        out["new_config"][case["name"]] = Names().norm(cfg, [(str(work), "<WORK>"), (str(home), "<HOME>")])
        shutil.rmtree(home.parent, ignore_errors=True)
    for case in SERVICE_CASES:
        home, _ = scratch({}, None)
        env_before = dict(os.environ)
        os.environ.update(case.get("env") or {})
        try:
            got: Any = session.service_settings(case["service"], case.get("places"), case.get("model"))
            places = session.service_places(case["service"])
        except ValueError as exc:
            got, places = {"error": str(exc)}, None
        os.environ.clear()
        os.environ.update(env_before)
        out["service_settings"].append({**case, "result": got, "offered": places})
        shutil.rmtree(home.parent, ignore_errors=True)
    for provider, base in SERVICE_OF_CASES:
        out["service_of"].append({"provider": provider, "api_base": base, "result": session.service_of(provider, base)})
    for seq in DEFAULT_SEQUENCES:
        home, work = scratch(seq["settings"], None)
        names = Names()
        steps = []
        for provider, extra in seq["steps"]:
            dropped = session.set_default_provider(provider, extra)
            steps.append({"dropped": dropped,
                          "settings": names.norm(json.loads((home / "config.json").read_text(encoding="utf-8")),
                                                 [(str(home), "<HOME>")])})
        out["set_default_provider"][seq["name"]] = steps
        shutil.rmtree(home.parent, ignore_errors=True)
    for cfg, model in EFFORT_CASES:
        home, _ = scratch({}, None)
        out["model_efforts"].append({"config": cfg, "model": model, "result": session.model_efforts(cfg, model)})
        shutil.rmtree(home.parent, ignore_errors=True)
    for effort, efforts in FIT_CASES:
        out["fit_effort"].append({"effort": effort, "efforts": efforts, "result": session.fit_effort(effort, efforts)})
    # the catalog sync, served from a file: the same JSON the network would give
    home, _ = scratch({}, {"models": {"keep-me": {"context_window": 5}}, "efforts": {"old": {"m": "low"}}})
    import freehand.runtime.auth as auth
    real = auth.get_json
    auth.get_json = lambda url, token=None, timeout=60: CATALOG
    try:
        n = session.sync_catalog("https://catalog.example/api.json")
    finally:
        auth.get_json = real
    models = json.loads((home / "models.json").read_text(encoding="utf-8"))
    out["sync_catalog"] = {"catalog": CATALOG, "updated": n, "models_json": Names().norm(models, [])}
    # and what context_window / model_efforts read from it afterwards
    out["after_sync"] = {"context_window": {m: session.context_window(m) for m in
                                            ("gpt-test-1", "vendor/gpt-test-1", "claude-test-9", "keep-me", "thing")},
                         "efforts": [session.model_efforts({"api_base": "https://api.openai.com/v1"}, "gpt-test-1"),
                                     session.model_efforts({"api_base": "https://api.anthropic.com"}, "claude-test-9"),
                                     session.model_efforts({"api_base": "https://api.openai.com/v1"}, "plain-1")]}
    shutil.rmtree(home.parent, ignore_errors=True)
    os.environ.clear()
    os.environ.update(keep)
    target = SPEC / "config" / "fixture.json"
    target.parent.mkdir(exist_ok=True)
    target.write_text(json.dumps(out, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"ok   {len(out['new_config'])} configs, {len(out['service_settings'])} services, "
          f"{len(out['set_default_provider'])} default sequences, catalog {out['sync_catalog']['updated']} entries")
    return 0


if __name__ == "__main__":
    sys.exit(main())
