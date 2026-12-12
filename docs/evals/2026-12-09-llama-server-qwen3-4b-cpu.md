# Conformance suite, 2026-12-09: llama-server-qwen3-4b-cpu

RTX 4060 laptop machine, CPU only (4 threads), Windows 11, Qwen3-4B-Q4_K_M, the server's default sampling, thinking on.

Model: Qwen3-4B-Q4_K_M.gguf  
Via: openai-chat at http://127.0.0.1:8093/v1

| check | verdict | turns | tool calls | tokens in / out | seconds | why |
|---|---|---:|---:|---:|---:|---|
| tool_call | pass | 2 | 1 | 1,859 / 644 | 78.4 |  |
| answers_without_tools | pass | 1 | 0 | 877 / 127 | 24.8 |  |
| writes_file | pass | 2 | 1 | 1,850 / 689 | 85.5 |  |
| recovers | pass | 2 | 1 | 1,897 / 761 | 100.9 |  |
| fixes_bug | FAIL | 7 | 6 | 9,211 / 18,098 | 2689.4 | bash add.sh 2 3 prints "-1" |
| multi_step | pass | 2 | 1 | 1,921 / 933 | 102.0 |  |
| bounds_time | pass | 2 | 1 | 1,892 / 910 | 102.1 |  |

6 of 7 passed, 3183 s in all.
