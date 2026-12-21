#!/usr/bin/env python3
"""ZenForge VLM inference worker HTTP server.

Implements the OpenAI-compatible vision chat completions contract consumed by
``zf-computer-use``'s HTTP perception and policy backends:

    GET  /health              -> {"ok": bool, "backend": str, "model": str, "status": "ready"}
    POST /v1/chat/completions -> OpenAI chat.completion object with messages
                                 carrying text and ``image_url`` data URLs.

The server is pure standard library so ``mock`` and ``remote`` proxy modes
start in well under 100 ms even offline.
"""

from __future__ import annotations

import argparse
import json
import logging
import signal
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any, Dict, Optional, Tuple
from urllib.parse import urlparse

from backends import (
    DEFAULT_MLX_MODEL,
    DEFAULT_REMOTE_MODEL,
    DEFAULT_REMOTE_URL,
    VlmBackend,
    resolve_backend,
)

LOG = logging.getLogger("vlm-worker")


class WorkerHTTPServer(ThreadingHTTPServer):
    """Threading HTTP server carrying the active backend and auth token."""

    daemon_threads = True
    allow_reuse_address = True

    def __init__(
        self,
        server_address: Tuple[str, int],
        backend: VlmBackend,
        bearer_token: Optional[str] = None,
    ) -> None:
        super().__init__(server_address, VlmRequestHandler)
        self.backend = backend
        self.bearer_token = bearer_token or None


class VlmRequestHandler(BaseHTTPRequestHandler):
    server: WorkerHTTPServer
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt: str, *args: Any) -> None:
        LOG.debug("%s - %s", self.address_string(), fmt % args)

    def _authorized(self) -> bool:
        token = self.server.bearer_token
        if not token:
            return True
        header = self.headers.get("Authorization", "")
        return header == f"Bearer {token}"

    def _send_json(self, status: int, payload: Dict[str, Any]) -> None:
        body = json.dumps(payload, separators=(",", ":")).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(body)

    def _read_json_body(self) -> Dict[str, Any]:
        try:
            length = int(self.headers.get("Content-Length") or 0)
        except ValueError:
            length = 0
        if length <= 0:
            return {}
        raw = self.rfile.read(length)
        if not raw:
            return {}
        return json.loads(raw.decode("utf-8"))

    def do_GET(self) -> None:  # noqa: N802
        path = urlparse(self.path).path.rstrip("/") or "/"
        if not self._authorized():
            self._send_json(401, {"error": "unauthorized"})
            return
        if path == "/health":
            self._send_json(
                200,
                {
                    "ok": True,
                    "backend": self.server.backend.name,
                    "model": self.server.backend.model_name(),
                    "status": "ready",
                },
            )
            return
        self._send_json(404, {"error": "not found"})

    def do_POST(self) -> None:  # noqa: N802
        path = urlparse(self.path).path.rstrip("/") or "/"
        if not self._authorized():
            self._send_json(401, {"error": "unauthorized"})
            return
        if path != "/v1/chat/completions":
            self._send_json(404, {"error": "not found"})
            return
        try:
            request = self._read_json_body()
        except (json.JSONDecodeError, ValueError, UnicodeDecodeError) as error:
            self._send_json(400, {"error": f"invalid JSON body: {error}"})
            return
        if not isinstance(request, dict):
            self._send_json(400, {"error": "JSON body must be an object"})
            return
        messages = request.get("messages")
        if not isinstance(messages, list) or not messages:
            self._send_json(400, {"error": "`messages` must be a non-empty array"})
            return
        try:
            response = self.server.backend.complete(request)
        except Exception as error:  # noqa: BLE001 - surface inference failures as HTTP 500
            LOG.exception("chat completion failed")
            self._send_json(500, {"error": str(error)})
            return
        self._send_json(200, response)


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="ZenForge VLM inference worker")
    parser.add_argument("--host", default="127.0.0.1", help="Bind address (default 127.0.0.1)")
    parser.add_argument("--port", type=int, default=8766, help="Bind port (default 8766)")
    parser.add_argument(
        "--backend",
        default="auto",
        choices=["auto", "mlx", "remote", "mock"],
        help="Inference backend (default auto)",
    )
    parser.add_argument(
        "--model",
        default=None,
        help=(
            "Model reference; defaults per backend "
            f"(mlx: {DEFAULT_MLX_MODEL}, remote: {DEFAULT_REMOTE_MODEL})"
        ),
    )
    parser.add_argument(
        "--remote-url",
        default=None,
        help=(
            "Remote OpenAI-compatible chat completions URL for the `remote` backend "
            f"(default {DEFAULT_REMOTE_URL}, or ZENFORGE_REMOTE_VLM_URL)"
        ),
    )
    parser.add_argument("--bearer-token", default=None, help="Optional bearer token for all requests")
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

    server = WorkerHTTPServer((args.host, args.port), backend, args.bearer_token)
    host, port = server.server_address[:2]
    LOG.info(
        "vlm-worker listening on http://%s:%d (backend=%s, model=%s)",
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

    server_thread = threading.Thread(target=server.serve_forever, name="vlm-http", daemon=True)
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
        LOG.info("vlm-worker stopped")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
