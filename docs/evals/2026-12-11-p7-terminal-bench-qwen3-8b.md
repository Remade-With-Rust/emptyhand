# P7, paired: Freehand and Emptyhand on Terminal-Bench (CPU-only), qwen3:8b, 2026-12-11

**Result: 0 of 10 tasks solved on both arms.** That is the model's score, not the harnesses'. The model is a local 8B,
16k context. The run shows the two harnesses behave the same on real tasks. It cannot rank them, and it does not meet
P7 as written: P7 asks for a frontier model.

## Method

- Harbor 0.28 in WSL, dataset `terminal-bench/terminal-bench-cpu-only` (63 tasks), 10 drawn with seed 7
  (`tools/p7/pairs.sh /root/tb-cpu-tasks.txt 10 7`).
- Arms:
  - Freehand: upstream at `50ffa88`, through its own Harbor adapter.
  - Emptyhand: `emptyhand-runtime` (musl, release), built from the tree at `b4f7c26`. The commits since then touch
    only notices, CI and tests.
  - Both arms: `tools/p7/run.sh`, provider `openai-chat`.
- Model: `qwen3:8b` on Ollama (Windows, RTX 4060 Laptop 8 GB), one at a time. Settings: context 16384, flash
  attention, q8_0 KV cache, `NUM_PARALLEL=1`.
- Order: the arms alternate which goes first, task by task. Runs were serial; no two jobs shared the model.
- Pauses: the run stopped between jobs several times to give the GPU to other jobs. Each job ran
  with the card to itself.
- Freehand on bun-sourcemap-leak was run twice. The first attempt was stopped by hand at 30+ minutes, which was my
  error: the model was still answering. It was rerun, and only the rerun is counted. The stopped copy is kept in
  WSL at `/root/p7-hung-freehand-bun-sourcemap-leak`.
- Dollar figures in the logs come from a flat placeholder price and mean nothing.

## Per task

Turns are the harness's own count: model calls, retried empty replies included. Minutes are agent time.

| Task | F turns | E turns | F out tokens | E out tokens | F min | E min | F end ctx | E end ctx |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| bun-sourcemap-leak | 36 | 6 | 32,567 | 14,562 | 17.3 | 9.7 | 6,875 | 2,138 |
| cad-model | 10 | 6 | 8,207 | 3,976 | 13.6 | 9.4 | 15,824 | 1,928 |
| coq-block-bound | 4 | 2 | 3,760 | 2,232 | 3.6 | 3.2 | 1,262 | 1,054 |
| data-anonymization | 6 | 19 | 14,025 | 23,864 | 8.0 | 17.0 | 3,304 | 6,735 |
| gsea-proteomics | 4 | 10 | 4,319 | 12,644 | 5.0 | 10.0 | 16,366 | 16,282 |
| intrastat-meldung | 9 | 6 | 6,056 | 4,913 | 5.2 | 3.8 | 16,206 | 16,199 |
| mp-checkpoint-consolidation | 26 | 37 | 30,665 | 58,709 | 17.0 | 31.0 | 9,722 | 13,000 |
| pretrain-shard-corruption | 7 | 6 | 10,406 | 16,336 | 13.0 | 17.9 | 7,720 | 3,518 |
| shadow-relay | 4 | 12 | 2,618 | 15,224 | 10.3 | 10.8 | 748 | 6,594 |
| vpp-loss-divergence | 5 | 6 | 6,200 | 6,985 | 5.0 | 5.2 | 3,275 | 5,282 |
| **Total** | **111** | **110** | **118,823** | **159,445** | **98.0** | **118.0** | | |

All 20 jobs ended with status `done`, with no exception and reward 0.0.

## What it says

- **The loop is the same.** In every job the model ran one command per turn and ended with a text answer
  (commands = assistant turns − 1). The turn totals are 111 and 110.
- **Turn differences are the model, not the harness.** Emptyhand took more turns on 5 tasks and fewer on 5. A sign
  test on that split gives z = 0. The model samples at its default temperature, so the same task wanders a
  different way each run. One task runs 36 turns against 6 one way, another 19 against 6 the other way.
- **Time is the model's output.** Both arms produced about 1,200–1,350 output tokens a minute (F 1,213, E 1,351).
  Minutes follow tokens job by job. Emptyhand's extra 20 minutes are its extra 40k sampled tokens, mostly on
  mp-checkpoint-consolidation. The harness's own cost is invisible at this scale. Harness speed is measured by the
  corpus race (`tools/race/race.py`), not here.
- **The 8B model mostly gives up early.** Only 5 of 20 jobs ended near the 16k window. The rest stopped with a
  short answer well inside it.
- **Empty replies.** On data-anonymization, Emptyhand counted 19 turns for 15 answers: 4 empty replies were retried.
  This is upstream's rule (`agent.py:1793`, retry an empty reply, give up after 3 in a row, each retry is a turn),
  ported as-is (`emptyhand-core/src/agent.rs`).

## What would meet P7

The same 10 pairs, or more, on a frontier model through one proxy with real prices. This run was moved to a local
model when the hosted one ran out of credit. The model and the spend are the maintainers' decision. Expect a solve-rate
comparison to need more than 10 tasks before a difference of a task or two means anything.
