# Conformance suite, 2026-12-09: ollama-qwen3-4b-gpu

RTX 4060 laptop GPU, Windows 11. Ollama 0.33.3 with our Qwen3-4B-Q4_K_M GGUF imported (num_ctx 16384, num_thread 4; template and the tools capability detected from the GGUF), the server's default sampling, thinking on. Meant as a CPU run, but Ollama's Vulkan backend offloaded all 37 layers: `CUDA_VISIBLE_DEVICES=-1` does not stop it.

Model: qwen3-4b-eh  
Via: openai-chat at http://127.0.0.1:11434/v1

| check | verdict | turns | tool calls | tokens in / out | seconds | why |
|---|---|---:|---:|---:|---:|---|
| tool_call | pass | 2 | 1 | 1,838 / 1,085 | 41.4 |  |
| answers_without_tools | pass | 1 | 0 | 872 / 114 | 1.9 |  |
| writes_file | pass | 2 | 1 | 1,832 / 487 | 7.8 |  |
| recovers | pass | 2 | 1 | 1,883 / 1,149 | 17.3 |  |
| fixes_bug | pass | 2 | 1 | 1,921 / 4,063 | 62.6 |  |
| multi_step | pass | 2 | 1 | 1,904 / 966 | 14.6 |  |
| bounds_time | pass | 2 | 1 | 1,874 / 992 | 24.8 |  |

7 of 7 passed, 170 s in all.
