[![crates.io](https://img.shields.io/crates/v/emptyhand-cli.svg)](https://crates.io/crates/emptyhand-cli)
[![docs.rs](https://img.shields.io/docsrs/emptyhand-core)](https://docs.rs/emptyhand-core)
[![CI](https://github.com/Remade-With-Rust/emptyhand/actions/workflows/ci.yml/badge.svg)](https://github.com/Remade-With-Rust/emptyhand/actions)
[![license](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![remade with rust](https://img.shields.io/badge/remade--with--rust-portfolio-orange.svg)](https://github.com/Remade-With-Rust)

### In The Wild with 1,653 Active Installs
> [MATA Network](https://mata.network) is Emptyhand's primary production target. Emptyhand is the agent harness for
> its distributed cloud, where every user's data stays theirs. MATA runs on machines nobody owns centrally: Windows,
> macOS and Linux desktops and headless mesh nodes. Its users assume nothing they type leaves their device. A harness
> for MATA therefore can't need a Python or Node runtime on every node, phone home, or keep its history in plain
> files. Emptyhand meets those requirements:
>
> - **One static binary per platform.** A node needs nothing installed but the binary. `emptyhand-runtime` is a
>   static musl build for task containers.
> - **Local-first.** Sessions live on the user's machine, entry by entry, sealed with AES-256-GCM. There is no
>   telemetry and there are no third-party calls. Exports fetch nothing when opened.
> - **Any model, including the user's own.** Local models run on llama.cpp, Ollama, vLLM or mistral.rs.
>   Hosted APIs run under the user's own key. The user chooses the model, not the harness.
> - **Light enough to run many at once.** About 20 MB resident and 6 ms of harness time on a one-request task, so a
>   mesh node can host agents next to its real work.
> - **Training data the user owns.** `emptyhand trace export` turns a user's own sessions into fine-tuning rows on
>   their machine, so a model can be tuned on its own work without that work leaving.

# Emptyhand

## The agent harness that leaves the decisions to the model.

**One tool, one prompt, one binary.** Emptyhand gives a model three things:

- a `bash` tool whose timeout the model sets
- a short system prompt
- a transcript file the model edits to manage its own context

It adds no plan mode, no todo list, no sub-agents and no approval prompt. The model plans and the harness stays out
of the way.

It runs on native Windows, macOS and Linux: in the terminal, the browser, a desktop window, an editor, or headless
in a container. It needs no Python, no Node and no C toolchain.

```sh
cargo install emptyhand-cli        # the `emptyhand` binary
emptyhand "fix the failing test"
```

## Measured

Every number below can be reproduced from this repository. Each links to its method, its noise floor and its raw
results.

| what | result | evidence |
|---|---|---|
| **Harness overhead**: 62 scripted sessions, against the reference Python implementation of the same loop | **6.84x faster** wall time (geomean); faster in **620 of 620** paired runs (z = +24.9); **11.5x** less CPU; first model request **24.9x** sooner | [race](docs/evals/2026-12-11-race.md) |
| **Startup**: a one-request session | about **6 ms**, against about 165 ms | [race](docs/evals/2026-12-11-race.md) |
| **Memory**: peak resident | **20.7 MB**, against 33.8 MB | [race](docs/evals/2026-12-11-race.md) |
| **Conformance**: 98 recorded reference sessions, covering retries, stream cuts, context overflow, compaction, refusals, bad tool arguments and timeouts | **98 of 98** replay on every `cargo test`: the same requests, in the same key order, and the same statuses, transcripts and files | [spec](spec/README.md) |
| **Hostile input**: 26,300 malformed model streams, MCP and ACP frames and transcripts | **0 panics** and no allocation over 4 GB; a 512 MB line or body stops at about **64 MB** | [fuzz](docs/evals/2026-12-11-p8-fuzz.md) |
| **Local models**: a scripted tool-use suite through the real loop | Qwen3-4B passes on llama.cpp, Ollama and mistral.rs | [evals](docs/evals) |
| **MCP tools with a small local model**: a document-conversion task, qwen3:8b, 3 runs per arm | the reference harness, bash only: **0/3**; Emptyhand `--tools-only`: **3/3**, under a minute each | [comparison](docs/evals/2026-12-13-freehand-vs-emptyhand.md) |
| **With Mylodon** (`mylodon serve`, Qwen3-4B), its tool-call grammar on | MCP task: bash mode 10/10 in 19–79 s; **hybrid (the default with MCP servers) 3/3 in ~10 s**; `--tools-only` 3/3; the tool-use suite 7/7 | [pairing](docs/evals/2026-12-13-mylodon-pairing.md) |

**Not measured yet: task success with frontier models.** Ten Terminal-Bench tasks on a local 8B model: neither
Emptyhand nor the reference harness solved any, with the same number of turns
([write-up](docs/evals/2026-12-11-p7-terminal-bench-qwen3-8b.md)). A first pair on a frontier model also scored 0 on
both. It showed that a fair frontier run needs a per-session token budget, so that's the next step
([write-up](docs/evals/2026-12-13-p7-frontier-pair.md)).

**How to read the speed numbers.** They measure the harness alone. On a long task the model's generation time
dominates, so the end-to-end gain is largest on short tasks, cold starts and many concurrent agents.

## Built for commercial use

- **Permissive MIT licence.** No GPL and no LGPL anywhere in the dependency tree; `cargo deny` checks this in CI.
- **Pure Rust.** Storage, regex, JSON and allocation come from the Remade With Rust stack, so there is no SQLite, no
  Oniguruma and no OpenSSL.
- **Audited.** The code is audited against a 41-gate hardening standard. All eleven findings are fixed, and each fix
  has a regression test that fails when the fix is removed. The gates still open are listed in the
  [hardening status](#hardening-status) table below. Details in [Security](#security).
- **Deterministic evidence.** Conformance is checked request by request against recorded sessions. Speed is measured
  on whole processes, with pinned cores, alternating arms and a null arm. Every comparison names its harness in
  `tools/`.

> **Current release: `0.5.1`.** The command line and the session format are stable within 0.5. The release
> history is in [CHANGELOG.md](CHANGELOG.md).

## Security

**Emptyhand has no sandbox: it runs the commands a model chooses, with your permissions.** That is by design, since
an approval prompt on every command defeats an autonomous agent. For code or tasks you don't trust, run it in a
container or a virtual machine. If the model reads content you don't control (web pages, issues, files from
strangers), assume that content can run commands on your machine.

What it does defend against:

- **Opening a folder runs nothing from it.** Git runs with `core.fsmonitor` off. Scripts, hooks and MCP servers come
  from your settings, never from the project. `emptyhand trust --no` keeps a project's own instructions out of the
  prompt.
- **The web interface serves this machine only.** It listens on 127.0.0.1, checks the Host and Origin of every
  request, and requires a random per-start token, compared in constant time. The browser opens with a one-use login,
  never the token itself, and each route ticket is limited to one path.
- **The client checks the server before trusting it.** Before the client sends its token, a background server has to
  prove it holds the token with an HMAC over a fresh nonce.
- **Hostile servers get an error, not your memory.** Every line and body read from a model server or an MCP server
  has a size limit. Malformed input is an error, never a crash (fuzzed, see above).
- **Keys and sessions at rest** are sealed with AES-256-GCM in the local store. The token file is private from the
  moment it exists.
- **A session someone sends you cannot route your keys.** An imported session cannot point your key at another
  host. Exports read only the session's own files and never follow links out of it.

Threat model: [docs/threat-model.md](docs/threat-model.md) · audit and findings:
[docs/security](docs/security) · reports: [SECURITY.md](SECURITY.md) (private GitHub advisories).

## Install

```sh
cargo install emptyhand-cli                     # emptyhand
cargo install emptyhand-runtime                 # emptyhand-runtime: the headless loop, for task containers
```

On Windows, commands run in Git for Windows' bash, or in the bash named by `EMPTYHAND_BASH`.

| crate | what |
|---|---|
| [`emptyhand-cli`](https://crates.io/crates/emptyhand-cli) | the `emptyhand` binary: terminal, web, MCP, ACP, sessions, evals, trace export |
| [`emptyhand-runtime`](https://crates.io/crates/emptyhand-runtime) | the agent loop alone, as a static binary for task containers |
| [`emptyhand-core`](https://crates.io/crates/emptyhand-core) | the agent loop as a library: start here to embed Emptyhand |
| [`emptyhand-providers`](https://crates.io/crates/emptyhand-providers) | OpenAI Responses, Chat Completions and Anthropic Messages, streamed |
| [`emptyhand-api`](https://crates.io/crates/emptyhand-api) | the types every provider and the loop agree on |
| [`emptyhand-session`](https://crates.io/crates/emptyhand-session) | sessions: config, import and export, hooks, snapshots, training rows |
| [`emptyhand-store`](https://crates.io/crates/emptyhand-store) | the encrypted, entry-by-entry record of every session |
| [`emptyhand-control`](https://crates.io/crates/emptyhand-control) | the session controller, MCP client and ACP server |
| [`emptyhand-tui`](https://crates.io/crates/emptyhand-tui) | the interactive terminal interface |
| [`emptyhand-server`](https://crates.io/crates/emptyhand-server) | the local web server behind the browser and desktop interface |
| [`emptyhand-eval`](https://crates.io/crates/emptyhand-eval) | model profiles and the tool-use conformance suite |
| [`emptyhand-alloc`](https://crates.io/crates/emptyhand-alloc) | the allocator seam (`rusty_alloc`), chosen once in the binaries |

## Quick start

```sh
emptyhand                                  # an interactive session in this folder
emptyhand -c                               # continue the latest session here
emptyhand --resume ID [--fork]             # continue a chosen session, or a copy of it

emptyhand -p "fix the failing test"        # headless: activity on stderr, the final reply on stdout
emptyhand -p - < task.md                   # the task from standard input
emptyhand -p "..." --json                  # one JSON event per line, for pipelines
emptyhand -c -p "and now ..."              # the next message of the latest session here
```

Exit codes: 0 done, 1 error, 2 could not start, 130 interrupted.

**Models.** Emptyhand uses the OpenAI Responses API by default (`OPENAI_API_KEY`). It also speaks Anthropic
Messages, Bedrock, Azure, Vertex and OpenRouter (`emptyhand login SERVICE` seals a key in the local store), and any
OpenAI-compatible server:

```sh
emptyhand --provider openai-chat --api-base http://127.0.0.1:8080/v1 -p "..."   # llama-server, Ollama, vLLM, ...
emptyhand models --api-base http://127.0.0.1:8080/v1                            # what a server serves
```

**The browser and the desktop.** `emptyhand web` serves the interface to this machine and opens it in your browser.
It shows the conversations, the files each turn changed, undo and rewind, a Git panel, integrated terminals and
previews. A session started in the terminal continues in the browser, and the other way round.
`crates/emptyhand-desktop` is the same interface in its own window.

**Sessions.** `emptyhand sessions [--all]` lists them. `sessions export ID [--html] [-o FILE]` writes one as Markdown
or as a self-contained page.

**Tools and editors.**

- **MCP servers**: `emptyhand mcp add NAME -- COMMAND ARGS...` adds a process, `emptyhand mcp add NAME --url URL` a
  remote server. The model calls them from bash: `emptyhand mcp call NAME TOOL '{...}'`.
- **Editors**: `emptyhand acp` serves the Agent Client Protocol on stdin and stdout, for Zed and other editors.
- **Project instructions**: `emptyhand trust` decides whether this folder's `AGENTS.md` and skills are loaded.

**Qualify a model before you rely on it.** `emptyhand eval` runs a scripted suite through the real loop and prints a
verdict per check. It tests whether the model:

- calls `bash` with the required description
- ends its turn
- recovers from a failed command
- fixes a bug
- chains commands
- bounds a long-running command

**Tune a model on its own work.** Every model call is kept exactly as it was sent.
`emptyhand trace export [ID...|--here|--all] -o rows.jsonl` turns sessions into training rows in the chat format
that fine-tuning tools read. Nothing leaves the machine.

**In a container.** `emptyhand-runtime` runs the session directory named by `$EMPTYHAND_SESSION` (`prompt.md`,
`config.json`, `task.md`) and exits. The Terminal-Bench adapter is in `integrations/`.

## Architecture

```
crates/emptyhand-cli        the emptyhand binary                    (published)
crates/emptyhand-runtime    the headless loop, static               (published)
crates/emptyhand-core       the agent loop, model-visible text      (published)
crates/emptyhand-providers  model providers over HTTP and SSE       (published)
crates/emptyhand-api        shared types                            (published)
crates/emptyhand-session    sessions, import/export, trace export   (published)
crates/emptyhand-store      encrypted record (spacedb-store)        (published)
crates/emptyhand-control    controller, MCP client, ACP server      (published)
crates/emptyhand-tui        terminal interface                      (published)
crates/emptyhand-server     local web server, page embedded         (published)
crates/emptyhand-eval       model profiles and conformance suite    (published)
crates/emptyhand-alloc      allocator seam                          (published)
crates/emptyhand-web        the page, in Dioxus (own workspace)
crates/emptyhand-desktop    the desktop window (own workspace)
crates/emptyhand-testkit    scripted model server, PTY driver
crates/emptyhand-fuzz       the hostile-input instrument
spec/                       98 recorded reference sessions and their replay rules
docs/evals                  every measurement: method, noise floor, results
docs/security               the hardening audit and findings register
```

## Benchmarking

```sh
cargo test --workspace --release                                      # conformance: the 98 recorded sessions, and the rest
python3 tools/race/race.py --up REF --ours emptyhand-runtime          # harness overhead, paired; --null for the noise floor
cargo run -p emptyhand-fuzz --release -- WORKDIR 20000 --tier stream  # hostile input: stream, mcp, acp, transcript, --bombs
emptyhand eval --provider openai-chat --api-base URL                  # the tool-use suite, on a model you serve
```

## The Remade With Rust ecosystem

<!-- ORG BOILERPLATE — keep identical across repos -->

**Remade With Rust** is an initiative by **[Mata Network](https://www.mata.network/)**
to rebuild essential C and C++ tools in Rust — for the memory safety, the
predictable performance, and the freedom of a permissive license. Each project
is a reimplementation, not a fork: same wire protocols and file formats, new
code you can actually depend on.

We build the core to production grade and open-source it so the community can
extend it. No copyleft. No surprises. Just the tools we rely on, made faster and
safer.

| Project | What it is |
|---|---|
| 🎬 **[remade_ffmpeg_rs](https://github.com/Remade-With-Rust/remade_ffmpeg_rs)** | **Our FFmpeg alternative.** Drop-in `ffmpeg` and `ffprobe` binaries — demux → decode → filter → encode → mux, rebuilt as composable Rust crates with **zero GPL/LGPL**. Apache-2.0. `rusty_h264` is its H.264 codec. |
| 🧠 **[FFAI](https://github.com/Remade-With-Rust/FFAI)** | **Our sister project: media *for* AI.** "The AI media toolkit, remade with rust." Embedded ASR + TTS (**Mercury**), OCR (**Carmenta**) and vision-language captioning (**Argus**) behind an ffmpeg-style, swap-by-name architecture — no Python, no CUDA. MIT OR Apache-2.0. |
| 🌐 **[Mata Network](https://www.mata.network/)** | **The home page.** *"Stop sacrificing your privacy for convenience."* Sovereign, self-hostable privacy infrastructure — wallet & identity, password manager, contact manager, and a browser extension that stops information leaking as you browse. Remade With Rust is its open-source arm. |

→ All projects: **[github.com/Remade-With-Rust](https://github.com/Remade-With-Rust)**

<!-- /ORG BOILERPLATE -->

## License

MIT — see [LICENSE](LICENSE). Portions are derived from third-party MIT-licensed work; their notices are in
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

## About Mata Network

Emptyhand is part of the [remade-with-rust](https://github.com/remade-with-rust) portfolio from
[Mata Network](https://www.mata.network/): foundational software rebuilt in Rust, memory-safe by construction,
measured rather than asserted.

---

<!-- HARDENING-TABLE:BEGIN generated by use-protection-please — edit docs/plans/use-protection-please.md, not this block -->
## Hardening status

**Tier** critical-path · **Audited** 2026-12-10 (survey) · **v1.0.0 gates** 8/17 · [Full checklist](docs/security/use-protection-please.md)

`████████░░░░░░░░░░░░` **42%** &nbsp;·&nbsp; 17 Completed · 0 Scheduled · 23 Incomplete · 15 N/A

| Phase | ✅ Completed | 🗓 Scheduled | ⬜ Incomplete | · N/A |
|---|--:|--:|--:|--:|
| 0 — Threat modeling | 2 | 0 | 0 | 0 |
| 1 — Toolchain | 4 | 0 | 0 | 0 |
| 2 — Supply chain | 6 | 0 | 2 | 0 |
| 3 — Code level | 0 | 0 | 7 | 0 |
| 4 — Static analysis | 0 | 0 | 1 | 0 |
| 5 — Dynamic analysis | 0 | 0 | 3 | 0 |
| 6 — Fuzzing and properties | 0 | 0 | 4 | 0 |
| 7 — Formal verification | 0 | 0 | 0 | 1 |
| 8 — Build and binary | 0 | 0 | 2 | 0 |
| 9 — Runtime privilege | 0 | 0 | 1 | 0 |
| 10 — Cryptography | 2 | 0 | 1 | 0 |
| 11 — CI/CD, release, and operations | 3 | 0 | 2 | 0 |
| 12 — Compliance controls | 0 | 0 | 0 | 14 |
| **Total** | **17** | **0** | **23** | **15** |

**Architect** — [Tim Almond](https://github.com/Ttimmahlax)
<!-- HARDENING-TABLE:END -->
