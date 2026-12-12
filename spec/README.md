# spec: what "the same harness as Freehand" means, checked

Pinned upstream: microsoft/FreeHand v0.1.5, commit `50ffa8842478ff61982d1b2b543fe8486412566c` (2026-12-09).

| Gate | What | Where |
|---|---|---|
| P1 | Model-visible text byte-identical to upstream | `manifest.json` (SHA-256 per file) over `crates/emptyhand-core/text/`; `crates/emptyhand-core/tests/frozen.rs` |
| P2 | For a scripted session, the request bodies equal upstream's | `scenarios/*.json` (inputs), `fixtures/*.json` (upstream's record); `crates/emptyhand-core/tests/replay.rs` |
| P4 | Every return status and exit code | the same replay: each fixture carries status, exit code, summary, journal kinds, counters, transcript, files |

The fake model servers both sides run are specified in [FAKE.md](FAKE.md).

## Re-recording (when moving to a new upstream commit)

From a POSIX Python 3.9+ (WSL works), with an upstream checkout made with `core.autocrlf=false` (CRLF line endings
in prompt.md change the prompt the model sees):

```sh
python3 spec/record/extract_text.py <freehand> crates/emptyhand-core/text > spec/manifest.json
python3 spec/record/record.py <freehand>            # all scenarios; or name some
cargo test -p emptyhand-core --test replay         # EH_SCENARIO=name for one, EH_SHOW=1 to print Emptyhand's record
```

A changed hash in `manifest.json` is a change to what the model sees: it needs benchmark evidence (upstream's rule).
