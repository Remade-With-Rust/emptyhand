# Emptyhand with Mylodon (`mylodon serve`), 2026-12-13

> **Correction, later on 2026-12-13.** Every *bash-mode* number on the notes task below is invalid. Bash mode starts
> a fresh MCP server process for each `emptyhand mcp call`, since Windows has no persistent servers. The test
> server kept its notes in memory, so `count_notes` always answered 0. "Failures" were the model reporting that 0
> honestly; "passes" were the model ignoring it. With the notes kept in a file and a judge that checks the notebook
> itself, see [the valid numbers](#corrected-the-valid-bash-mode-numbers) at the end. The hybrid and tools-only
> numbers stand: those modes hold one connection per session.

**Result.** On a 4B local model, Mylodon's tool-call grammar and Emptyhand 0.3.0's tool index together take an MCP
task in bash mode from 0/3 to 2/3. Tools-only mode passes 3/3 throughout, and the grammar makes it fast and steady.

**Setup.**
- Server: `mylodon serve`, Qwen3-4B-Q4_K_M, 4 sessions × 4096 positions.
- Tool grammar switched with `MYLODON_TOOL_GRAMMAR`.
- Check: `tools/compare/model_server_check.sh`.
  - The tool-use suite (`emptyhand eval`).
  - An MCP task, 3 runs per mode: "add a note saying alpha and a note saying beta, then tell me how many notes
    there are", against `tools/compare/fake_notes_mcp.py`. It passes when the server logged two `add_note` calls and
    the reply says 2.
- Baseline and grammar-on runs used the same Emptyhand binary (2474872). The last column is 0.3.0.

| | grammar off | grammar on | grammar on + Emptyhand 0.3.0 |
|---|---:|---:|---:|
| what Emptyhand sees | context 4,096 | context 4,096 | **`mylodon` server**, context 4,096 |
| tool-use suite | 7/7 | 6/7 | 7/7 |
| MCP task, bash mode | 0/3 | 1/3 | **2/3** |
| MCP task, `--tools-only` | 3/3, 19–215 s | 3/3, 12–16 s | 3/3, 12–27 s |

**Reading.**
- **Tools-only gains most from the grammar.** Under `tool_choice: "auto"`, a tool call the model starts is held to the
  tool's schema, so there are no retries on malformed calls.
- **Bash mode gains less from it.** The grammar only shapes the `bash` call itself; the MCP arguments inside the
  command string stay free text. 0.3.0's tool index, which lists each server's tools in the first message, carries the
  rest.
- **The suite's one miss with the grammar on** (`fixes_bug`) is the model, not the grammar: it varies run to run, and
  passed in the other two columns.

**The training loop.** Seven rows exported with `emptyhand trace export` from the grammar-off sessions load through
Mylodon's training loader. All 9 tool calls and their results are kept and trained.

## Hybrid mode (Emptyhand 0.4.0)

The same server, grammar on, with Emptyhand 0.4.0 at 72f3920. `--mcp-native` offers each MCP tool as the model's own
function tool next to `bash`.

| MCP task, 3 runs | result | per run |
|---|---:|---:|
| bash mode | 1/3 | 31–300 s (one timeout) |
| **hybrid** (`--mcp-native`) | **3/3** | **9–10 s** |
| `--tools-only` | 3/3 | 8–9 s |

The tool-use suite passed 7/7. Hybrid matches tools-only, and the model keeps the shell, so 0.4.0 makes hybrid the
default for sessions with MCP servers set up.

The runs' sessions were exported as 15 training rows (14 pass, 1 fail, via `meta.outcome`) for a LoRA trained on
Emptyhand's own sessions.

## Trained on its own sessions

Mylodon trained a LoRA (r=16, 2 epochs) on 21 outcome-labelled rows exported by `emptyhand trace export`: the
passes from these runs and from earlier sessions. The loader left out the one row marked `fail`.

The LoRA was merged and requantised to Q4_K_M. A control model built the same way, without the LoRA, separates the
training's effect from the requantising. Both use the grammar and Emptyhand 0.4.0.

| | control (no LoRA) | LoRA |
|---|---:|---:|
| tool-use suite | 7/7 | 7/7 |
| MCP task, bash mode | **0/3** | **2/3** |
| MCP task, hybrid | 3/3, 12–14 s | 3/3, 13–14 s |
| MCP task, `--tools-only` | 3/3, 7–12 s | 3/3, 11–12 s |

Two of the control's bash failures added both notes but never reported the count. The LoRA appears to have taught the
model to finish the task in the one mode where MCP calls are free text. The structured modes are already at the
ceiling. With 3 runs a mode this is a signal, not proof. It does show the loop works end to end: sessions become
labelled rows, rows become a LoRA, and the LoRA is served back to Emptyhand.

## Corrected: the valid bash-mode numbers

The same server, grammar on, with Emptyhand 0.4.0 (`--no-mcp-native`). The notes server keeps its notebook in a
file (`NOTES_FILE`). A run passes only if the notebook really holds the two notes and the reply says 2.

| bash mode, 10 runs | passed | per run |
|---|---:|---:|
| control (no LoRA) | **10/10** | 19–79 s |
| LoRA v1 | 9/10 | 22–173 s |

- **The model does this task fine in bash mode.** Hybrid's edge here is speed (about 10 s against 19–79 s), not
  success.
- **Hybrid stays the default** for three reasons:
  - it's faster;
  - its MCP calls are structured, so Mylodon's grammar holds them to their schemas;
  - it holds one connection per session, so a server that keeps state in memory keeps it. In bash mode on Windows
    such a server loses its state between calls, which is exactly what broke this test.
- **LoRA v1 shows no gain.** Part of its training data came from the invalid bash runs. The pipeline works (labelled
  rows, then a LoRA, then served); the data didn't. A useful retrain needs clean rows and a task where the base
  model isn't already at 10/10.
