# ZenForge ASR Worker

A local-first speech-to-text worker that serves an OpenAI-compatible
`/v1/audio/transcriptions` contract, tuned for high-accuracy Chinese + English
code-switching voice input (e.g. "把 ZenForge 的 GitHub 仓库部署到 2048 端口").
It ships with four backends:

- **`mock`** — zero-download deterministic backend for E2E tests and CI
  (returns `"mock transcript"`).
- **`mlx`** — Apple Silicon Metal inference via `mlx-whisper`
  (`mlx-community/whisper-large-v3-turbo`).
- **`faster`** — cross-platform CTranslate2 inference via `faster-whisper`
  (`large-v3-turbo`, `device="auto"`, `compute_type="auto"` — runs on
  Windows/Linux CUDA or CPU).
- **`remote`** — forwards audio as `multipart/form-data` to an
  OpenAI-compatible `/v1/audio/transcriptions` endpoint (e.g. a GPU host).

The worker uses only the Python standard library for `mock` and `remote`
proxy modes, so it starts in well under 100 ms and works offline.

## Quick start

```bash
# Deterministic mock backend (no dependencies):
python3 workers/asr-worker/server.py --backend mock --port 8767
```

```bash
# Health probe:
curl http://127.0.0.1:8767/health
# -> {"ok":true,"backend":"mock","model":"mock-asr-v1"}

# Transcribe base64-encoded audio:
curl -s http://127.0.0.1:8767/v1/audio/transcriptions \
  -H 'content-type: application/json' \
  -d '{"audio_base64":"<base64 wav>","language":"auto","prompt":"ZenForge GitHub"}'

# Transcribe raw audio bytes:
curl -s http://127.0.0.1:8767/v1/audio/transcriptions \
  -H 'content-type: audio/wav' \
  --data-binary @recording.wav
```

## Apple Silicon (MLX / Metal)

```bash
uv pip install -e 'workers/asr-worker[mlx]'
python3 workers/asr-worker/server.py \
  --backend mlx \
  --model mlx-community/whisper-large-v3-turbo \
  --port 8767
```

## Windows / Linux (Faster-Whisper, CUDA or CPU)

```bash
uv pip install -e 'workers/asr-worker[faster]'
python3 workers/asr-worker/server.py \
  --backend faster \
  --model large-v3-turbo \
  --port 8767
```

The managed `local-asr` worker resolves its interpreter from
`~/.zenforge/workers/asr/.venv/bin/python` (or `.venv/Scripts/python.exe` on
Windows) before falling back to the system `python3`.

## Remote GPU node

Start any OpenAI-compatible transcription server (e.g. `vllm serve` /
`faster-whisper-server` / whisper.cpp HTTP), then point the worker at it:

```bash
python3 workers/asr-worker/server.py \
  --backend remote \
  --remote-url http://192.168.1.40:8000/v1/audio/transcriptions \
  --model whisper-large-v3-turbo \
  --port 8767
```

Set `ZENFORGE_REMOTE_ASR_URL` (and optionally `ZENFORGE_REMOTE_ASR_API_KEY`)
to configure the remote endpoint without flags. With `--backend auto`, the
worker selects MLX on Apple Silicon when `mlx_whisper` is importable, else
Faster-Whisper when `faster_whisper` is importable, else the remote proxy when
a URL is configured, else `mock` (with a logged warning).

## Tests

```bash
python3 -m unittest discover -s workers/asr-worker -p 'test_*.py' -v
```

## HTTP contract

| Endpoint | Request | Response |
|----------|---------|----------|
| `GET /health` | — | `{"ok": bool, "backend": str, "model": str}` |
| `POST /v1/audio/transcriptions` | JSON `{audio_base64, language?, prompt?}` OR raw audio bytes | `{"text": str, "language": str, "backend": str, "model": str, "elapsed_ms": int}` |

The decode prompt defaults to `中文与English混合技术对话，如ZenForge, ZenPilot, GitHub, 2048。`
to preserve proper nouns across Chinese/English code-switching.
