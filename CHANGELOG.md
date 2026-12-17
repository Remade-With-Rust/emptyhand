# Changelog

Emptyhand follows semantic versioning. Below 1.0, a minor release (0.x) may change the command line, the session
format or a crate's API; a patch release (0.x.y) does not.

## 0.5.1 — 2026-12-16

### Fixed

- **A busy service is waited for.** A 429 whose error type is `rate_limit_error` is now retried even when the service
  adds a code of its own. Before, such a refusal without a `Retry-After` header ended the run.
- A rate limit that names no time is waited out for 4, 8, 16, 32 and 60 seconds, about two minutes with the default
  five retries. Before, the waits came to about 6 seconds. `stream_max_retries` and `retry_budget_s` still set the
  limit, 0 retries still means none, and an account out of credit is still not retried.

## 0.5.0 — 2026-12-16

### Added

- **The agent as a library.** `Agent::in_memory(provider, cfg, prompt)` runs a session inside another program, with
  the program's own provider and tools. It reads and writes no file, reads no environment variable, and has no
  shell. `items`, `meta`, the observer and cancelling work as usual.
- **A tool can end the run.** A host's tool returns `ToolReply::Final(text)`, and `run_turn` returns
  (`finished_by_tool`, text) without another model call. The reply's remaining calls are not run, and each gets a
  result saying so.
- `emptyhand-core` and `emptyhand-providers` have a `tls` feature, on by default. Without it no C is built: TLS
  (rustls on aws-lc) was the only part that needed a compiler.

### Changed

- **Breaking for `ToolHost` implementors:** `call` returns `Option<ToolReply>` instead of `Option<String>`. A text
  result is `Some(text.into())`.
- The crash switch the kill-at-any-point test uses (`EMPTYHAND_CRASH_AT`) is compiled in only with the new `faults`
  feature. No environment variable can end a normal build.
- The regex engine, `rusty_expressions`, goes from 0.2.6 to 0.2.7. Results are unchanged.

## 0.4.1 — 2026-12-13

A documentation release: the corrected results below, on crates.io as well. No code change.

### Corrected

- The bash-mode results quoted for 0.3.0 and 0.4.0 ("0/3 to 2/3", "1/3 to 3/3") were wrong. The notes test server
  kept its notes in memory, and bash mode starts a server process per call, so its count was always 0. With a
  file-backed server, bash mode passes 10/10 on that task. Hybrid's edge there is speed (about 10 s against
  19–79 s), not success. See the correction in
  [docs/evals/2026-12-13-mylodon-pairing.md](docs/evals/2026-12-13-mylodon-pairing.md).
- `tools/compare/model_server_check.sh` names every mode (bash passes `--no-mcp-native`, since sessions with MCP
  servers are hybrid by default). Its notes server keeps its notebook in a file, and a run passes only if the
  notebook holds what the reply claims.

## 0.4.0 — 2026-12-13

### Added

- **Hybrid sessions, the default once MCP servers are set up** (`--no-mcp-native`, or `"mcp_native": false` in
  the settings, keeps MCP behind bash). Bash, and beside it every MCP
  server's tool as the model's own function tool (`<server>__<tool>`, with the server's schema). Each MCP call is a
  structured call, which a server with constrained tool calls (Mylodon) holds to the tool's schema. Bash stays
  available for everything else. On a 4B model through Mylodon, an MCP task went from 1/3 (bash) to 3/3 in about
  10 s ([docs/evals/2026-12-13-mylodon-pairing.md](docs/evals/2026-12-13-mylodon-pairing.md)).
- **Outcome labels for training.** `trace export` rows carry `meta.outcome` (`pass`, `fail` or `unknown`), so a
  trainer can leave out failed sessions. `emptyhand eval` records each check's verdict as its session's outcome, and
  `emptyhand sessions mark ID pass|fail [--why TEXT]` records a person's.
- When a model server reports a tool it cannot hold to its schema (`mylodon serve`'s `tools_loose`), the session's
  log says so once for that tool.

## 0.3.0 — 2026-12-13

### Added

- **Tools-only sessions** (`--tools-only`, or `"tools_only": true` in the settings). The model has no shell. Its
  tools are the MCP servers' tools, offered directly as `<server>__<tool>` with each server's own schema. A server
  started read-only stays read-only, whatever the model asks for. Small models also stop guessing tool names and
  quoting JSON in bash: on a conversion task, qwen3:8b went from 0 of 3 to 3 of 3
  ([docs/evals/2026-12-13-freehand-vs-emptyhand.md](docs/evals/2026-12-13-freehand-vs-emptyhand.md)).

- **Mylodon pairing.** `mylodon serve` is recognised by its models list (`emptyhand models` says `mylodon`), and its
  context window is read from it. With Mylodon's tool-call grammar, a 4B model's MCP task goes from 0/3 to 2/3 in
  bash mode and stays 3/3 in tools-only ([docs/evals/2026-12-13-mylodon-pairing.md](docs/evals/2026-12-13-mylodon-pairing.md)).
- **A tool index in bash mode.** A session's first message lists each MCP server's tools, one line each (name,
  arguments, first line of the description), so the model doesn't spend a turn on `mcp tools` before its first
  call. Full schemas stay behind `mcp tools`.
- **Help after a failed `mcp call`.** The tool's arguments and a call to copy, or, for a tool that doesn't exist,
  the server's nearest tool names.
- `tools/compare/model_server_check.sh`: the release check for a model server (what Emptyhand sees, the tool-use
  suite, an MCP task in bash and tools-only modes), with a small notes MCP server for it.

### Fixed

- A session on Ollama asks `/api/show` about its own model only. It asked about every installed model on every
  start.

## 0.2.1 — 2026-12-12

From the first trials against production MCP servers and a local model server.

### Fixed

- `emptyhand mcp tools NAME TOOL --json` prints that one tool. It printed every tool, so a script taking the first
  element read the wrong tool's schema.
- `--help` on any `mcp` subcommand prints the `mcp` usage instead of being read as a server name.
- A context-full error worded "the context is full ... the context holds N" (HTTP 400, no error code) is recognised
  as a context overflow, so the session compacts instead of stopping.

### Changed

- An HTTP 401 with an empty body reports the server's `WWW-Authenticate` header, so the model can see what credential
  is wanted.
- A failed `mcp call` (arguments that are not a JSON object, or a call the server refuses) ends with the command
  that lists the server's tools and their arguments.
- The note a session gets about its MCP servers says to list a server's tools before calling one, and to pass long
  arguments on standard input (`mcp call <server> <tool> - < args.json`): a command line has a length limit (about
  32 KB on Windows).

## 0.2.0 — 2026-12-12

### Security

Upgrade from 0.1.0. Each fix carries a regression test that fails with the fix removed. The findings are in
[docs/security/use-protection-please.md](docs/security/use-protection-please.md).

- **F-07:** an exported or replayed session reads a command's output file only from inside its own `log/outputs`.
  A crafted journal can no longer make `sessions export`, the history view or the terminal interface read a file
  elsewhere on the machine.
- **F-08:** copying a session (fork, branch, import) copies regular files and folders only, and never follows a
  link out of the session.
- **F-09:** the web interface's live event stream has its own ticket, issued per session. An asset ticket, such as
  one inside a copied image link, no longer opens the conversation stream.
- **F-10:** the web server's state file, which holds its token, is written private (0600, in a 0700 folder on Unix)
  from the moment it exists. The browser is opened with a one-use login that expires in 120 s, never with the token
  itself.
- **F-11:** before the client sends its token to a background server, the server must prove it holds the token
  (HMAC-SHA256 over a fresh nonce, `GET /api/prove`). A process that takes the port no longer receives the token.
  An answer from that server is capped at 1 MB.

### Fixed

- The Anthropic Messages stream reader returns an error, instead of panicking, when a delta names a content block
  that is not a JSON object. Found by the fuzzer.

### Changed

- New dependency: `hmac` (RustCrypto), for F-11.

## 0.1.0 — 2026-12-10

First release: the terminal interface, headless mode, the web and desktop interface, MCP and ACP, sessions, model
evals, trace export, and the `emptyhand-runtime` container binary. Included the fixes for audit findings F-01 to
F-06 and bounded reads from every model and MCP server.
