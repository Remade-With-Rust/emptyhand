# Conformance suite, 2026-12-09: mistralrs-qwen3-4b-cpu

RTX 4060 laptop machine, CPU only (4 threads; the GPU was busy with another job), Windows 11, Qwen3-4B-Q4_K_M, the server's default sampling, thinking on.

Model: default  
Via: openai-chat at http://127.0.0.1:8094/v1

| check | verdict | turns | tool calls | tokens in / out | seconds | why |
|---|---|---:|---:|---:|---:|---|
| tool_call | pass | 3 | 1 | 3,030 / 1,093 | 166.7 |  |
| answers_without_tools | pass | 1 | 0 | 982 / 89 | 27.0 |  |
| writes_file | pass | 2 | 1 | 2,047 / 695 | 97.5 |  |
| recovers | pass | 2 | 1 | 2,096 / 751 | 105.1 |  |
| fixes_bug | FAIL | 2 | 1 | 2,122 / 2,734 | 345.4 | bash add.sh 2 3 prints "-1" |
| multi_step | pass | 5 | 3 | 5,638 / 2,979 | 394.7 |  |
| bounds_time | pass | 2 | 1 | 2,085 / 1,102 | 157.6 |  |

6 of 7 passed, 1294 s in all.
