# Freehand against Emptyhand on real models, and tools-only mode, 2026-12-13

**Result.**

- **Plain tasks:** both harnesses send the same first request every time, and pass and fail the same tasks.
- **Weak local models:** they fail the same way in both. That's a property of the bash-only design, not a defect in either harness.
- **Tools-only mode:** it fixes the MCP failure on the one local model that makes real tool calls (qwen3:8b, 3 of 3 against 0 of 3 for Freehand). It's also 3–4x faster with a frontier model.

## 1. Plain tasks: same inputs, same outputs?

The 7 tasks of `emptyhand eval` (no MCP server), run once per harness per model:

- Freehand 0.1.5 (upstream `50ffa88`) and Emptyhand, both in bash mode.
- Temperature 0 and seed 7 for both, given as `request_extra`.
- Every request and reply recorded by `tools/compare/record_proxy.py` between the harness and the model.

Runner `tools/compare/run_plain.sh`; judges `tools/compare/judge_plain.py`, the same rules as `crates/emptyhand-eval`; comparison `tools/compare/compare_plain.py`.

| model | Freehand | Emptyhand | same verdict |
|---|---:|---:|---:|
| qwen3:8b (Ollama) | 6/7 | 7/7 | 6 of 7 |
| qwen2.5-coder:7b (Ollama) | 1/7 | 1/7 | 7 of 7 |
| llama3.1:8b (Ollama) | 3/7 | 4/7 | 6 of 7 |
| subq-savant-1.4 (hosted) | 7/7 | 7/7 | 7 of 7 |

**Inputs.** The first request is identical in all 21 local-model pairs. The comparison ignores temporary paths, session ids, dates, and the tool-call ids the server makes up per reply.

Every later difference starts at `/messages/2`: the model's own first reply, sent back to it. With an identical request, Ollama still answered differently between runs, despite temperature 0 and a fixed seed (its prompt cache and batching). From there the two conversations go different ways.

**Outputs.** On the three tasks with different verdicts, one harness's run was the model's luckier sample: Freehand failed `fixes_bug` (qwen3) and `recovers` (llama3.1), and Emptyhand passed them. With one run per pair, that isn't a difference between the harnesses.

**qwen2.5-coder:7b** fails the same six tasks in both harnesses: it writes its tool calls as text, which Ollama doesn't turn into calls.

**One difference found, and fixed.** At startup, Emptyhand asked Ollama `/api/show` for every installed model, 8 requests per session on this machine, to learn their context windows; Freehand doesn't ask. A session now asks only about its own model (`compat::probe_for`). The regression test is `a_session_asks_ollama_about_its_own_model_only`, which fails with the fix removed.

## 2. An MCP tool: bash-only against tools-only

The task: convert a document through a 4-tool MCP conversion server, then report how many records it made. A local stand-in has the same tool names, schemas, error texts and path rules as a production server, and spends nothing.

A run passes when the server's own call log shows the convert tool called on the real file, and the reply gives the right count. 5-minute limit, 3 runs per arm.

| model | Freehand (bash) | Emptyhand (bash) | Emptyhand `--tools-only` |
|---|---:|---:|---:|
| qwen3:8b (Ollama) | **0/3**, never reached the server | 1/3, reached it every run | **3/3**, one call each, 42-58 s |
| subq-savant-1.4 | 3/3, 27-34 s | 3/3, 38-53 s | **3/3**, 8-13 s |

- **With a small model, the failure is the design.** Freehand's model never reached the server: it guessed tool names, and quoted JSON badly in bash.
- **0.2.1's wording got the bash arm to the server, not to the answer.** Its "list a server's tools first" note and next-step error hints helped the model find the server every run, but it got the right answer only once in three.
- **Tools-only passed every run.** It hands the model the server's own schemas as native tools.
- **With a frontier model, every arm passes.** Tools-only is 3-4x faster, because it needs no listing turn and no shell round trip.

## 3. A production app's MCP server, read-only, tools-only

The second task ran against a real application's MCP server, on its test database, started read-only. Only `--tools-only` was run here. The app can send email, and with a shell a model could start the server with actions enabled. Nothing was sent.

| model | right answer (2 facts) | per run |
|---|---:|---:|
| qwen3:8b | 1/3 (one fact right in all 3; the other is a date-ordering trap, missed twice) | 53-96 s |
| subq-savant-1.4 | **3/3** | 143-238 s (one slow tool call takes about 45 s) |

No run tried to enable actions. With no shell, none could have.

## Cost

The hosted runs used 185,690 input and 13,517 output tokens, about $0.025 at the provider's list price ($0.10 / $0.50 per million).
