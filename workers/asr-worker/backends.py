"""Speech-to-text backends for the ZenForge local-first ASR worker.

Four concrete implementations of :class:`AsrBackend`:

- ``MlxWhisperBackend``: Apple Silicon Metal inference via ``mlx_whisper``.
- ``FasterWhisperBackend``: cross-platform CTranslate2 inference via
  ``faster_whisper`` (CUDA or CPU on Windows / Linux / macOS).
- ``RemoteProxyAsrBackend``: forwards audio to an OpenAI-compatible
  ``POST /v1/audio/transcriptions`` endpoint over stdlib HTTP.
- ``MockAsrBackend``: zero-dependency deterministic backend for CI and tests.

Every backend answers the same dict shape::

    {"text": str, "language": str, "backend": str, "model": str}

The worker is tuned for high-accuracy Chinese + English code-switching voice
input (e.g. "把 ZenForge 的 GitHub 仓库部署到 2048 端口").
"""

from __future__ import annotations

import io
import json
import logging
import os
import platform
import threading
import urllib.error
import urllib.request
import uuid
import wave
from pathlib import Path
from typing import Any, Dict, List, Optional

try:
    import numpy as np
except ImportError:  # pragma: no cover - stdlib-only deployments fall back to temp files
    np = None  # type: ignore[assignment]

LOG = logging.getLogger("asr-worker.backends")

# Whisper turbo models cover zh + en code-switching with large-v3 quality at
# a fraction of the latency.
DEFAULT_MLX_MODEL = "mlx-community/whisper-large-v3-turbo"
DEFAULT_FASTER_MODEL = "large-v3-turbo"
DEFAULT_REMOTE_MODEL = "whisper-large-v3-turbo"
DEFAULT_REMOTE_URL = "http://127.0.0.1:8000/v1/audio/transcriptions"

# Default decode prompt nudges Whisper toward zh-en code-switching vocabulary
# and preserves proper nouns (ZenForge, ZenPilot, GitHub, ...).
DEFAULT_PROMPT = "中文与English混合技术对话，如ZenForge, ZenPilot, GitHub, 2048。"

SAMPLE_RATE = 16000
# Segments this sure of "no speech" are dropped; otherwise Whisper's silence
# hallucination ("Thank you.", "字幕由...") leaks into the transcript.
NO_SPEECH_THRESHOLD = 0.55
# Decoder decode-level filters: a segment outside any of these is a
# hallucinated (low-confidence / repetitive / compression-bomb) fragment.
LOGPROB_THRESHOLD = -0.8
AVG_LOGPROB_THRESHOLD = -0.9
COMPRESSION_RATIO_THRESHOLD = 2.2

# Energy gate: clips this short or this quiet never reach Whisper at all.
# Room tone and fan noise sit well under the RMS floor, and Whisper invents
# phantom English sentences ("you'll have the chance to win...") on them.
MIN_AUDIO_SAMPLES = 4800  # 0.3 s @ 16 kHz
MIN_AUDIO_PEAK = 0.04
MIN_AUDIO_RMS = 0.012


def normalize_transcription_url(url: str) -> str:
    """Normalize a base URL or partial path into ``.../v1/audio/transcriptions``."""
    trimmed = (url or "").strip().rstrip("/")
    if not trimmed:
        raise ValueError("empty remote ASR URL")
    if trimmed.endswith("/audio/transcriptions"):
        return trimmed
    if trimmed.endswith("/v1"):
        return f"{trimmed}/audio/transcriptions"
    return f"{trimmed}/v1/audio/transcriptions"


def _write_temp_wav(audio_bytes: bytes) -> Path:
    """Persist audio bytes into a temp ``.wav`` file for transcription."""
    tmp_dir = Path(os.environ.get("TMPDIR") or os.environ.get("TEMP") or "/tmp")
    tmp_path = tmp_dir / f"zenforge-asr-{uuid.uuid4().hex}.wav"
    tmp_path.write_bytes(audio_bytes)
    return tmp_path


def decode_wav_to_float32_16k(audio_bytes: bytes) -> Any:
    """Decode PCM WAV bytes into a mono 16 kHz ``np.float32`` waveform array.

    Returns ``None`` when input is not a valid supported WAV (e.g. WebM/MP3)
    so callers can fall back to the path-based decoder (ffmpeg).
    """
    if np is None or not audio_bytes:
        return None
    try:
        with wave.open(io.BytesIO(audio_bytes), "rb") as handle:
            channels = handle.getnchannels()
            sampwidth = handle.getsampwidth()
            frame_rate = handle.getframerate()
            raw = handle.readframes(handle.getnframes())
    except (wave.Error, EOFError, ValueError):
        return None
    if channels <= 0 or frame_rate <= 0:
        return None
    if sampwidth == 1:
        # 8-bit WAV PCM is unsigned.
        samples = (np.frombuffer(raw, dtype=np.uint8).astype(np.float32) - 128.0) / 128.0
    elif sampwidth == 2:
        samples = np.frombuffer(raw, dtype="<i2").astype(np.float32) / 32768.0
    elif sampwidth == 4:
        samples = np.frombuffer(raw, dtype="<i4").astype(np.float32) / 2147483648.0
    else:
        return None
    if channels > 1:
        usable = (samples.size // channels) * channels
        samples = samples[:usable].reshape(-1, channels).mean(axis=1)
    if samples.size == 0:
        return None
    if frame_rate != SAMPLE_RATE:
        target_len = max(1, int(round(samples.size * SAMPLE_RATE / frame_rate)))
        samples = np.interp(
            np.linspace(0, samples.size - 1, target_len), np.arange(samples.size), samples
        )
    return np.ascontiguousarray(samples, dtype=np.float32)


def _is_too_quiet(audio: Any) -> bool:
    """Fast energy gate: True when the waveform is too short or too quiet.

    Skips ``mlx_whisper`` / ``faster_whisper`` entirely on silence, room tone,
    and fan noise, which is where Whisper fabricates phantom sentences.
    Returns False when ``audio`` is not a numpy array (path fallback).
    """
    if np is None or not isinstance(audio, np.ndarray):
        return False
    if audio.size < MIN_AUDIO_SAMPLES:
        return True
    if float(np.max(np.abs(audio))) < MIN_AUDIO_PEAK:
        return True
    if float(np.sqrt(np.mean(audio * audio))) < MIN_AUDIO_RMS:
        return True
    return False


def _segment_is_speech(segment: Any) -> bool:
    """True unless the decoder is confident the segment is silence."""
    if isinstance(segment, dict):
        prob = segment.get("no_speech_prob")
    else:
        prob = getattr(segment, "no_speech_prob", None)
    try:
        return not (prob is not None and float(prob) > NO_SPEECH_THRESHOLD)
    except (TypeError, ValueError):
        return True


def _segment_confidence_ok(segment: Any) -> bool:
    """Drop low-confidence / repetitive segments (``avg_logprob``, ``compression_ratio``)."""
    def _get(name: str) -> Any:
        return segment.get(name) if isinstance(segment, dict) else getattr(segment, name, None)

    logprob = _get("avg_logprob")
    if logprob is not None:
        try:
            if float(logprob) < AVG_LOGPROB_THRESHOLD:
                return False
        except (TypeError, ValueError):
            pass
    ratio = _get("compression_ratio")
    if ratio is not None:
        try:
            if float(ratio) > COMPRESSION_RATIO_THRESHOLD:
                return False
        except (TypeError, ValueError):
            pass
    return True


def _segments_text(segments: Any, *, prompt: Optional[str] = None) -> str:
    """Join non-silence segment text, tolerating dicts and attribute objects.

    Drops segments the decoder is confident are silence (``no_speech_prob``
    above ``NO_SPEECH_THRESHOLD``), low-confidence segments
    (``avg_logprob`` below ``AVG_LOGPROB_THRESHOLD``), and repetitive
    (``compression_ratio`` above ``COMPRESSION_RATIO_THRESHOLD``) so Whisper's
    silence hallucination does not leak into the transcript.  On very short or
    silent clips the model also tends to echo ``initial_prompt`` verbatim;
    a transcript equal to the prompt carries no speech, so treat it as
    silence too.
    """
    parts: List[str] = []
    for segment in segments or ():
        if not _segment_is_speech(segment) or not _segment_confidence_ok(segment):
            continue
        text = segment.get("text", "") if isinstance(segment, dict) else getattr(segment, "text", "")
        if text:
            parts.append(str(text))
    joined = "".join(parts).strip()
    if prompt and joined == prompt.strip():
        return ""
    return joined


def _result(text: str, *, language: Optional[str], backend: str, model: str) -> Dict[str, Any]:
    return {
        "text": str(text or "").strip(),
        "language": (language or "auto").strip() or "auto",
        "backend": backend,
        "model": model,
    }


class AsrBackend:
    """Interface every ASR backend implements."""

    name: str = "base"

    def model_name(self) -> str:
        raise NotImplementedError

    def transcribe(
        self,
        audio_bytes: bytes,
        *,
        language: Optional[str] = None,
        prompt: Optional[str] = None,
    ) -> Dict[str, Any]:
        raise NotImplementedError

    def close(self) -> None:
        return None


class MockAsrBackend(AsrBackend):
    """Deterministic zero-dependency backend for CI and E2E tests."""

    name = "mock"

    def __init__(self, model: str = "mock-asr-v1") -> None:
        self._model = model

    def model_name(self) -> str:
        return self._model

    def transcribe(
        self,
        audio_bytes: bytes,
        *,
        language: Optional[str] = None,
        prompt: Optional[str] = None,
    ) -> Dict[str, Any]:
        return _result(
            "mock transcript",
            language=language or "auto",
            backend=self.name,
            model=self._model,
        )


class MlxWhisperBackend(AsrBackend):
    """Apple Silicon Metal backend powered by ``mlx_whisper`` (lazy import)."""

    name = "mlx"

    def __init__(self, model: str = DEFAULT_MLX_MODEL) -> None:
        self._model_ref = model or DEFAULT_MLX_MODEL
        self._lock = threading.Lock()

    def model_name(self) -> str:
        return self._model_ref

    def _import_mlx_whisper(self) -> Any:
        try:
            import mlx_whisper  # type: ignore
        except ImportError as error:  # pragma: no cover - depends on Apple Silicon host
            raise RuntimeError(
                "MLX Whisper backend requires the optional 'mlx' dependencies: "
                "`uv pip install -e 'workers/asr-worker[mlx]'` "
                f"(import error: {error})"
            ) from error
        return mlx_whisper

    def transcribe(
        self,
        audio_bytes: bytes,
        *,
        language: Optional[str] = None,
        prompt: Optional[str] = None,
    ) -> Dict[str, Any]:
        mlx_whisper = self._import_mlx_whisper()
        lang = None if not language or language == "auto" else language
        prompt_text = prompt or DEFAULT_PROMPT
        audio = decode_wav_to_float32_16k(audio_bytes)
        if audio is not None:
            if _is_too_quiet(audio):
                return _result(
                    "", language=language or "auto", backend=self.name, model=self._model_ref
                )
            # Array input keeps decoding in memory: no temp file, no ffmpeg on PATH.
            with self._lock:
                result = mlx_whisper.transcribe(
                    audio,
                    path_or_hf_repo=self._model_ref,
                    language=lang,
                    initial_prompt=prompt_text,
                    no_speech_threshold=NO_SPEECH_THRESHOLD,
                    logprob_threshold=LOGPROB_THRESHOLD,
                    compression_ratio_threshold=COMPRESSION_RATIO_THRESHOLD,
                    condition_on_previous_text=False,
                )
            text = ""
            detected = language or "auto"
            if isinstance(result, dict):
                text = result.get("text", "")
                detected = result.get("language") or detected
                if "segments" in result:
                    text = _segments_text(result["segments"], prompt=prompt_text)
            return _result(text, language=detected, backend=self.name, model=self._model_ref)
        tmp_path = _write_temp_wav(audio_bytes)
        try:
            with self._lock:
                result = mlx_whisper.transcribe(
                    str(tmp_path),
                    path_or_hf_repo=self._model_ref,
                    language=lang,
                    initial_prompt=prompt_text,
                    no_speech_threshold=NO_SPEECH_THRESHOLD,
                    logprob_threshold=LOGPROB_THRESHOLD,
                    compression_ratio_threshold=COMPRESSION_RATIO_THRESHOLD,
                    condition_on_previous_text=False,
                )
        finally:
            try:
                tmp_path.unlink()
            except OSError:
                pass
        text = ""
        detected = language or "auto"
        if isinstance(result, dict):
            text = result.get("text", "")
            detected = result.get("language") or detected
            if "segments" in result:
                text = _segments_text(result["segments"], prompt=prompt_text)
        return _result(text, language=detected, backend=self.name, model=self._model_ref)


class FasterWhisperBackend(AsrBackend):
    """Cross-platform backend powered by ``faster_whisper`` (CUDA or CPU)."""

    name = "faster"

    def __init__(
        self,
        model: str = DEFAULT_FASTER_MODEL,
        device: str = "auto",
        compute_type: str = "auto",
    ) -> None:
        self._model_ref = model or DEFAULT_FASTER_MODEL
        self._device = device
        self._compute_type = compute_type
        self._model: Any = None
        self._lock = threading.Lock()

    def model_name(self) -> str:
        return self._model_ref

    def _ensure_loaded(self) -> Any:
        if self._model is not None:
            return self._model
        try:
            from faster_whisper import WhisperModel  # type: ignore
        except ImportError as error:  # pragma: no cover - depends on host install
            raise RuntimeError(
                "Faster Whisper backend requires the optional 'faster' dependencies: "
                "`uv pip install -e 'workers/asr-worker[faster]'` "
                f"(import error: {error})"
            ) from error
        LOG.info("loading Faster-Whisper model %s (this may download weights)...", self._model_ref)
        self._model = WhisperModel(
            self._model_ref, device=self._device, compute_type=self._compute_type
        )
        LOG.info("Faster-Whisper model loaded: %s", self._model_ref)
        return self._model

    def transcribe(
        self,
        audio_bytes: bytes,
        *,
        language: Optional[str] = None,
        prompt: Optional[str] = None,
    ) -> Dict[str, Any]:
        with self._lock:
            model = self._ensure_loaded()
        lang = None if not language or language == "auto" else language
        prompt_text = prompt or DEFAULT_PROMPT
        audio = decode_wav_to_float32_16k(audio_bytes)
        if audio is not None:
            if _is_too_quiet(audio):
                return _result(
                    "", language=language or "auto", backend=self.name, model=self._model_ref
                )
            # Array input skips faster_whisper's PyAV/ffmpeg decode of the path.
            with self._lock:
                segments, info = model.transcribe(
                    audio,
                    language=lang,
                    initial_prompt=prompt_text,
                    vad_filter=True,
                )
                text = _segments_text(segments, prompt=prompt_text)
            detected = getattr(info, "language", None) or language or "auto"
            return _result(text, language=detected, backend=self.name, model=self._model_ref)
        tmp_path = _write_temp_wav(audio_bytes)
        try:
            with self._lock:
                segments, info = model.transcribe(
                    str(tmp_path),
                    language=lang,
                    initial_prompt=prompt_text,
                    vad_filter=True,
                )
                text = _segments_text(segments, prompt=prompt_text)
        finally:
            try:
                tmp_path.unlink()
            except OSError:
                pass
        detected = getattr(info, "language", None) or language or "auto"
        return _result(text, language=detected, backend=self.name, model=self._model_ref)


class RemoteProxyAsrBackend(AsrBackend):
    """Forwards audio to an OpenAI-compatible ``/v1/audio/transcriptions`` URL.

    Sends ``multipart/form-data`` built with the standard library, mirroring
    the OpenAI audio transcriptions contract (``file`` + ``model`` +
    optional ``language`` and ``prompt``).
    """

    name = "remote"

    def __init__(
        self,
        remote_url: str = DEFAULT_REMOTE_URL,
        model: str = DEFAULT_REMOTE_MODEL,
        api_key: Optional[str] = None,
        timeout_s: float = 120.0,
    ) -> None:
        self._url = normalize_transcription_url(remote_url)
        self._model = model or DEFAULT_REMOTE_MODEL
        self._api_key = api_key or os.environ.get("ZENFORGE_REMOTE_ASR_API_KEY")
        self._timeout_s = timeout_s

    def model_name(self) -> str:
        return self._model

    def remote_url(self) -> str:
        return self._url

    def transcribe(
        self,
        audio_bytes: bytes,
        *,
        language: Optional[str] = None,
        prompt: Optional[str] = None,
    ) -> Dict[str, Any]:
        boundary = f"----zenforge-asr-{uuid.uuid4().hex}"
        fields: Dict[str, str] = {"model": self._model}
        lang = (language or "").strip()
        if lang and lang != "auto":
            fields["language"] = lang
        if prompt:
            fields["prompt"] = prompt

        parts = []
        for key, value in fields.items():
            parts.append(
                f"--{boundary}\r\n"
                f'Content-Disposition: form-data; name="{key}"\r\n\r\n'
                f"{value}\r\n".encode("utf-8")
            )
        parts.append(
            f"--{boundary}\r\n"
            'Content-Disposition: form-data; name="file"; filename="audio.wav"\r\n'
            "Content-Type: audio/wav\r\n\r\n".encode("utf-8")
        )
        parts.append(audio_bytes)
        parts.append(f"\r\n--{boundary}--\r\n".encode("utf-8"))
        payload = b"".join(parts)

        headers = {"Content-Type": f"multipart/form-data; boundary={boundary}"}
        if self._api_key:
            headers["Authorization"] = f"Bearer {self._api_key}"
        req = urllib.request.Request(self._url, data=payload, headers=headers, method="POST")
        try:
            with urllib.request.urlopen(req, timeout=self._timeout_s) as response:
                raw = response.read().decode("utf-8", errors="replace")
        except urllib.error.HTTPError as error:
            detail = error.read().decode("utf-8", errors="replace")[:500]
            raise RuntimeError(f"remote ASR HTTP {error.code}: {detail}") from error
        except urllib.error.URLError as error:
            raise RuntimeError(f"remote ASR unreachable at {self._url}: {error.reason}") from error
        try:
            parsed = json.loads(raw)
        except (json.JSONDecodeError, ValueError) as error:
            raise RuntimeError(f"remote ASR returned non-JSON: {raw[:200]}") from error
        if not isinstance(parsed, dict) or not isinstance(parsed.get("text"), str):
            raise RuntimeError("remote ASR response is missing `text`")
        return _result(
            parsed["text"],
            language=parsed.get("language") or language or "auto",
            backend=self.name,
            model=parsed.get("model") or self._model,
        )


def _mlx_whisper_available() -> bool:
    try:
        import mlx_whisper  # type: ignore  # noqa: F401

        return True
    except ImportError:
        return False


def _faster_whisper_available() -> bool:
    try:
        import faster_whisper  # type: ignore  # noqa: F401

        return True
    except ImportError:
        return False


def resolve_backend(
    name: str = "auto",
    model: Optional[str] = None,
    remote_url: Optional[str] = None,
) -> AsrBackend:
    """Resolve a backend by name, honoring ``auto`` selection semantics.

    ``auto`` prefers ``mlx`` on Apple Silicon when ``mlx_whisper`` is
    importable, then ``faster`` when ``faster_whisper`` is importable, then the
    remote proxy when ``--remote-url`` / ``ZENFORGE_REMOTE_ASR_URL`` is set,
    and finally the deterministic mock backend.
    """
    choice = (name or "auto").strip().lower()
    env_remote_url = remote_url or os.environ.get("ZENFORGE_REMOTE_ASR_URL")

    if choice == "auto":
        is_apple_silicon = platform.system() == "Darwin" and platform.machine() == "arm64"
        if is_apple_silicon and _mlx_whisper_available():
            LOG.info("auto-selected mlx backend (Apple Silicon with mlx_whisper)")
            return MlxWhisperBackend(model=model or DEFAULT_MLX_MODEL)
        if _faster_whisper_available():
            LOG.info("auto-selected faster backend (faster_whisper)")
            return FasterWhisperBackend(model=model or DEFAULT_FASTER_MODEL)
        if env_remote_url:
            LOG.info("auto-selected remote backend (%s)", env_remote_url)
            return RemoteProxyAsrBackend(
                remote_url=env_remote_url, model=model or DEFAULT_REMOTE_MODEL
            )
        LOG.warning(
            "auto-selected mock backend: no MLX/Faster-Whisper runtime and no "
            "ZENFORGE_REMOTE_ASR_URL configured; transcripts are deterministic placeholders"
        )
        return MockAsrBackend(model=model or "mock-asr-v1")

    if choice == "mlx":
        return MlxWhisperBackend(model=model or DEFAULT_MLX_MODEL)
    if choice == "faster":
        return FasterWhisperBackend(model=model or DEFAULT_FASTER_MODEL)
    if choice == "remote":
        return RemoteProxyAsrBackend(
            remote_url=env_remote_url or DEFAULT_REMOTE_URL,
            model=model or DEFAULT_REMOTE_MODEL,
        )
    if choice == "mock":
        return MockAsrBackend(model=model or "mock-asr-v1")
    raise ValueError(f"unknown backend {name!r}; expected one of auto|mlx|faster|remote|mock")
