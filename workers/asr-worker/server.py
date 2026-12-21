#!/usr/bin/env python3
"""ZenForge local-first ASR (speech-to-text) worker HTTP server.

Implements an OpenAI-compatible transcription contract consumed by
``zf-server``'s ``/voice/transcribe`` endpoint:

    GET  /health                    -> {"ok": bool, "backend": str, "model": str}
    POST /v1/audio/transcriptions   -> {"text", "language", "backend", "model", "elapsed_ms"}

The transcription route accepts EITHER a JSON body::

    {"audio_base64": "...", "language": "auto", "prompt": "..."}

or raw audio bytes (``audio/wav``, ``audio/webm``, ``application/octet-stream``).

The server itself is pure standard library, so ``mock`` and ``remote`` proxy
modes start in well under 100 ms even offline.
"""

from __future__ import annotations

import argparse
import base64
import binascii
import json
import logging
import signal
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any, Dict, Optional, Tuple
from urllib.parse import urlparse

from backends import (
    DEFAULT_FASTER_MODEL,
    DEFAULT_MLX_MODEL,
    DEFAULT_REMOTE_MODEL,
    DEFAULT_REMOTE_URL,
    AsrBackend,
    resolve_backend,
)

LOG = logging.getLogger("asr-worker")


class WorkerHTTPServer(ThreadingHTTPServer):
    """Threading HTTP server carrying the active ASR backend."""

    daemon_threads = True
    allow_reuse_address = True

    def __init__(self, server_address: Tuple[str, int], backend: AsrBackend) -> None:
        super().__init__(server_address, AsrRequestHandler)
        self.backend = backend


class AsrRequestHandler(BaseHTTPRequestHandler):
    server: WorkerHTTPServer
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt: str, *args: Any) -> None:
        LOG.debug("%s - %s", self.address_string(), fmt % args)

    def _send_json(self, status: int, payload: Dict[str, Any]) -> None:
        body = json.dumps(payload, separators=(",", ":")).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(body)

    def _read_body(self) -> bytes:
        try:
            length = int(self.headers.get("Content-Length") or 0)
        except ValueError:
            length = 0
        if length <= 0:
            return b""
        return self.rfile.read(length)

    def do_GET(self) -> None:  # noqa: N802
        path = urlparse(self.path).path.rstrip("/") or "/"
        if path == "/health":
            self._send_json(
                200,
                {
                    "ok": True,
                    "backend": self.server.backend.name,
                    "model": self.server.backend.model_name(),
                },
            )
            return
        self._send_json(404, {"error": "not found"})

    def do_POST(self) -> None:  # noqa: N802
        path = urlparse(self.path).path.rstrip("/") or "/"
        if path != "/v1/audio/transcriptions":
            self._send_json(404, {"error": "not found"})
            return
        content_type = (self.headers.get("Content-Type") or "").split(";")[0].strip().lower()
        raw = self._read_body()
        language: Optional[str] = None
        prompt: Optional[str] = None
        if content_type == "application/json" or raw.lstrip().startswith(b"{"):
            try:
                request = json.loads(raw.decode("utf-8")) if raw else {}
            except (json.JSONDecodeError, ValueError, UnicodeDecodeError) as error:
                self._send_json(400, {"error": f"invalid JSON body: {error}"})
                return
            if not isinstance(request, dict):
                self._send_json(400, {"error": "JSON body must be an object"})
                return
            encoded = request.get("audio_base64")
            if not isinstance(encoded, str) or not encoded.strip():
                self._send_json(400, {"error": "`audio_base64` is required"})
                return
            try:
                audio_bytes = base64.b64decode(encoded, validate=True)
            except (binascii.Error, ValueError) as error:
                self._send_json(400, {"error": f"invalid base64 audio: {error}"})
                return
            if isinstance(request.get("language"), str):
                language = request["language"]
            if isinstance(request.get("prompt"), str):
                prompt = request["prompt"]
        else:
            audio_bytes = raw
        if not audio_bytes:
            self._send_json(400, {"error": "empty audio payload"})
            return
        started = time.monotonic()
        try:
            result = self.server.backend.transcribe(audio_bytes, language=language, prompt=prompt)
        except Exception as error:  # noqa: BLE001 - surface inference failures as HTTP 500
            LOG.exception("transcription failed")
            self._send_json(500, {"error": str(error)})
            return
        result = dict(result)
        result["elapsed_ms"] = int((time.monotonic() - started) * 1000)
        self._send_json(200, result)


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="ZenForge local-first ASR worker")
    parser.add_argument("--host", default="127.0.0.1", help="Bind address (default 127.0.0.1)")
    parser.add_argument("--port", type=int, default=8767, help="Bind port (default 8767)")
    parser.add_argument(
        "--backend",
        default="auto",
        choices=["auto", "mlx", "faster", "remote", "mock"],
        help="Inference backend (default auto)",
    )
    parser.add_argument(
        "--model",
        default=None,
        help=(
            "Model reference; defaults per backend "
            f"(mlx: {DEFAULT_MLX_MODEL}, faster: {DEFAULT_FASTER_MODEL}, "
            f"remote: {DEFAULT_REMOTE_MODEL})"
        ),
    )
    parser.add_argument(
        "--remote-url",
        default=None,
        help=(
            "Remote OpenAI-compatible transcriptions URL for the `remote` backend "
            f"(default {DEFAULT_REMOTE_URL}, or ZENFORGE_REMOTE_ASR_URL)"
        ),
    )
    return parser


def main(argv: Optional[list[str]] = None) -> int:
    logging.basicConfig(
        level=logging.INFO,
        format="%(asctime)s %(levelname)s %(name)s: %(message)s",
        stream=sys.stdout,
        force=True,
    )
    args = build_parser().parse_args(argv)

    try:
        backend = resolve_backend(args.backend, model=args.model, remote_url=args.remote_url)
    except Exception as error:  # noqa: BLE001
        LOG.error("failed to initialize backend: %s", error)
        return 1

    server = WorkerHTTPServer((args.host, args.port), backend)
    host, port = server.server_address[:2]
    LOG.info(
        "asr-worker listening on http://%s:%d (backend=%s, model=%s)",
        host,
        port,
        backend.name,
        backend.model_name(),
    )

    stop_event = threading.Event()

    def _shutdown(signum: int, _frame: Any) -> None:
        LOG.info("received signal %s, shutting down", signum)
        stop_event.set()

    signal.signal(signal.SIGINT, _shutdown)
    signal.signal(signal.SIGTERM, _shutdown)

    server_thread = threading.Thread(target=server.serve_forever, name="asr-http", daemon=True)
    server_thread.start()
    try:
        while not stop_event.wait(0.25):
            if not server_thread.is_alive():
                break
    except KeyboardInterrupt:
        pass
    finally:
        server.shutdown()
        server.server_close()
        backend.close()
        LOG.info("asr-worker stopped")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
