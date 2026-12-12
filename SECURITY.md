# Security

## Reporting a vulnerability

Report it privately through GitHub: the repository's **Security** tab, then **Report a vulnerability**. Please don't
open a public issue for it. Say what you found, how to reproduce it, and what it lets someone do.

- **Acknowledgement** within 3 business days.
- **An assessment** (accepted or not, with a severity) within 10 business days.
- **A fix** for a High or Critical issue within 30 days of acceptance, released as a patch version and called out in
  [CHANGELOG.md](CHANGELOG.md).
- **Coordinated disclosure.** We publish a GitHub security advisory, with credit to the reporter unless they ask
  otherwise, when the fix is released, or 90 days after the report, whichever comes first. We can agree a different
  date with the reporter.

**Supported versions:** the latest 0.x minor release receives security fixes.

## What Emptyhand is, and is not

Emptyhand runs the commands a model chooses, **with your permissions and no sandbox**. There is no
approval prompt. Anything you can do in a terminal, the model can do. Run it in a container or a virtual machine for
code or tasks you do not trust. Treat a model you do not control, or a model reading content you do not control
(web pages, issues, files from strangers), as able to run commands on your machine.

What Emptyhand does defend:

- **Opening a folder runs nothing from it.** Git is run with `core.fsmonitor` off; scripts, hooks and MCP servers
  come from your settings, never from the project. A project's own `AGENTS.md` and skills are text in the prompt (they
  run nothing themselves, though a model may act on them); `emptyhand trust --no` leaves them out.
- **The web interface is for this machine only.** It listens on 127.0.0.1, checks the Host and Origin of every
  request (no DNS rebinding, no cross-site requests), requires a random per-start token compared in constant time,
  and bounds what a request may send.
- **A session someone sends you cannot route your keys.** An imported session's API address off this machine is
  replaced by the provider's own, with the provider's own key variable.
- **Hostile servers get an error, not your memory.** Every line and body read from a model server or an MCP server
  has a size limit; malformed streams, transcripts, MCP and ACP frames are errors, never crashes (`crates/emptyhand-fuzz`).
- **Keys at rest** are sealed with AES-256-GCM in the local store. `emptyhand status` shows which keys exist without
  showing them.
- **Exports** (`sessions export --html`) link only to web addresses and fetch nothing when opened.

What it does not: commands the model runs, and the MCP servers and hooks you configure, inherit your environment,
including API keys in it. Keep secrets you do not want a model to read out of the environment Emptyhand runs in.

The full audit, with every finding and its status, is in [docs/security](docs/security).
