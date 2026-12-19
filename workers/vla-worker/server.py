#!/usr/bin/env python3
"""ZenForge VLA inference worker HTTP server.

Strictly implements the wire contract in ``crates/zf-computer-use/src/vla.rs``:

    GET  /health  -> {"ok": bool, "model_version": str}
    POST /predict -> {"session_id": str, "frame_seq": u64, "deadline_ms": u64,
                      "status": "running"|"done"|"impossible",
                      "steps": [{"x": i32, "y": i32, "gesture": str, "hold_ms": u64}]}

The server is pure standard library so ``mock`` and ``vllm`` modes start in
well under 100 ms even offline.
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

from backends import DEFAULT_DEXTER_MODEL, DEFAULT_MLX_MODEL, VlaBackend, resolve_backend

LOG = logging.getLogger("vla-worker")


class WorkerHTTPServer(ThreadingHTTPServer):
    """Threading HTTP server carrying the active backend and auth token."""

    daemon_threads = True
    allow_reuse_address = True

    def __init__(
        self,
        server_address: Tuple[str, int],
        backend: VlaBackend,
        bearer_token: Optional[str] = None,
    ) -> None:
        super().__init__(server_address, VlaRequestHandler)
        self.backend = backend
        self.bearer_token = bearer_token or None


class VlaRequestHandler(BaseHTTPRequestHandler):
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
                    "model_version": self.server.backend.model_version(),
                    "backend": self.server.backend.name,
                    "ready": True,
                },
            )
            return
        self._send_json(404, {"error": "not found"})

    def do_POST(self) -> None:  # noqa: N802
        path = urlparse(self.path).path.rstrip("/") or "/"
        if not self._authorized():
            self._send_json(401, {"error": "unauthorized"})
            return
        if path != "/predict":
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
        try:
            response = self.server.backend.predict(request)
        except Exception as error:  # noqa: BLE001 - surface inference failures as HTTP 500
            LOG.exception("predict failed")
            self._send_json(500, {"error": str(error)})
            return
        self._send_json(200, response)


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="ZenForge VLA inference worker")
    parser.add_argument("--host", default="127.0.0.1", help="Bind address (default 127.0.0.1)")
    parser.add_argument("--port", type=int, default=8765, help="Bind port (default 8765)")
    parser.add_argument(
        "--backend",
        default="auto",
        choices=["auto", "dexter", "mlx", "vllm", "mock"],
        help="Inference backend (default auto)",
    )
    parser.add_argument(
        "--model",
        default=None,
        help=f"Model reference; defaults per backend (dexter: {DEFAULT_DEXTER_MODEL}, mlx: {DEFAULT_MLX_MODEL})",
    )
    parser.add_argument("--vllm-url", default=None, help="OpenAI-compatible vLLM chat completions URL")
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
        backend = resolve_backend(args.backend, model=args.model, vllm_url=args.vllm_url)
        if hasattr(backend, "warmup"):
            LOG.info("warming up backend=%s model=%s...", backend.name, backend.model_version())
            backend.warmup()
            LOG.info("backend=%s warmup complete", backend.name)
    except Exception as error:  # noqa: BLE001
        LOG.error("failed to initialize backend: %s", error)
        return 1

    server = WorkerHTTPServer((args.host, args.port), backend, args.bearer_token)
    host, port = server.server_address[:2]
    LOG.info("vla-worker listening on http://%s:%d (backend=%s, model=%s)", host, port, backend.name, backend.model_version())

    stop_event = threading.Event()

    def _shutdown(signum: int, _frame: Any) -> None:
        LOG.info("received signal %s, shutting down", signum)
        stop_event.set()

    signal.signal(signal.SIGINT, _shutdown)
    signal.signal(signal.SIGTERM, _shutdown)

    server_thread = threading.Thread(target=server.serve_forever, name="vla-http", daemon=True)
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
        LOG.info("vla-worker stopped")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
