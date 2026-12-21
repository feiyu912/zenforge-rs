"""Unit tests for the VLM worker backends and HTTP contract."""

from __future__ import annotations

import base64
import json
import sys
import threading
import unittest
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any, Dict, List

sys.path.insert(0, str(Path(__file__).resolve().parent))

from backends import (  # noqa: E402
    DEFAULT_MLX_MODEL,
    MockVlmBackend,
    RemoteProxyVlmBackend,
    classify_prompt,
    decode_data_url,
    normalize_chat_url,
    resolve_backend,
)
from server import WorkerHTTPServer  # noqa: E402

# A 1x1 transparent PNG.
_PNG_BYTES = base64.b64decode(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII="
)
_PNG_B64 = base64.b64encode(_PNG_BYTES).decode("ascii")
_PNG_DATA_URL = f"data:image/png;base64,{_PNG_B64}"

_PERCEPTION_SYSTEM = (
    "You are the perception stage of a computer-use runtime. "
    'Reply with exactly one JSON object: {"summary": "...", "elements": []}.'
)
_POLICY_SYSTEM = (
    "You are the policy stage of a computer-use runtime. "
    'Reply with exactly one JSON object: {"action":"click","x":0,"y":0} or {"action":"done","summary":"..."}.'
)


def _chat_request(system: str, user: str = "Goal: open settings", *, image: bool = True) -> Dict[str, Any]:
    content: List[Dict[str, Any]] = [{"type": "text", "text": user}]
    if image:
        content.append({"type": "image_url", "image_url": {"url": _PNG_DATA_URL}})
    return {
        "model": "test-model",
        "temperature": 0,
        "max_tokens": 256,
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": content},
        ],
    }


def _assistant_content(body: Dict[str, Any]) -> str:
    return body["choices"][0]["message"]["content"]


class BackendHelperTests(unittest.TestCase):
    def test_normalize_chat_url(self):
        self.assertEqual(
            normalize_chat_url("http://10.0.0.5:8000"),
            "http://10.0.0.5:8000/v1/chat/completions",
        )
        self.assertEqual(
            normalize_chat_url("http://10.0.0.5:8000/v1/"),
            "http://10.0.0.5:8000/v1/chat/completions",
        )
        self.assertEqual(
            normalize_chat_url("http://10.0.0.5:8000/v1/chat/completions"),
            "http://10.0.0.5:8000/v1/chat/completions",
        )
        with self.assertRaises(ValueError):
            normalize_chat_url("  ")

    def test_decode_data_url(self):
        self.assertEqual(decode_data_url(_PNG_DATA_URL), _PNG_BYTES)
        with self.assertRaises(ValueError):
            decode_data_url("http://example.com/a.png")
        with self.assertRaises(ValueError):
            decode_data_url("data:image/png;base64")

    def test_classify_prompt(self):
        self.assertEqual(classify_prompt(_chat_request(_PERCEPTION_SYSTEM)["messages"]), "perception")
        self.assertEqual(classify_prompt(_chat_request(_POLICY_SYSTEM)["messages"]), "policy")

    def test_resolve_backend_rejects_unknown(self):
        with self.assertRaises(ValueError) as ctx:
            resolve_backend("bogus")
        self.assertIn("mock", str(ctx.exception))
        self.assertEqual(resolve_backend("mock").name, "mock")
        remote = resolve_backend("remote", remote_url="http://127.0.0.1:8000")
        self.assertIsInstance(remote, RemoteProxyVlmBackend)
        self.assertEqual(remote.remote_url(), "http://127.0.0.1:8000/v1/chat/completions")

    def test_model_defaults_per_backend(self):
        self.assertEqual(resolve_backend("mlx").model_name(), DEFAULT_MLX_MODEL)
        self.assertEqual(resolve_backend("mlx", model="m").model_name(), "m")


class MockBackendTests(unittest.TestCase):
    def test_mock_perception_returns_structured_json(self):
        backend = MockVlmBackend()
        body = backend.complete(_chat_request(_PERCEPTION_SYSTEM))
        content = json.loads(_assistant_content(body))
        self.assertIn("summary", content)
        self.assertIsInstance(content["elements"], list)
        self.assertEqual(content["structured"]["images"], 1)
        self.assertIn("open settings", content["summary"])

    def test_mock_policy_rotates_actions_then_done(self):
        backend = MockVlmBackend()
        request = _chat_request(_POLICY_SYSTEM)
        first = json.loads(_assistant_content(backend.complete(request)))
        second = json.loads(_assistant_content(backend.complete(request)))
        third = json.loads(_assistant_content(backend.complete(request)))
        self.assertEqual(first["action"], "click")
        self.assertEqual(second["action"], "move")
        self.assertEqual(third["action"], "done")

    def test_mock_policy_impossible_goal(self):
        backend = MockVlmBackend()
        body = backend.complete(_chat_request(_POLICY_SYSTEM, "Goal: impossible task"))
        content = json.loads(_assistant_content(body))
        self.assertEqual(content["action"], "impossible")


class HttpContractTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server = WorkerHTTPServer(("127.0.0.1", 0), MockVlmBackend())
        cls.thread = threading.Thread(target=cls.server.serve_forever, daemon=True)
        cls.thread.start()
        host, port = cls.server.server_address[:2]
        cls.base = f"http://{host}:{port}"

    @classmethod
    def tearDownClass(cls):
        cls.server.shutdown()
        cls.server.server_close()

    def _get(self, path):
        with urllib.request.urlopen(f"{self.base}{path}", timeout=5) as resp:
            return resp.status, json.loads(resp.read().decode("utf-8"))

    def _post(self, path, payload):
        data = json.dumps(payload).encode("utf-8")
        req = urllib.request.Request(
            f"{self.base}{path}",
            data=data,
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with urllib.request.urlopen(req, timeout=5) as resp:
            return resp.status, json.loads(resp.read().decode("utf-8"))

    def test_health(self):
        status, body = self._get("/health")
        self.assertEqual(status, 200)
        self.assertTrue(body["ok"])
        self.assertEqual(body["backend"], "mock")
        self.assertEqual(body["model"], "mock-vlm-v1")
        self.assertEqual(body["status"], "ready")

    def test_chat_completions_perception(self):
        status, body = self._post("/v1/chat/completions", _chat_request(_PERCEPTION_SYSTEM))
        self.assertEqual(status, 200)
        self.assertEqual(body["object"], "chat.completion")
        message = body["choices"][0]["message"]
        self.assertEqual(message["role"], "assistant")
        self.assertIsInstance(message["content"], str)
        parsed = json.loads(message["content"])
        self.assertIn("summary", parsed)

    def test_chat_completions_policy(self):
        status, body = self._post("/v1/chat/completions", _chat_request(_POLICY_SYSTEM))
        self.assertEqual(status, 200)
        parsed = json.loads(_assistant_content(body))
        self.assertIn(parsed["action"], {"click", "move", "done", "impossible"})

    def test_unknown_path_is_404(self):
        with self.assertRaises(urllib.error.HTTPError) as ctx:
            self._get("/nope")
        self.assertEqual(ctx.exception.code, 404)

    def test_invalid_json_is_400(self):
        req = urllib.request.Request(
            f"{self.base}/v1/chat/completions",
            data=b"{not json",
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with self.assertRaises(urllib.error.HTTPError) as ctx:
            urllib.request.urlopen(req, timeout=5)
        self.assertEqual(ctx.exception.code, 400)

    def test_missing_messages_is_400(self):
        with self.assertRaises(urllib.error.HTTPError) as ctx:
            self._post("/v1/chat/completions", {"model": "x"})
        self.assertEqual(ctx.exception.code, 400)


class BearerAuthTests(unittest.TestCase):
    def test_bearer_token_required(self):
        server = WorkerHTTPServer(("127.0.0.1", 0), MockVlmBackend(), bearer_token="tok123")
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            base = f"http://{server.server_address[0]}:{server.server_address[1]}"
            with self.assertRaises(urllib.error.HTTPError) as ctx:
                urllib.request.urlopen(f"{base}/health", timeout=5)
            self.assertEqual(ctx.exception.code, 401)

            req = urllib.request.Request(
                f"{base}/health", headers={"Authorization": "Bearer tok123"}
            )
            with urllib.request.urlopen(req, timeout=5) as resp:
                self.assertEqual(resp.status, 200)
                self.assertTrue(json.loads(resp.read())["ok"])
        finally:
            server.shutdown()
            server.server_close()


class _UpstreamState:
    def __init__(self) -> None:
        self.requests: List[Dict[str, Any]] = []
        self.status = 200
        self.response: Dict[str, Any] = {
            "id": "chatcmpl-upstream",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "remote ok"}}],
        }


def _start_upstream(state: _UpstreamState) -> WorkerHTTPServer:
    class UpstreamHandler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, fmt: str, *args: Any) -> None:
            return None

        def do_POST(self) -> None:  # noqa: N802
            length = int(self.headers.get("Content-Length") or 0)
            raw = self.rfile.read(length) if length else b"{}"
            state.requests.append(
                {
                    "path": self.path,
                    "auth": self.headers.get("Authorization"),
                    "body": json.loads(raw.decode("utf-8")),
                }
            )
            body = json.dumps(state.response).encode("utf-8")
            self.send_response(state.status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    class UpstreamServer(ThreadingHTTPServer):
        daemon_threads = True
        allow_reuse_address = True

    server = UpstreamServer(("127.0.0.1", 0), UpstreamHandler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server


class RemoteProxyTests(unittest.TestCase):
    def setUp(self):
        self.upstream_state = _UpstreamState()
        self.upstream = _start_upstream(self.upstream_state)
        host, port = self.upstream.server_address[:2]
        self.remote_url = f"http://{host}:{port}/v1/chat/completions"
        self.worker = WorkerHTTPServer(
            ("127.0.0.1", 0),
            RemoteProxyVlmBackend(remote_url=self.remote_url, model="remote-model"),
        )
        threading.Thread(target=self.worker.serve_forever, daemon=True).start()
        whost, wport = self.worker.server_address[:2]
        self.base = f"http://{whost}:{wport}"

    def tearDown(self):
        self.worker.shutdown()
        self.worker.server_close()
        self.upstream.shutdown()
        self.upstream.server_close()

    def _post(self, payload):
        data = json.dumps(payload).encode("utf-8")
        req = urllib.request.Request(
            f"{self.base}/v1/chat/completions",
            data=data,
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with urllib.request.urlopen(req, timeout=5) as resp:
            return resp.status, json.loads(resp.read().decode("utf-8"))

    def test_health_reports_remote_backend(self):
        with urllib.request.urlopen(f"{self.base}/health", timeout=5) as resp:
            body = json.loads(resp.read())
        self.assertEqual(body["backend"], "remote")
        self.assertEqual(body["model"], "remote-model")
        self.assertEqual(body["status"], "ready")

    def test_forwards_request_and_returns_upstream_response(self):
        request = _chat_request(_PERCEPTION_SYSTEM)
        status, body = self._post(request)
        self.assertEqual(status, 200)
        self.assertEqual(_assistant_content(body), "remote ok")
        self.assertEqual(len(self.upstream_state.requests), 1)
        forwarded = self.upstream_state.requests[0]
        self.assertEqual(forwarded["path"], "/v1/chat/completions")
        self.assertEqual(forwarded["body"]["model"], "test-model")
        self.assertEqual(forwarded["body"]["messages"], request["messages"])

    def test_defaults_model_when_missing(self):
        request = _chat_request(_POLICY_SYSTEM)
        request.pop("model")
        status, body = self._post(request)
        self.assertEqual(status, 200)
        self.assertEqual(self.upstream_state.requests[0]["body"]["model"], "remote-model")
        self.assertEqual(_assistant_content(body), "remote ok")

    def test_upstream_error_becomes_500(self):
        self.upstream_state.status = 503
        self.upstream_state.response = {"error": "overloaded"}
        with self.assertRaises(urllib.error.HTTPError) as ctx:
            self._post(_chat_request(_POLICY_SYSTEM))
        self.assertEqual(ctx.exception.code, 500)
        error = json.loads(ctx.exception.read().decode("utf-8"))
        self.assertIn("503", error["error"])

    def test_upstream_sends_bearer_key_when_configured(self):
        import os

        os.environ["ZENFORGE_REMOTE_VLM_API_KEY"] = "upstream-key"
        try:
            proxy = RemoteProxyVlmBackend(remote_url=self.remote_url, model="remote-model")
            proxy.complete(_chat_request(_POLICY_SYSTEM))
            self.assertEqual(self.upstream_state.requests[-1]["auth"], "Bearer upstream-key")
        finally:
            os.environ.pop("ZENFORGE_REMOTE_VLM_API_KEY", None)

    def test_unreachable_upstream_reports_500(self):
        proxy = RemoteProxyVlmBackend(remote_url="http://127.0.0.1:9/v1/chat/completions", timeout_s=1.0)
        with self.assertRaises(RuntimeError) as ctx:
            proxy.complete(_chat_request(_POLICY_SYSTEM))
        self.assertIn("unreachable", str(ctx.exception))


if __name__ == "__main__":
    unittest.main()
