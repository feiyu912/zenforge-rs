# ZenForge VLM Worker

A managed vision-language-model worker that serves the OpenAI-compatible
`/v1/chat/completions` contract consumed by `zf-computer-use`'s HTTP
perception and policy backends (`crates/zf-computer-use/src/http_vlm.rs`).
It ships with three backends:

- **`mock`** — zero-download deterministic backend for E2E tests and CI.
- **`mlx`** — Apple Silicon Metal inference via `mlx-vlm`
  (`mlx-community/Qwen2.5-VL-7B-Instruct-4bit`).
- **`remote`** — forwards chat completions to a remote OpenAI-compatible
  vLLM / Ollama endpoint (e.g. an RTX 5070 Ti node).

The worker uses only the Python standard library for `mock` and `remote`
proxy modes, so it starts in well under 100 ms and works offline.

## Quick start

```bash
# Deterministic mock backend (no dependencies):
python3 workers/vlm-worker/server.py --backend mock --port 8766
```

```bash
# Health probe:
curl http://127.0.0.1:8766/health
# -> {"ok":true,"backend":"mock","model":"mock-vlm-v1","status":"ready"}

# Vision chat completion:
curl -s http://127.0.0.1:8766/v1/chat/completions \
  -H 'content-type: application/json' \
  -d '{"model":"mock-vlm-v1","messages":[{"role":"system","content":"You are the perception stage..."},{"role":"user","content":[{"type":"text","text":"Goal: open settings"},{"type":"image_url","image_url":{"url":"data:image/png;base64,..."}}]}]}'
```

## Apple Silicon (MLX / Metal)

```bash
uv pip install -e 'workers/vlm-worker[mlx]'
python3 workers/vlm-worker/server.py \
  --backend mlx \
  --model mlx-community/Qwen2.5-VL-7B-Instruct-4bit \
  --port 8766
```

## Remote NVIDIA node (vLLM / Ollama)

Start any OpenAI-compatible vision server (e.g. `vllm serve Qwen/Qwen2.5-VL-7B-Instruct`),
then point the worker at it:

```bash
python3 workers/vlm-worker/server.py \
  --backend remote \
  --remote-url http://192.168.1.40:8000/v1/chat/completions \
  --model Qwen/Qwen2.5-VL-7B-Instruct \
  --port 8766
```

Set `ZENFORGE_REMOTE_VLM_URL` (and optionally `ZENFORGE_REMOTE_VLM_API_KEY`)
to configure the remote endpoint without flags. With `--backend auto`, the
worker selects MLX when `mlx_vlm` is importable on Apple Silicon, else the
remote proxy when a URL is configured, else `mock` (with a logged warning).

## Authentication

Pass `--bearer-token <token>` to require `Authorization: Bearer <token>` on
every request.

## Tests

```bash
python3 -m unittest discover -s workers/vlm-worker -p 'test_*.py' -v
```

## HTTP contract

| Endpoint | Request | Response |
|----------|---------|----------|
| `GET /health` | — | `{"ok": bool, "backend": str, "model": str, "status": "ready"}` |
| `POST /v1/chat/completions` | OpenAI chat body with `messages` (text + `image_url` data URLs) | OpenAI `chat.completion` with `choices[0].message.content` |

The `mock` backend inspects the system prompt to distinguish the perception
stage (returns `{"summary", "elements", "structured"}` JSON) from the policy
stage (returns a rotating `click`/`move`/`done` policy JSON).
