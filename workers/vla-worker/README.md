# ZenForge VLA Worker

A dual-backend Python inference worker that implements `zf-computer-use`'s
HTTP contract (`GET /health`, `POST /predict`). It ships with three backends:

- **`mock`** — zero-download deterministic backend for E2E tests and CI.
- **`mlx`** — Apple Silicon Metal inference via `mlx-vlm` (`Qwen2.5-VL`, `UI-TARS`).
- **`vllm`** — NVIDIA CUDA / remote OpenAI-compatible vision server.

The worker uses only the Python standard library for `mock` and `vllm` proxy
modes, so it starts in well under 100 ms and works offline.

## Quick start

```bash
# Deterministic mock backend (no dependencies):
python3 workers/vla-worker/server.py --backend mock --port 8765
```

```bash
# Health probe:
curl http://127.0.0.1:8765/health
# -> {"ok":true,"model_version":"mock:mock-vla-v1","backend":"mock","ready":true}
```

## Apple Silicon (MLX / Metal)

```bash
uv pip install -e 'workers/vla-worker[mlx]'
python3 workers/vla-worker/server.py \
  --backend mlx \
  --model mlx-community/Qwen2.5-VL-7B-Instruct-4bit \
  --port 8765
```

Pass `--model mlx-community/UI-TARS-1.5-7B-4bit` to switch models.

## NVIDIA CUDA / remote node (vLLM)

Start any OpenAI-compatible vision server (e.g. `vllm serve Qwen/Qwen2.5-VL-7B-Instruct`),
then point the worker at it:

```bash
python3 workers/vla-worker/server.py \
  --backend vllm \
  --vllm-url http://127.0.0.1:8000/v1/chat/completions \
  --model Qwen/Qwen2.5-VL-7B-Instruct \
  --port 8765
```

Set `ZENFORGE_VLLM_URL` (and optionally `ZENFORGE_VLLM_API_KEY`) to use the
remote node without flags. With `--backend auto`, the worker selects MLX when
`mlx_vlm` is importable on Apple Silicon, else vLLM when a URL is configured,
else `mock` (with a logged warning).

## Authentication

Pass `--bearer-token <token>` (or set it in the Rust `WorkerManager`) to require
`Authorization: Bearer <token>` on every request.

## Tests

```bash
python3 -m unittest discover -s workers/vla-worker -v
```

## HTTP contract

Matches `crates/zf-computer-use/src/vla.rs` exactly:

| Endpoint | Request | Response |
|----------|---------|----------|
| `GET /health` | — | `{"ok": bool, "model_version": str, "backend": str, "ready": bool}` |
| `POST /predict` | `VlaPredictRequest` | `{"session_id": str, "frame_seq": u64, "deadline_ms": u64, "status": str, "steps": [{"x": i32, "y": i32, "gesture": str, "hold_ms": u64}]}` |

Valid `status` values are `running`, `done`, and `impossible`. Gesture names are
`move`, `click`, `hold`, `release`, and `scroll`; unrecognized model output is
normalized to `move`.
