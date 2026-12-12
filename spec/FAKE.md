# The scripted fake model servers (gate P2)

Two implementations of one protocol: `spec/record/fake.py` (drives upstream Freehand when fixtures are
recorded) and `crates/emptyhand-testkit` (drives Emptyhand when they are replayed). They are test
infrastructure, not the subject: what P2 compares is what each harness *sends*. If the two fakes ever
answered differently, the requests after that answer would differ and the gate would fail, so a
divergence in the fakes cannot hide a divergence in the harness.

A scenario (`spec/scenarios/<name>.json`) is:

```json
{"provider": "openai-responses" | "openai-chat",
 "config": { ...merged over the base config... },
 "task": "text of task.md (default: Create hello.txt containing hello.\\n)",
 "env": {"NAME": "value"},
 "files": {"relative/path/in/work": "content"},
 "script": [entry, entry, ...]}
```

Base config (as upstream's `tests/fakes.py::make_session`): `api_base` = the fake's URL, `model` =
`fake`, `workdir` = the work dir, `bash_timeout_s` 20, `api_key_env` null, `pricing_per_token`
`{"input": 1e-5, "cached_input": 1e-6, "output": 5e-5}`, `provider` = the scenario's.

Request *k* (0-based, every POST counted, retries included) is answered by `script[k]`; past the end,
by a reply saying `script exhausted`. Every string in an entry has `<SESSION>` and `<WORK>` replaced
with the session and work directories in forward-slash form before it is used.

## Responses (`POST /responses`)

An entry is a list of output items (shorthand for `{"output": [...]}`) or an object:

| key | meaning |
|---|---|
| `output` | output items; each is an item, or `{"say": text}`, `{"call": {"name", "args"}}`, `{"call": {"name", "raw_args"}}`, `{"refusal": text}` |
| `status` | default `completed` |
| `incomplete_details` | copied into the response |
| `reasoning` | default true: a reasoning item `{"type": "reasoning", "id": "rs<k>", "summary": [], "encrypted_content": "enc<k>"}` is put first, as upstream's fake does |
| `usage` | default `{"input_tokens": 1000+k, "input_tokens_details": {"cached_tokens": 900}, "output_tokens": 50, "output_tokens_details": {"reasoning_tokens": 20}}` |
| `http_error` | answer with this status and `body` (JSON) and `headers` instead |
| `stream_error` | `{"code", "message"}`: when streaming, `response.created` then `response.failed` with that error; otherwise HTTP 200 `{"error": {...}}` |
| `cut` | when streaming, `response.created` then close the connection |

Items: `say` is `{"type": "message", "id": "msg1", "role": "assistant", "status": "completed",
"content": [{"type": "output_text", "text": text, "annotations": []}]}`; the n-th `call` of request k
is `{"type": "function_call", "id": "fc_<k>_<n>", "call_id": "call_<k>_<n>", "name", "arguments":
json.dumps(args)}` (or `raw_args` verbatim); `refusal` is a message whose one part is
`{"type": "refusal", "refusal": text}`.

The response is `{"id": "resp<k>", "status", "model": "fake", "output", "usage"}` (+ `incomplete_details`).
Streamed (request `stream` true) as upstream's fake: `response.created`; per item
`response.output_item.added`, a `response.output_text.delta` per text part of a message,
`response.output_item.done`; then `response.completed` (or `response.incomplete` when status is
incomplete) carrying the response with an empty output list. Each event is
`event: <type>\ndata: <json>\n\n`.

## Chat Completions (`POST /chat/completions`)

| key | meaning |
|---|---|
| `content` | assistant text |
| `tool_calls` | list of `{"name", "args"}` or `{"name", "raw_args"}`; the n-th has id `call_<k>_<n>` |
| `reasoning` | sent as `reasoning_content` |
| `finish` | default `tool_calls` when there are calls, else `stop` |
| `refusal` | sent as a `refusal` delta (or message field) |
| `usage` | default `{"prompt_tokens": 1000+k, "completion_tokens": 30, "prompt_tokens_details": {"cached_tokens": 800}, "completion_tokens_details": {"reasoning_tokens": 5}}` |
| `http_error`, `body`, `headers` | as for Responses |
| `cut` | send the first chunk, then close |

Streamed as upstream's `FakeChat`: a reasoning chunk, a content chunk (`role` + `content`), per call
a chunk with id, type, name and the first 5 characters of the arguments then a chunk with the rest,
a finish chunk, a usage chunk (`choices: []`, `usage`, `model`), then `data: [DONE]`. Not streamed:
one JSON body `{"model", "usage", "choices": [{"index": 0, "message", "finish_reason"}]}`.

## Normalisation (both sides, before comparing)

Paths: the session, work and temp directories become `<SESSION>`, `<WORK>`, `<TMP>` (native or
forward-slash form; a backslash after a placeholder becomes `/`). `(bash -lc) as <name> in the
workdir` becomes `as <USER> in`. `prompt_cache_key` becomes `<SID>`. `N.N min elapsed` becomes
`<T> min elapsed`. `[exit N, X.Xs]` becomes `[exit N, <D>s]`. A compaction archive's random suffix
(`compaction-NNNN-xxxxxxxx.json`) becomes `<ID>`. The product's own name in the one person-facing hint that
carries it, `` `freehand login` ``, becomes `` `emptyhand login` `` (a deliberate rename, not a behaviour change).

## Anthropic Messages (`POST /v1/messages?beta=true`)

An entry is a list of blocks (shorthand for `{"blocks": [...]}`) or an object:

| key | meaning |
|---|---|
| `blocks` | each `{"text": t}`, `{"thinking": t, "signature": s}`, `{"redacted": data}`, `{"call": {"name", "args"}}` or `{"call": {"name", "raw_args"}}` |
| `stop` | the stop reason; default `tool_use` when there is a call, else `end_turn` |
| `stop_details` | copied into `message_delta` |
| `usage` | default `{"input_tokens": 100+k, "cache_creation_input_tokens": 50, "cache_read_input_tokens": 850}` (`output_tokens` 1 in `message_start`, 40 in `message_delta`) |
| `http_error` | answer with this status and `body` and `headers` instead |
| `cut` | the stream ends after the blocks: no signature deltas, no `message_delta`, no `message_stop` (a dropped upstream behind a proxy, as upstream's `FakeAnthropic` cuts) |
| `stream_error` | after the blocks, an `error` event `{"type": "error", "error": ...}` |

The n-th call of request k is the `tool_use` block `toolu_<k>_<n>`; its input streams as two `input_json_delta` halves.
The message id is `msg_<k>` and its model is the request's. Events, each `event: <type>\ndata: <json>\n\n`, as upstream's
`tests/fake_providers.py` streams them: `message_start`, per block `content_block_start`, its deltas,
`content_block_stop`, then `message_delta` and `message_stop`.

## Responses over a WebSocket (mid-turn steering)

The Responses fake also accepts `GET /responses` with `Upgrade: websocket` (or answers it with the scenario's
`ws_refuse` status). Each `response.create` frame takes the next script entry, recorded with the path
`ws:/responses`; the reply is the same events the SSE route sends, one JSON text frame each. An entry may hold:
`{"output": [...], "hold": true, "continue": entry or null}` sends everything but the final event, then waits up to
10 s for a `response.steer`; on one it answers `response.steer.accepted`, sends the final event and, when `continue`
is not null, a continuation response (ids from `1000+k`). A scenario with `"steerable": true` marks the session as
one someone types into; `"steer": text` types that text as soon as the response is held. The record then carries
`steers`, the `response.steer` messages received.
