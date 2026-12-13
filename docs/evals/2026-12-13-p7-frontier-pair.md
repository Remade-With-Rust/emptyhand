# P7 with a frontier model: one pair, and why it stopped, 2026-12-13

**Result: not a verdict.** One Terminal-Bench task (`intrastat-meldung`, CPU-only set, seed 7) ran through both
harnesses on SubQ Savant 1.4 before the spending cap stopped the run. **Both scored 0.** P7 stays unmet.

| harness | reward | input tokens | output tokens | turns | final context |
|---|---:|---:|---:|---:|---:|
| Freehand 0.1.5 | 0 | 4,012,303 | 210,419 | 79 | 84k |
| Emptyhand (0.3.0 runtime) | 0 | 9,258,924 | 278,939 | 172 | 119k |

The Emptyhand session ran more than twice as many turns. With one task per arm, that is the model's path through
the task, not a property of either harness: the plain-task comparison shows both harnesses send identical requests.

**Why it cost so much.** The earlier local run (qwen3:8b on Ollama) was bounded by Ollama's 16k window, which ended
sessions. On a hosted model with a 4-million-token context, nothing bounds a session:

- `context_window` in the session config is only the number shown in the status line, not a cap.
- Compaction is off by default.

So every turn resent a history that grew past 80-120k tokens. One task cost 4-9 million input tokens, about
$0.40-0.95 at $0.10 per million.

**What a fair frontier P7 needs.**

- A real per-session budget for both arms. Compaction on, with a token threshold, or a turn limit.
- A spending watchdog that reads tokens while a task runs. Harbor writes them only when a task ends, so a cap
  checked on finished tasks overshoots by a whole task.
- A budget sized for 10 pairs at the bounded cost.

Runner: `tools/p7/pairs.sh` and `tools/p7/run.sh`. `AK_EXTRA` passes the same session settings to both arms.
