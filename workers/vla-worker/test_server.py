"""Unit tests for the VLA worker action parser and HTTP contract."""

from __future__ import annotations

import base64
import json
import sys
import threading
import unittest
import urllib.error
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from backends import (  # noqa: E402
    MockVlaBackend,
    extract_action_payload,
    parse_action_chunk,
    resolve_backend,
)
from server import WorkerHTTPServer  # noqa: E402

# A 1x1 transparent PNG.
_PNG_BYTES = base64.b64decode(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII="
)
_PNG_B64 = base64.b64encode(_PNG_BYTES).decode("ascii")


class ActionParserTests(unittest.TestCase):
    def test_pixel_coordinates(self):
        text = '{"status": "running", "steps": [{"x": 420, "y": 310, "gesture": "click", "hold_ms": 40}]}'
        result = parse_action_chunk(text, "sess-1", 7, 1280, 800, deadline_ms=123456)
        self.assertEqual(result["session_id"], "sess-1")
        self.assertEqual(result["frame_seq"], 7)
        self.assertEqual(result["deadline_ms"], 123456)
        self.assertEqual(result["status"], "running")
        self.assertEqual(result["steps"], [{"x": 420, "y": 310, "gesture": "click", "hold_ms": 40}])

    def test_normalized_0_to_1000_coordinates(self):
        # A coordinate beyond the frame can only be normalized (e.g. 1200 > 1280? no —
        # 1500 fails both; use a frame smaller than the coordinate on one axis).
        text = '{"steps": [{"x": 500, "y": 900, "gesture": "click"}]}'
        result = parse_action_chunk(text, "s", 1, 1280, 800, deadline_ms=1)
        # 900 > 800 (height), so the pair must be 0..1000 normalized.
        step = result["steps"][0]
        self.assertAlmostEqual(step["x"], 640, delta=2)
        self.assertAlmostEqual(step["y"], 720, delta=2)
        self.assertTrue(0 <= step["x"] < 1280 and 0 <= step["y"] < 800)

    def test_fenced_markdown_json_and_done_status(self):
        text = 'Here you go:\n```json\n{"status": "done", "steps": [{"x": 10, "y": 20, "gesture": "move"}]}\n```'
        result = parse_action_chunk(text, "s", 3, 100, 100, deadline_ms=1)
        self.assertEqual(result["status"], "done")
        self.assertEqual(result["steps"][0]["x"], 10)
        self.assertEqual(result["steps"][0]["y"], 20)

    def test_clamps_out_of_bounds_when_not_normalizable(self):
        text = '{"steps": [{"x": 5000, "y": -20, "gesture": "click"}]}'
        result = parse_action_chunk(text, "s", 1, 100, 100, deadline_ms=1)
        step = result["steps"][0]
        self.assertTrue(0 <= step["x"] <= 99 and 0 <= step["y"] <= 99)

    def test_pixel_coordinates_within_large_frame(self):
        text = '{"steps": [{"x": 900, "y": 1500, "gesture": "move"}]}'
        result = parse_action_chunk(text, "s", 1, 1920, 1080, deadline_ms=1)
        step = result["steps"][0]
        # 1500 exceeds the 1000-normalized domain, so the pair is raw pixels.
        self.assertEqual(step["x"], 900)
        self.assertEqual(step["y"], 1080 - 1)

    def test_normalized_hint_in_text(self):
        text = 'normalized 0-1000: {"steps": [{"x": 500, "y": 500, "gesture": "click"}]}'
        result = parse_action_chunk(text, "s", 1, 1280, 800, deadline_ms=1)
        step = result["steps"][0]
        self.assertAlmostEqual(step["x"], 640, delta=2)
        self.assertAlmostEqual(step["y"], 400, delta=2)

    def test_unparseable_output_degrades_to_center_move(self):
        result = parse_action_chunk("not json at all", "s", 1, 100, 50, deadline_ms=1)
        self.assertEqual(len(result["steps"]), 1)
        step = result["steps"][0]
        self.assertEqual(step["gesture"], "move")
        self.assertIn(step["x"], range(0, 100))
        self.assertIn(step["y"], range(0, 50))

    def test_extract_payload_from_array(self):
        payload = extract_action_payload('[{"x": 1, "y": 2, "gesture": "move"}]')
        self.assertIsNotNone(payload)
        self.assertEqual(len(payload["steps"]), 1)


def _predict_request(**overrides):
    observation = {
        "seq": 42,
        "timestamp_ms": 1700000000000,
        "width": 1280,
        "height": 800,
        "png_base64": _PNG_B64,
        "cursor": {"x": 100, "y": 120, "button_down": False, "timestamp_ms": 1700000000000},
    }
    cursor = {"x": 100, "y": 120, "button_down": False, "timestamp_ms": 1700000000000}
    req = {
        "session_id": "sess-abc",
        "instruction": "click the save button",
        "observation": observation,
        "cursor_history": [cursor],
        "cursor": cursor,
    }
    req.update(overrides)
    return req


class HttpContractTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server = WorkerHTTPServer(("127.0.0.1", 0), MockVlaBackend())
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
        self.assertTrue(body["ready"])
        self.assertEqual(body["backend"], "mock")
        self.assertTrue(body["model_version"].startswith("mock:"))

    def test_predict_contract(self):
        status, body = self._post("/predict", _predict_request())
        self.assertEqual(status, 200)
        # Every field HttpPredictResponse deserializes must be present and typed.
        self.assertEqual(body["session_id"], "sess-abc")
        self.assertEqual(body["frame_seq"], 42)
        self.assertIsInstance(body["deadline_ms"], int)
        self.assertGreater(body["deadline_ms"], 0)
        self.assertIn(body["status"], {"running", "done", "impossible"})
        self.assertIsInstance(body["steps"], list)
        self.assertGreater(len(body["steps"]), 0)
        for step in body["steps"]:
            self.assertIsInstance(step["x"], int)
            self.assertIsInstance(step["y"], int)
            self.assertIn(step["gesture"], {"move", "click", "hold", "release", "scroll"})
            self.assertIsInstance(step["hold_ms"], int)
            self.assertTrue(0 <= step["x"] < 1280)
            self.assertTrue(0 <= step["y"] < 800)

    def test_resolve_backend_mock_and_unknown(self):
        self.assertEqual(resolve_backend("mock").name, "mock")
        with self.assertRaises(ValueError):
            resolve_backend("bogus")


class BearerAuthTests(unittest.TestCase):
    def test_bearer_token_required(self):
        server = WorkerHTTPServer(("127.0.0.1", 0), MockVlaBackend(), bearer_token="tok123")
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


if __name__ == "__main__":
    unittest.main()
