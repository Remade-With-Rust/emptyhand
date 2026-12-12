"""The screenshot scenes: what each server is given, and what the browser does before each picture.

A scene is {"theme", "settings", "files", "git", "edits", "script", "steps"}. `script` is the fake model's script
(spec/FAKE.md, Responses). Steps only touch the page through the DOM (ids and text), never a framework's globals,
so one scene drives upstream's page and ours alike:

    {"viewport": [w, h]}        {"send": text}         {"type": text}     {"key": "Enter" | "Escape" | ...}
    {"click": css}              {"click_text": [css, text]}               {"wait": css}
    {"wait_text": text}         {"idle": true}         {"sleep": s}       {"shot": name}
"""
from __future__ import annotations

MODELS = ["fake", "fake-mini", "fake-large"]

MARKDOWN = """# Release notes

The parser now **keeps** every byte it reads, and `--strict` turns warnings into errors.

## What changed

1. Line endings are kept as written
2. Tabs inside code blocks are no longer expanded
   - nested items still indent
3. A [link to the docs](https://example.com/docs) shows its address

| Option | Default | Meaning |
|---|---|---|
| `strict` | off | warnings become errors |
| `keep_bytes` | on | nothing is normalised |

```python
def parse(text: str) -> list[str]:
    # one entry per line, endings kept
    return text.splitlines(keepends=True)
```

> Quoted text keeps its own colour.

---

That is all for this release."""


def say(text):
    return [{"say": text}]


def bash(command, description, then=None):
    entry = [{"call": {"name": "bash", "args": {"command": command, "description": description}}}]
    return entry if then is None else entry + then


SCENES: dict[str, dict] = {
    "welcome-light": {"theme": "light", "steps": [{"sleep": 4}, {"shot": "welcome-light"}]},
    "welcome-dark": {"theme": "dark", "steps": [{"sleep": 4}, {"shot": "welcome-dark"}]},
    "chat-markdown": {
        "script": [say(MARKDOWN)],
        "steps": [{"sleep": 3}, {"send": "Write the release notes"}, {"wait_text": "That is all for this release"},
                  {"idle": True}, {"shot": "chat-markdown-light"}],
    },
    "chat-markdown-dark": {
        "theme": "dark",
        "script": [say(MARKDOWN)],
        "steps": [{"sleep": 3}, {"send": "Write the release notes"}, {"wait_text": "That is all for this release"},
                  {"idle": True}, {"shot": "chat-markdown-dark"}],
    },
    "chat-tools": {
        "files": {"notes.txt": "first line\nsecond line\n"},
        "script": [
            bash("ls -la && wc -l notes.txt", "List the folder"),
            bash("printf 'hello\\n' > hello.txt && cat hello.txt", "Create hello.txt"),
            bash("grep -n second notes.txt", "Find the second line"),
            say("Created `hello.txt` containing `hello`, and the second line of `notes.txt` is line 2."),
        ],
        "steps": [{"sleep": 3}, {"send": "Create hello.txt and look at notes.txt"},
                  {"wait_text": "Created hello.txt"}, {"idle": True}, {"shot": "chat-tools"}],
    },
    "sidebar-and-menus": {
        "script": [say("The first answer."), say("The second answer."), say("The third answer.")],
        "steps": [{"sleep": 3},
                  {"send": "First conversation about parsing"}, {"wait_text": "The first answer."}, {"idle": True},
                  {"click": "#new"}, {"sleep": 0.5},
                  {"send": "Second conversation about the release"}, {"wait_text": "The second answer."},
                  {"idle": True},
                  {"click": "#new"}, {"sleep": 0.5},
                  {"send": "Third conversation, a quick question"}, {"wait_text": "The third answer."},
                  {"idle": True}, {"shot": "sidebar"},
                  {"click": "#more"}, {"sleep": 0.5}, {"shot": "session-menu"}, {"key": "Escape"}, {"sleep": 0.3},
                  {"click": "#model"}, {"sleep": 1}, {"shot": "model-picker"}, {"key": "Escape"}, {"sleep": 0.3},
                  {"type": "/"}, {"sleep": 0.7}, {"shot": "slash-menu"}, {"key": "Escape"}, {"sleep": 0.3},
                  {"click": "#settings"}, {"sleep": 1}, {"shot": "settings"}],
    },
    "running": {
        "script": [bash("sleep 30", "Wait half a minute")],
        "steps": [{"sleep": 3}, {"send": "Wait for half a minute"}, {"wait_text": "Wait half a minute"},
                  {"sleep": 2}, {"shot": "running"}],
    },
    "narrow": {
        "script": [say(MARKDOWN)],
        "steps": [{"viewport": [420, 860]}, {"sleep": 3}, {"send": "Write the release notes"},
                  {"wait_text": "That is all for this release"}, {"idle": True}, {"shot": "narrow"}],
    },
    "workbench": {
        "git": True,
        "files": {"README.md": "# demo\n\nA small project.\n", "src/main.py": "print('hello')\n"},
        "script": [
            bash("printf 'print(\"hello, world\")\\n' > src/main.py && printf '# demo\\n\\nA small project.\\n\\n"
                 "Run it with python.\\n' > README.md", "Edit two files"),
            say("Changed the greeting in `src/main.py` and added a line to `README.md`."),
        ],
        "steps": [{"sleep": 3}, {"send": "Change the greeting and document how to run it"},
                  {"wait_text": "Changed the greeting"}, {"idle": True}, {"shot": "workbench-chat"},
                  {"click": ".chip.files"}, {"sleep": 1.5}, {"shot": "drawer-changes"},
                  {"click": "#drawer-close"}, {"sleep": 0.5},
                  {"click": "#settings"}, {"sleep": 1}, {"click": "button[data-tab=account]"}, {"sleep": 1.5}, {"shot": "settings-models"},
                  {"key": "Escape"}, {"sleep": 0.5}, {"click": "#settings"}, {"sleep": 1}, {"click": "button[data-tab=appearance]"},
                  {"sleep": 1}, {"shot": "settings-appearance"}],
    },
}
