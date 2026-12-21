"""Unit tests for the ASR worker backends and HTTP contract."""

from __future__ import annotations

import base64
import io
import json
import os
import struct
import sys
import threading
import types
import unittest
import urllib.error
import urllib.request
import wave
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any, Dict, List

sys.path.insert(0, str(Path(__file__).resolve().parent))

import backends  # noqa: E402
from backends import (  # noqa: E402
    DEFAULT_FASTER_MODEL,
    DEFAULT_MLX_MODEL,
    DEFAULT_PROMPT,
    FasterWhisperBackend,
    MlxWhisperBackend,
    MockAsrBackend,
    RemoteProxyAsrBackend,
    decode_wav_to_float32_16k,
    normalize_transcription_url,
    resolve_backend,
)
from server import WorkerHTTPServer  # noqa: E402

try:
    import numpy as np
except ImportError:  # pragma: no cover
    np = None  # type: ignore[assignment]


def _wav_bytes(
    seconds: float = 0.1,
    rate: int = 16000,
    *,
    channels: int = 1,
    sampwidth: int = 2,
    fill: int = 0,
    values: "list[int] | None" = None,
) -> bytes:
    """Build a valid PCM WAV payload (silent unless ``fill`` / ``values`` set)."""
    samples = int(rate * seconds) * channels
    if values is not None:
        frames = b"".join(struct.pack("<h", int(v)) for v in values)
    elif fill:
        frames = struct.pack("<h", int(fill)) * samples
    else:
        frames = b"\x00\x00" * samples
    buffer = io.BytesIO()
    with wave.open(buffer, "wb") as handle:
        handle.setnchannels(channels)
        handle.setsampwidth(sampwidth)
        handle.setframerate(rate)
        handle.writeframes(frames)
    return buffer.getvalue()


_WAV_BYTES = _wav_bytes()
_WAV_B64 = base64.b64encode(_WAV_BYTES).decode("ascii")

# 0.5s of an amplitude-0.5 square wave: RMS 0.5, peak 0.5 — clears the
# energy gate so tests can exercise the Whisper path itself.
_SPEECH_WAV_BYTES = _wav_bytes(0.5, 16000, fill=16384)


class BackendHelperTests(unittest.TestCase):
    def test_normalize_transcription_url(self):
        self.assertEqual(
            normalize_transcription_url("http://10.0.0.5:8000"),
            "http://10.0.0.5:8000/v1/audio/transcriptions",
        )
        self.assertEqual(
            normalize_transcription_url("http://10.0.0.5:8000/v1/"),
            "http://10.0.0.5:8000/v1/audio/transcriptions",
        )
        self.assertEqual(
            normalize_transcription_url("http://10.0.0.5:8000/v1/audio/transcriptions"),
            "http://10.0.0.5:8000/v1/audio/transcriptions",
        )
        with self.assertRaises(ValueError):
            normalize_transcription_url("  ")

    def test_resolve_backend_explicit(self):
        self.assertEqual(resolve_backend("mock").name, "mock")
        self.assertEqual(resolve_backend("mlx").model_name(), DEFAULT_MLX_MODEL)
        self.assertEqual(resolve_backend("faster").model_name(), DEFAULT_FASTER_MODEL)
        self.assertEqual(resolve_backend("mlx", model="m").model_name(), "m")
        remote = resolve_backend("remote", remote_url="http://127.0.0.1:8000")
        self.assertIsInstance(remote, RemoteProxyAsrBackend)
        self.assertEqual(remote.remote_url(), "http://127.0.0.1:8000/v1/audio/transcriptions")

    def test_resolve_backend_rejects_unknown(self):
        with self.assertRaises(ValueError) as ctx:
            resolve_backend("bogus")
        self.assertIn("mock", str(ctx.exception))

    def test_resolve_auto_prefers_mlx_on_apple_silicon(self):
        with _patched_platform("Darwin", "arm64"), _patched_imports(mlx=True, faster=True):
            backend = resolve_backend("auto")
        self.assertEqual(backend.name, "mlx")

    def test_resolve_auto_falls_back_to_faster(self):
        with _patched_platform("Linux", "x86_64"), _patched_imports(mlx=False, faster=True):
            backend = resolve_backend("auto", model="small")
        self.assertEqual(backend.name, "faster")
        self.assertEqual(backend.model_name(), "small")

    def test_resolve_auto_uses_remote_when_configured(self):
        previous = os.environ.get("ZENFORGE_REMOTE_ASR_URL")
        os.environ["ZENFORGE_REMOTE_ASR_URL"] = "http://10.0.0.9:8000"
        try:
            with _patched_platform("Linux", "x86_64"), _patched_imports(mlx=False, faster=False):
                backend = resolve_backend("auto")
        finally:
            if previous is None:
                os.environ.pop("ZENFORGE_REMOTE_ASR_URL", None)
            else:
                os.environ["ZENFORGE_REMOTE_ASR_URL"] = previous
        self.assertEqual(backend.name, "remote")
        self.assertEqual(backend.remote_url(), "http://10.0.0.9:8000/v1/audio/transcriptions")

    def test_resolve_auto_falls_back_to_mock(self):
        previous = os.environ.pop("ZENFORGE_REMOTE_ASR_URL", None)
        try:
            with _patched_platform("Linux", "x86_64"), _patched_imports(mlx=False, faster=False):
                backend = resolve_backend("auto")
        finally:
            if previous is not None:
                os.environ["ZENFORGE_REMOTE_ASR_URL"] = previous
        self.assertEqual(backend.name, "mock")
        self.assertEqual(backend.transcribe(_WAV_BYTES)["text"], "mock transcript")

    def test_default_prompt_mentions_code_switching(self):
        self.assertIn("ZenForge", DEFAULT_PROMPT)
        self.assertIn("GitHub", DEFAULT_PROMPT)


class MockBackendTests(unittest.TestCase):
    def test_mock_returns_transcript_shape(self):
        backend = MockAsrBackend()
        result = backend.transcribe(_WAV_BYTES, language="zh", prompt="x")
        self.assertEqual(result["text"], "mock transcript")
        self.assertEqual(result["language"], "zh")
        self.assertEqual(result["backend"], "mock")
        self.assertEqual(result["model"], "mock-asr-v1")


@unittest.skipIf(np is None, "numpy is not importable")
class DecodeWavTests(unittest.TestCase):
    def test_16k_mono_int16_normalizes_to_unit_float32(self):
        wav = _wav_bytes(0.01, 16000, values=[0, 16384, -32768, 32767])
        audio = decode_wav_to_float32_16k(wav)
        self.assertIsNotNone(audio)
        self.assertEqual(audio.dtype, np.float32)
        self.assertEqual(audio.shape, (4,))
        self.assertAlmostEqual(float(audio[0]), 0.0, places=5)
        self.assertAlmostEqual(float(audio[1]), 0.5, places=4)
        self.assertAlmostEqual(float(audio[2]), -1.0, places=4)
        self.assertAlmostEqual(float(audio[3]), 32767 / 32768.0, places=4)

    def test_stereo_is_averaged_to_mono(self):
        # L=0.5 (16384), R=-0.5 (-16384) -> mono 0.0
        wav = _wav_bytes(1 / 16000, 16000, channels=2, values=[16384, -16384, 16384, 16384])
        audio = decode_wav_to_float32_16k(wav)
        self.assertEqual(audio.shape, (2,))
        self.assertAlmostEqual(float(audio[0]), 0.0, places=5)
        self.assertAlmostEqual(float(audio[1]), 0.5, places=4)

    def test_44k_resamples_to_16k(self):
        wav = _wav_bytes(0.1, 44100, fill=8192)
        audio = decode_wav_to_float32_16k(wav)
        self.assertEqual(audio.dtype, np.float32)
        self.assertEqual(audio.shape[0], 1600)
        self.assertAlmostEqual(float(audio[len(audio) // 2]), 0.25, places=3)

    def test_32bit_pcm_scales_by_int32_range(self):
        buffer = io.BytesIO()
        with wave.open(buffer, "wb") as handle:
            handle.setnchannels(1)
            handle.setsampwidth(4)
            handle.setframerate(16000)
            handle.writeframes(struct.pack("<i", -(1 << 31)) + struct.pack("<i", 1 << 30))
        audio = decode_wav_to_float32_16k(buffer.getvalue())
        self.assertEqual(audio.dtype, np.float32)
        self.assertAlmostEqual(float(audio[0]), -1.0, places=5)
        self.assertAlmostEqual(float(audio[1]), 0.5, places=5)

    def test_non_wav_returns_none_for_fallback(self):
        self.assertIsNone(decode_wav_to_float32_16k(b"\x1aE\xdf\xa3 not a wav"))
        self.assertIsNone(decode_wav_to_float32_16k(b""))
        self.assertIsNone(decode_wav_to_float32_16k(b"RIFF\x00\x00\x00\x00WAVEjunk"))

    def test_empty_wav_data_returns_none(self):
        wav = _wav_bytes(0, 16000)
        self.assertIsNone(decode_wav_to_float32_16k(wav))


class _ArrayCapturingMlx:
    """Stub standing in for ``mlx_whisper``: rejects any path input."""

    def __init__(self, result: Dict[str, Any]) -> None:
        self.result = result
        self.calls: List[Dict[str, Any]] = []

    def transcribe(self, audio: Any, **kwargs: Any) -> Dict[str, Any]:
        if isinstance(audio, str):
            raise AssertionError(f"expected in-memory array, got path {audio!r} (would invoke ffmpeg)")
        self.calls.append({"audio": audio, "kwargs": kwargs})
        return self.result


class _FakeFasterModel:
    def __init__(self, segments: List[Dict[str, Any]], language: str = "zh") -> None:
        self.segments_raw = segments
        self.language = language
        self.calls: List[Dict[str, Any]] = []

    def transcribe(self, audio: Any, **kwargs: Any) -> Any:
        if isinstance(audio, str):
            raise AssertionError(f"expected in-memory array, got path {audio!r}")
        self.calls.append({"audio": audio, "kwargs": kwargs})
        info = types.SimpleNamespace(language=self.language)
        return iter(self.segments_raw), info


@unittest.skipIf(np is None, "numpy is not importable")
class ArrayTranscriptionTests(unittest.TestCase):
    def test_mlx_transcribes_array_without_temp_file(self):
        stub = _ArrayCapturingMlx({"text": "你好 ZenForge", "language": "zh"})
        backend = MlxWhisperBackend()
        backend._import_mlx_whisper = lambda: stub  # type: ignore[assignment]
        result = backend.transcribe(_SPEECH_WAV_BYTES, language="auto", prompt="p")
        self.assertEqual(result["text"], "你好 ZenForge")
        self.assertEqual(result["language"], "zh")
        self.assertEqual(result["backend"], "mlx")
        self.assertEqual(len(stub.calls), 1)
        call = stub.calls[0]
        self.assertIsInstance(call["audio"], np.ndarray)
        self.assertEqual(call["audio"].dtype, np.float32)
        self.assertEqual(call["audio"].ndim, 1)
        self.assertIs(call["kwargs"].get("condition_on_previous_text"), False)
        self.assertEqual(call["kwargs"].get("no_speech_threshold"), 0.55)
        self.assertEqual(call["kwargs"].get("logprob_threshold"), -0.8)
        self.assertEqual(call["kwargs"].get("compression_ratio_threshold"), 2.2)
        self.assertEqual(call["kwargs"].get("initial_prompt"), "p")
        self.assertIsNone(call["kwargs"].get("language"))

    def test_mlx_low_energy_silence_returns_empty_without_running_whisper(self):
        stub = _ArrayCapturingMlx({"text": "you'll have the chance to win"})
        backend = MlxWhisperBackend()
        backend._import_mlx_whisper = lambda: stub  # type: ignore[assignment]
        result = backend.transcribe(_WAV_BYTES, language="auto")
        self.assertEqual(result["text"], "")
        self.assertEqual(result["language"], "auto")
        self.assertEqual(result["backend"], "mlx")
        self.assertEqual(stub.calls, [], "Whisper must not run on near-silent audio")

    def test_faster_low_energy_silence_returns_empty_without_running_whisper(self):
        fake = _FakeFasterModel([{"text": "phantom"}], language="en")
        backend = FasterWhisperBackend()
        backend._ensure_loaded = lambda: fake  # type: ignore[assignment]
        result = backend.transcribe(_WAV_BYTES, language="auto")
        self.assertEqual(result["text"], "")
        self.assertEqual(result["backend"], "faster")
        self.assertEqual(fake.calls, [], "Whisper must not run on near-silent audio")

    def test_energy_gate_rejects_short_clip_even_if_loud(self):
        # Louder than the RMS/peak floors but under 0.3s: still gate-rejected.
        stub = _ArrayCapturingMlx({"text": "phantom"})
        backend = MlxWhisperBackend()
        backend._import_mlx_whisper = lambda: stub  # type: ignore[assignment]
        result = backend.transcribe(_wav_bytes(0.1, 16000, fill=16384))
        self.assertEqual(result["text"], "")
        self.assertEqual(stub.calls, [])

    def test_mlx_suppresses_silence_hallucination(self):
        stub = _ArrayCapturingMlx(
            {
                "text": "Thank you.",
                "language": "en",
                "segments": [
                    {"text": " Thank you.", "no_speech_prob": 0.95},
                    {"text": " 嗯", "no_speech_prob": 0.1},
                ],
            }
        )
        backend = MlxWhisperBackend()
        backend._import_mlx_whisper = lambda: stub  # type: ignore[assignment]
        result = backend.transcribe(_SPEECH_WAV_BYTES)
        self.assertEqual(result["text"], "嗯")

    def test_mlx_suppresses_low_confidence_and_repetitive_segments(self):
        stub = _ArrayCapturingMlx(
            {
                "text": "",
                "language": "en",
                "segments": [
                    # Phantom English sentence: confident-looking but rambling.
                    {"text": " you'll have the chance to win", "no_speech_prob": 0.3, "avg_logprob": -1.2, "compression_ratio": 1.5},
                    # Repetitive loop.
                    {"text": " play play play play", "no_speech_prob": 0.1, "avg_logprob": -0.2, "compression_ratio": 3.1},
                    # Below the stricter no_speech threshold (0.55..0.75 band).
                    {"text": " if you're gonna", "no_speech_prob": 0.6, "avg_logprob": -0.2, "compression_ratio": 1.2},
                    # Real speech.
                    {"text": " 部署到2048端口", "no_speech_prob": 0.1, "avg_logprob": -0.3, "compression_ratio": 1.4},
                ],
            }
        )
        backend = MlxWhisperBackend()
        backend._import_mlx_whisper = lambda: stub  # type: ignore[assignment]
        result = backend.transcribe(_SPEECH_WAV_BYTES)
        self.assertEqual(result["text"], "部署到2048端口")

    def test_mlx_all_no_speech_returns_empty_text(self):
        stub = _ArrayCapturingMlx(
            {
                "text": "Thank you.",
                "language": "en",
                "segments": [{"text": " Thank you.", "no_speech_prob": 0.99}],
            }
        )
        backend = MlxWhisperBackend()
        backend._import_mlx_whisper = lambda: stub  # type: ignore[assignment]
        result = backend.transcribe(_SPEECH_WAV_BYTES)
        self.assertEqual(result["text"], "")

    def test_mlx_echoed_initial_prompt_is_treated_as_silence(self):
        # Real mlx_whisper on silence returns the prompt back verbatim with
        # no_speech_prob ~0, so the guard is on the echoed transcript itself.
        stub = _ArrayCapturingMlx(
            {
                "text": " " + DEFAULT_PROMPT,
                "language": "en",
                "segments": [{"text": " " + DEFAULT_PROMPT, "no_speech_prob": 1e-9}],
            }
        )
        backend = MlxWhisperBackend()
        backend._import_mlx_whisper = lambda: stub  # type: ignore[assignment]
        result = backend.transcribe(_SPEECH_WAV_BYTES)
        self.assertEqual(result["text"], "")

    def test_mlx_non_wav_falls_back_to_temp_file_path(self):
        seen_paths: List[str] = []

        class StubWithPath:
            def transcribe(self, audio: Any, **kwargs: Any) -> Dict[str, Any]:
                seen_paths.append(str(audio))
                self_path = audio
                if not Path(self_path).is_file():
                    raise AssertionError("temp wav should exist during transcribe")
                return {"text": "fallback", "language": "en"}

        backend = MlxWhisperBackend()
        backend._import_mlx_whisper = lambda: StubWithPath()  # type: ignore[assignment]
        result = backend.transcribe(b"\x1aE\xdf\xa3 webm bytes")
        self.assertEqual(result["text"], "fallback")
        self.assertEqual(len(seen_paths), 1)
        self.assertEqual(Path(seen_paths[0]).suffix, ".wav")
        self.assertFalse(Path(seen_paths[0]).exists(), "temp file must be cleaned up")

    def test_faster_transcribes_array_and_filters_no_speech(self):
        fake = _FakeFasterModel(
            [
                {"text": " 你好", "no_speech_prob": 0.05},
                {"text": " Thank you.", "no_speech_prob": 0.9},
            ],
            language="zh",
        )
        backend = FasterWhisperBackend()
        backend._ensure_loaded = lambda: fake  # type: ignore[assignment]
        result = backend.transcribe(_SPEECH_WAV_BYTES, language="zh-unknown")
        self.assertEqual(result["text"], "你好")
        self.assertEqual(result["language"], "zh")
        self.assertEqual(result["backend"], "faster")
        self.assertEqual(len(fake.calls), 1)
        call = fake.calls[0]
        self.assertIsInstance(call["audio"], np.ndarray)
        self.assertEqual(call["audio"].dtype, np.float32)
        self.assertIs(call["kwargs"].get("vad_filter"), True)


class WorkerHttpTests(unittest.TestCase):
    def setUp(self):
        self.backend = MockAsrBackend()
        self.worker = WorkerHTTPServer(("127.0.0.1", 0), self.backend)
        threading.Thread(target=self.worker.serve_forever, daemon=True).start()
        host, port = self.worker.server_address[:2]
        self.base = f"http://{host}:{port}"

    def tearDown(self):
        self.worker.shutdown()
        self.worker.server_close()

    def test_health_reports_backend_and_model(self):
        with urllib.request.urlopen(f"{self.base}/health", timeout=5) as resp:
            body = json.loads(resp.read().decode("utf-8"))
        self.assertEqual(body, {"ok": True, "backend": "mock", "model": "mock-asr-v1"})

    def test_json_base64_transcription(self):
        payload = json.dumps(
            {"audio_base64": _WAV_B64, "language": "auto", "prompt": "ZenForge"}
        ).encode("utf-8")
        req = urllib.request.Request(
            f"{self.base}/v1/audio/transcriptions",
            data=payload,
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with urllib.request.urlopen(req, timeout=5) as resp:
            body = json.loads(resp.read().decode("utf-8"))
        self.assertEqual(body["text"], "mock transcript")
        self.assertEqual(body["backend"], "mock")
        self.assertEqual(body["language"], "auto")
        self.assertIsInstance(body["elapsed_ms"], int)

    def test_raw_wav_transcription(self):
        req = urllib.request.Request(
            f"{self.base}/v1/audio/transcriptions",
            data=_WAV_BYTES,
            headers={"Content-Type": "audio/wav"},
            method="POST",
        )
        with urllib.request.urlopen(req, timeout=5) as resp:
            body = json.loads(resp.read().decode("utf-8"))
        self.assertEqual(body["text"], "mock transcript")
        self.assertEqual(body["backend"], "mock")

    def test_missing_audio_returns_400(self):
        req = urllib.request.Request(
            f"{self.base}/v1/audio/transcriptions",
            data=json.dumps({}).encode("utf-8"),
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with self.assertRaises(urllib.error.HTTPError) as ctx:
            urllib.request.urlopen(req, timeout=5)
        self.assertEqual(ctx.exception.code, 400)

    def test_unknown_route_returns_404(self):
        with self.assertRaises(urllib.error.HTTPError) as ctx:
            urllib.request.urlopen(f"{self.base}/nope", timeout=5)
        self.assertEqual(ctx.exception.code, 404)


class RemoteProxyTests(unittest.TestCase):
    def setUp(self):
        self.requests: List[Dict[str, Any]] = []
        state = self

        class UpstreamHandler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, fmt: str, *args: Any) -> None:
                return None

            def do_POST(self) -> None:  # noqa: N802
                length = int(self.headers.get("Content-Length") or 0)
                raw = self.rfile.read(length) if length else b""
                state.requests.append(
                    {
                        "path": self.path,
                        "auth": self.headers.get("Authorization"),
                        "content_type": self.headers.get("Content-Type", ""),
                        "body": raw,
                    }
                )
                body = json.dumps({"text": "远程 转录 OK", "language": "zh"}).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

        class UpstreamServer(ThreadingHTTPServer):
            daemon_threads = True
            allow_reuse_address = True

        self.upstream = UpstreamServer(("127.0.0.1", 0), UpstreamHandler)
        threading.Thread(target=self.upstream.serve_forever, daemon=True).start()
        host, port = self.upstream.server_address[:2]
        self.remote_url = f"http://{host}:{port}/v1/audio/transcriptions"

    def tearDown(self):
        self.upstream.shutdown()
        self.upstream.server_close()

    def test_forwards_multipart_and_returns_text(self):
        proxy = RemoteProxyAsrBackend(remote_url=self.remote_url, model="remote-model")
        result = proxy.transcribe(_WAV_BYTES, language="zh", prompt="ZenForge")
        self.assertEqual(result["text"], "远程 转录 OK")
        self.assertEqual(result["backend"], "remote")
        self.assertEqual(result["model"], "remote-model")
        self.assertEqual(len(self.requests), 1)
        forwarded = self.requests[0]
        self.assertEqual(forwarded["path"], "/v1/audio/transcriptions")
        self.assertIn("multipart/form-data", forwarded["content_type"])
        self.assertIn(b'name="model"', forwarded["body"])
        self.assertIn(b"remote-model", forwarded["body"])
        self.assertIn(b'name="file"', forwarded["body"])

    def test_sends_bearer_key_when_configured(self):
        os.environ["ZENFORGE_REMOTE_ASR_API_KEY"] = "upstream-key"
        try:
            proxy = RemoteProxyAsrBackend(remote_url=self.remote_url, model="remote-model")
            proxy.transcribe(_WAV_BYTES)
            self.assertEqual(self.requests[-1]["auth"], "Bearer upstream-key")
        finally:
            os.environ.pop("ZENFORGE_REMOTE_ASR_API_KEY", None)

    def test_unreachable_upstream_reports_error(self):
        proxy = RemoteProxyAsrBackend(
            remote_url="http://127.0.0.1:9/v1/audio/transcriptions", timeout_s=1.0
        )
        with self.assertRaises(RuntimeError) as ctx:
            proxy.transcribe(_WAV_BYTES)
        self.assertIn("unreachable", str(ctx.exception))


class _patched_platform:
    def __init__(self, system: str, machine: str) -> None:
        self._system = system
        self._machine = machine
        self._originals: Dict[str, Any] = {}

    def __enter__(self):
        import platform

        self._originals = {"system": platform.system, "machine": platform.machine}
        platform.system = lambda: self._system  # type: ignore[assignment]
        platform.machine = lambda: self._machine  # type: ignore[assignment]
        return self

    def __exit__(self, *exc: Any) -> None:
        import platform

        platform.system = self._originals["system"]  # type: ignore[assignment]
        platform.machine = self._originals["machine"]  # type: ignore[assignment]


class _patched_imports:
    def __init__(self, *, mlx: bool, faster: bool) -> None:
        self._mlx = mlx
        self._faster = faster
        self._originals: Dict[str, Any] = {}

    def __enter__(self):
        import backends

        self._originals = {
            "mlx": backends._mlx_whisper_available,
            "faster": backends._faster_whisper_available,
        }
        backends._mlx_whisper_available = lambda: self._mlx  # type: ignore[assignment]
        backends._faster_whisper_available = lambda: self._faster  # type: ignore[assignment]
        return self

    def __exit__(self, *exc: Any) -> None:
        import backends

        backends._mlx_whisper_available = self._originals["mlx"]  # type: ignore[assignment]
        backends._faster_whisper_available = self._originals["faster"]  # type: ignore[assignment]


if __name__ == "__main__":
    unittest.main()
