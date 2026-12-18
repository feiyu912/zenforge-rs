"""VLA inference backends for the ZenForge dual-backend computer-use worker.

Three concrete implementations of :class:`VlaBackend`:

- ``MockVlaBackend``: zero-dependency deterministic backend for E2E tests and CI.
- ``MlxVlaBackend``: Apple Silicon Metal inference through ``mlx_vlm`` (lazy import).
- ``VllmVlaBackend``: NVIDIA CUDA / remote OpenAI-compatible VLM via ``httpx`` (lazy import).

Every backend returns a ``HttpPredictResponse``-shaped dict matching the wire
contract in ``crates/zf-computer-use/src/vla.rs``.
"""

from __future__ import annotations

import base64
import json
import logging
import os
import platform
import re
import time
import urllib.error
import urllib.request
from dataclasses import dataclass, field
from typing import Any, Dict, List, Optional, Sequence, Tuple

LOG = logging.getLogger("vla-worker.backends")

DEFAULT_MLX_MODEL = "mlx-community/Qwen2.5-VL-7B-Instruct-4bit"
DEFAULT_VLLM_MODEL = "Qwen/Qwen2.5-VL-7B-Instruct"
DEFAULT_VLLM_URL = "http://127.0.0.1:8000/v1/chat/completions"

# Mirrors DEFAULT_TIMEOUT_MS in crates/zf-computer-use/src/vla.rs.
DEFAULT_DEADLINE_MS = 1500
# Mirrors STEP_INTERVAL_MS in crates/zf-computer-use/src/vla.rs.
DEFAULT_HOLD_MS = 33
MAX_STEPS_PER_CHUNK = 4

# Gesture names the controller understands in VlaActionStep.gesture
# (crates/zf-computer-use/src/types.rs). Unknown model output falls back to move.
KNOWN_GESTURES = frozenset({"move", "click", "hold", "release", "scroll"})

_TOKEN_RE = re.compile(r"[A-Za-z0-9_]+")
_NUMBER_RE = re.compile(r"[-+]?\d+(?:\.\d+)?")


@dataclass
class PredictResult:
    """Internal normalized prediction produced by every backend."""

    session_id: str
    frame_seq: int
    deadline_ms: int
    status: str
    steps: List[Dict[str, Any]] = field(default_factory=list)

    def to_wire(self) -> Dict[str, Any]:
        return {
            "session_id": self.session_id,
            "frame_seq": self.frame_seq,
            "deadline_ms": self.deadline_ms,
            "status": self.status,
            "steps": self.steps,
        }


def now_ms() -> int:
    return int(time.time() * 1000)


def sanitize_gesture(value: Any) -> str:
    """Normalize an arbitrary model gesture label to a known controller gesture."""
    if not isinstance(value, str):
        return "move"
    text = value.strip().lower()
    if not text:
        return "move"
    # Map common synonyms emitted by VLM policies onto controller gestures.
    aliases = {
        "tap": "click",
        "left_click": "click",
        "leftclick": "click",
        "double_click": "click",
        "right_click": "click",
        "press": "hold",
        "mouse_down": "hold",
        "mouse_up": "release",
        "drag": "hold",
        "scroll_up": "scroll",
        "scroll_down": "scroll",
        "wheel": "scroll",
        "pointer_move": "move",
        "mouse_move": "move",
        "hover": "move",
    }
    text = aliases.get(text, text)
    return text if text in KNOWN_GESTURES else "move"


def _clamp_int(value: Any, low: int, high: int, default: int = 0) -> int:
    try:
        number = int(round(float(value)))
    except (TypeError, ValueError):
        return default
    if high < low:
        high = low
    return max(low, min(high, number))


def _to_number(value: Any) -> Optional[float]:
    if isinstance(value, bool):
        return None
    if isinstance(value, (int, float)):
        return float(value)
    if isinstance(value, str):
        try:
            return float(value.strip())
        except ValueError:
            return None
    return None


def normalize_coordinates(
    x: Any, y: Any, width: int, height: int, normalized: bool
) -> Tuple[int, int]:
    """Map model coordinates to screen pixels clamped inside ``(width, height)``.

    When ``normalized`` is true the model emitted 0..1000 space (the convention
    used by Qwen2.5-VL / UI-TARS); otherwise the values are already pixels.
    """
    max_x = max(0, width - 1)
    max_y = max(0, height - 1)
    nx = _to_number(x)
    ny = _to_number(y)
    if nx is None:
        nx = 0.0
    if ny is None:
        ny = 0.0
    if normalized:
        px = nx / 1000.0 * float(width)
        py = ny / 1000.0 * float(height)
    else:
        px = nx
        py = ny
    return (
        _clamp_int(px, 0, max_x),
        _clamp_int(py, 0, max_y),
    )


def _is_normalized(x_num: Optional[float], y_num: Optional[float], width: int, height: int, text_hint: bool = False) -> bool:
    """Whether a coordinate pair should be interpreted as 0..1000 normalized space.

    The grounding prompt asks for pixel coordinates, but Qwen2.5-VL / UI-TARS
    style models often answer in the 0..1000 convention. Rules, in order:

    1. Anything outside 0..1000 is raw pixels (clamped later).
    2. A pair with any axis past the frame edge but within 1000 can only be
       normalized.
    3. Otherwise the pair is ambiguous; a model reply that mentions
       "normalized"/"0-1000" tips it to normalized, else pixels win.
    """
    if x_num is None or y_num is None:
        return False
    if not (0 <= x_num <= 1000 and 0 <= y_num <= 1000):
        return False
    if x_num > width or y_num > height:
        return True
    return text_hint


def _extract_json_candidates(text: str) -> List[str]:
    """Return JSON-looking substrings from a model reply, fenced blocks first."""
    candidates: List[str] = []
    if not text:
        return candidates
    for match in re.finditer(r"```(?:json)?\s*(.*?)```", text, re.DOTALL | re.IGNORECASE):
        block = match.group(1).strip()
        if block:
            candidates.append(block)
    stripped = text.strip()
    if stripped:
        candidates.append(stripped)
    # Fall back to the outermost { ... } or [ ... ] span.
    for opener, closer in (("{", "}"), ("[", "]")):
        start = text.find(opener)
        end = text.rfind(closer)
        if start != -1 and end > start:
            span = text[start : end + 1]
            if span not in candidates:
                candidates.append(span)
    return candidates


def _looks_like_action_obj(obj: Dict[str, Any]) -> bool:
    keys = {str(k).lower() for k in obj.keys()}
    return bool(
        {"x", "y"} <= keys
        or keys & {"steps", "step", "actions", "action", "gesture", "status", "done", "finished"}
    )


def extract_action_payload(text: str) -> Optional[Dict[str, Any]]:
    """Parse the structured action chunk from a VLM reply.

    Accepts a JSON object, a JSON array of steps, or a wrapped object such as
    ``{"steps": [...], "status": "done"}``. Returns ``None`` when no usable
    action structure can be recovered so the caller can fall back to a ``move``.
    """
    for candidate in _extract_json_candidates(text):
        try:
            parsed = json.loads(candidate)
        except (json.JSONDecodeError, ValueError):
            continue
        payload = _coerce_payload(parsed)
        if payload is not None:
            return payload
    return None


def _coerce_payload(parsed: Any) -> Optional[Dict[str, Any]]:
    if isinstance(parsed, list):
        steps = [item for item in parsed if isinstance(item, dict)]
        if steps:
            return {"steps": steps}
        return None
    if isinstance(parsed, dict):
        nested = parsed.get("action_chunk") or parsed.get("chunk")
        if isinstance(nested, dict):
            return _coerce_payload(nested)
        if isinstance(nested, list):
            return _coerce_payload(nested)
        if _looks_like_action_obj(parsed):
            return parsed
    return None


def parse_action_chunk(
    text: str,
    session_id: str,
    frame_seq: int,
    width: int,
    height: int,
    deadline_ms: Optional[int] = None,
    max_steps: int = MAX_STEPS_PER_CHUNK,
    default_hold_ms: int = DEFAULT_HOLD_MS,
) -> Dict[str, Any]:
    """Turn raw model text into an ``HttpPredictResponse``-shaped dict.

    Never raises: unparseable output degrades to a single clamped ``move`` step.
    Coordinates may be pixels or 0..1000 normalized (auto-detected per step).
    """
    payload = extract_action_payload(text) or {}
    deadline = deadline_ms if deadline_ms and deadline_ms > 0 else now_ms() + DEFAULT_DEADLINE_MS

    raw_steps: List[Dict[str, Any]] = []
    if isinstance(payload.get("steps"), list):
        raw_steps = [s for s in payload["steps"] if isinstance(s, dict)]
    elif isinstance(payload.get("actions"), list):
        raw_steps = [s for s in payload["actions"] if isinstance(s, dict)]
    elif isinstance(payload.get("action"), dict):
        raw_steps = [payload["action"]]
    elif "x" in payload and "y" in payload:
        raw_steps = [payload]

    steps: List[Dict[str, Any]] = []
    normalized_hint = bool(re.search(r"normali[sz]ed|0\s*[.\-]\s*1000", text or "", re.IGNORECASE))
    for raw in raw_steps[: max(1, max_steps)]:
        # Some models nest coordinates under "point": [x, y] or {"x", "y"}.
        point = raw.get("point") or raw.get("position") or raw.get("coords")
        x_val = raw.get("x")
        y_val = raw.get("y")
        if isinstance(point, (list, tuple)) and len(point) >= 2:
            x_val, y_val = point[0], point[1]
        elif isinstance(point, dict):
            x_val = point.get("x", x_val)
            y_val = point.get("y", y_val)

        x_num = _to_number(x_val)
        y_num = _to_number(y_val)
        px, py = normalize_coordinates(
            x_val,
            y_val,
            width,
            height,
            _is_normalized(x_num, y_num, width, height, normalized_hint),
        )

        gesture = sanitize_gesture(raw.get("gesture") or raw.get("action") or raw.get("type"))
        hold = raw.get("hold_ms", raw.get("hold", default_hold_ms))
        try:
            hold_int = max(0, int(hold))
        except (TypeError, ValueError):
            hold_int = default_hold_ms
        steps.append({"x": px, "y": py, "gesture": gesture, "hold_ms": hold_int})

    if not steps:
        # Degrade gracefully: park at the frame center with a neutral move.
        steps.append(
            {
                "x": max(0, width // 2 - 1),
                "y": max(0, height // 2 - 1),
                "gesture": "move",
                "hold_ms": default_hold_ms,
            }
        )

    status = _resolve_status(payload, text)
    return {
        "session_id": session_id,
        "frame_seq": frame_seq,
        "deadline_ms": deadline,
        "status": status,
        "steps": steps,
    }


def _resolve_status(payload: Dict[str, Any], text: str) -> str:
    raw = payload.get("status") or payload.get("state")
    if isinstance(raw, str):
        lowered = raw.strip().lower()
        if lowered in {"done", "impossible", "running"}:
            return lowered
    for key in ("done", "finished", "complete", "completed"):
        if isinstance(payload.get(key), bool):
            return "done" if payload[key] else "running"
    if payload.get("impossible") is True:
        return "impossible"
    lowered_text = (text or "").strip().lower()
    if lowered_text in {"done", "impossible"}:
        return lowered_text
    return "running"


def _decode_png_base64(png_base64: str) -> bytes:
    raw = (png_base64 or "").strip()
    if raw.startswith("data:"):
        comma = raw.find(",")
        if comma != -1:
            raw = raw[comma + 1 :]
    return base64.b64decode(raw)


def _frame_size(request: Dict[str, Any]) -> Tuple[int, int]:
    observation = request.get("observation") or {}
    width = observation.get("width") or 0
    height = observation.get("height") or 0
    try:
        return max(1, int(width)), max(1, int(height))
    except (TypeError, ValueError):
        return 1280, 800


def build_grounding_prompt(request: Dict[str, Any]) -> str:
    """Build a concise GUI-grounding prompt for a VLM policy."""
    observation = request.get("observation") or {}
    width = int(observation.get("width") or 0)
    height = int(observation.get("height") or 0)
    instruction = str(request.get("instruction") or "").strip()
    cursor = request.get("cursor") or observation.get("cursor") or {}
    cx = cursor.get("x")
    cy = cursor.get("y")
    button_down = bool(cursor.get("button_down"))
    cursor_pos = f"({cx}, {cy})" if cx is not None and cy is not None else "(unknown)"
    button_state = "down" if button_down else "up"
    return (
        "You are a GUI control policy. Given the screenshot and the user instruction, "
        "predict the next pointer action.\n"
        f"Screen size: {width}x{height} pixels.\n"
        f"Cursor position: {cursor_pos}, button: {button_state}.\n"
        f"Instruction: {instruction}\n"
        "Reply with ONLY a JSON object: "
        '{"status": "running"|"done"|"impossible", "steps": '
        '[{"x": <pixel x>, "y": <pixel y>, "gesture": '
        '"move"|"click"|"hold"|"release"|"scroll", "hold_ms": <ms>}]}. '
        "Coordinates must be integers in screen pixels."
    )


class VlaBackend:
    """Interface every VLA backend implements."""

    name: str = "base"

    def model_version(self) -> str:
        raise NotImplementedError

    def predict(self, request: Dict[str, Any]) -> Dict[str, Any]:
        raise NotImplementedError

    def close(self) -> None:
        return None


class MockVlaBackend(VlaBackend):
    """Deterministic zero-dependency backend for E2E verification and CI."""

    name = "mock"

    def __init__(self, model: str = "mock-vla-v1") -> None:
        self._model = model
        self._calls: Dict[str, int] = {}

    def model_version(self) -> str:
        return f"mock:{self._model}"

    def predict(self, request: Dict[str, Any]) -> Dict[str, Any]:
        observation = request.get("observation") or {}
        width, height = _frame_size(request)
        session_id = str(request.get("session_id") or "")
        frame_seq = int(observation.get("seq") or 0)
        instruction = str(request.get("instruction") or "")

        # Deterministic per-session sequence so repeated E2E runs can assert outputs.
        call_index = self._calls.get(session_id, 0)
        self._calls[session_id] = call_index + 1

        cursor = request.get("cursor") or observation.get("cursor") or {}
        try:
            cx = int(cursor.get("x", width // 2))
            cy = int(cursor.get("y", height // 2))
        except (TypeError, ValueError):
            cx, cy = width // 2, height // 2

        # Walk diagonally by a fixed step per call, clamped inside the frame.
        step_px = 16
        target_x = _clamp_int(cx + step_px * (call_index + 1), 0, max(0, width - 1), 0)
        target_y = _clamp_int(cy + step_px * (call_index + 1), 0, max(0, height - 1), 0)

        lowered = instruction.strip().lower()
        if lowered.startswith("done"):
            status = "done"
            steps = [{"x": target_x, "y": target_y, "gesture": "move", "hold_ms": DEFAULT_HOLD_MS}]
        elif lowered.startswith("impossible") or "cannot" in lowered:
            status = "impossible"
            steps = []
        else:
            status = "running" if call_index < 3 else "done"
            steps = [
                {"x": target_x, "y": target_y, "gesture": "move", "hold_ms": DEFAULT_HOLD_MS},
                {"x": target_x, "y": target_y, "gesture": "click", "hold_ms": DEFAULT_HOLD_MS * 2},
            ]

        return {
            "session_id": session_id,
            "frame_seq": frame_seq,
            "deadline_ms": now_ms() + DEFAULT_DEADLINE_MS,
            "status": status,
            "steps": steps,
        }


class MlxVlaBackend(VlaBackend):
    """Apple Silicon Metal backend powered by ``mlx_vlm`` (lazy import)."""

    name = "mlx"

    def __init__(self, model: str = DEFAULT_MLX_MODEL, max_tokens: int = 128) -> None:
        self._model_ref = model or DEFAULT_MLX_MODEL
        self._max_tokens = max_tokens
        self._mlx_vlm: Any = None
        self._model: Any = None
        self._processor: Any = None
        self._config: Any = None

    def model_version(self) -> str:
        return f"mlx:{self._model_ref}"

    def _ensure_loaded(self) -> None:
        if self._model is not None:
            return
        try:
            import mlx_vlm  # type: ignore
            from mlx_vlm import generate, load  # type: ignore
            from mlx_vlm.prompt_utils import apply_chat_template  # type: ignore
        except ImportError as error:  # pragma: no cover - depends on Apple Silicon host
            raise RuntimeError(
                "MLX backend requires the optional 'mlx' dependencies: "
                "`uv pip install -e 'workers/vla-worker[mlx]'` "
                f"(import error: {error})"
            ) from error
        LOG.info("loading MLX VLM model %s (this may download weights)...", self._model_ref)
        self._model, self._processor = load(self._model_ref)
        self._config = getattr(self._model, "config", None)
        self._mlx_vlm = {"generate": generate, "apply_chat_template": apply_chat_template}
        LOG.info("MLX VLM model loaded: %s", self._model_ref)

    def predict(self, request: Dict[str, Any]) -> Dict[str, Any]:
        self._ensure_loaded()
        from PIL import Image  # type: ignore
        import io

        observation = request.get("observation") or {}
        width, height = _frame_size(request)
        session_id = str(request.get("session_id") or "")
        frame_seq = int(observation.get("seq") or 0)
        png_b64 = observation.get("png_base64") or ""

        image = Image.open(io.BytesIO(_decode_png_base64(png_b64))).convert("RGB")
        prompt = build_grounding_prompt(request)
        formatted = self._mlx_vlm["apply_chat_template"](
            self._processor, self._config, prompt, num_images=1
        )
        started = now_ms()
        output = self._mlx_vlm["generate"](
            self._model,
            self._processor,
            formatted,
            image=[image],
            max_tokens=self._max_tokens,
            verbose=False,
        )
        elapsed = max(0, now_ms() - started)
        text = getattr(output, "text", output)
        # Give the controller a small extra budget above observed latency.
        deadline = now_ms() + max(DEFAULT_DEADLINE_MS, elapsed * 2 + 250)
        return parse_action_chunk(text, session_id, frame_seq, width, height, deadline_ms=deadline)

    def close(self) -> None:
        self._model = None
        self._processor = None


class VllmVlaBackend(VlaBackend):
    """OpenAI-compatible vision backend (local vLLM on CUDA or remote 5070 Ti node)."""

    name = "vllm"

    def __init__(
        self,
        model: str = DEFAULT_VLLM_MODEL,
        vllm_url: str = DEFAULT_VLLM_URL,
        api_key: Optional[str] = None,
        max_tokens: int = 128,
        timeout_s: float = 30.0,
    ) -> None:
        self._model = model or DEFAULT_VLLM_MODEL
        self._url = vllm_url or DEFAULT_VLLM_URL
        self._api_key = api_key or os.environ.get("ZENFORGE_VLLM_API_KEY")
        self._max_tokens = max_tokens
        self._timeout_s = timeout_s

    def model_version(self) -> str:
        return f"vllm:{self._model}"

    def _build_payload(self, request: Dict[str, Any]) -> Dict[str, Any]:
        observation = request.get("observation") or {}
        png_b64 = observation.get("png_base64") or ""
        data_uri = png_b64 if png_b64.startswith("data:") else f"data:image/png;base64,{png_b64}"
        prompt = build_grounding_prompt(request)
        return {
            "model": self._model,
            "max_tokens": self._max_tokens,
            "temperature": 0.0,
            "messages": [
                {
                    "role": "user",
                    "content": [
                        {"type": "text", "text": prompt},
                        {"type": "image_url", "image_url": {"url": data_uri}},
                    ],
                }
            ],
        }

    def predict(self, request: Dict[str, Any]) -> Dict[str, Any]:
        observation = request.get("observation") or {}
        width, height = _frame_size(request)
        session_id = str(request.get("session_id") or "")
        frame_seq = int(observation.get("seq") or 0)

        payload = json.dumps(self._build_payload(request)).encode("utf-8")
        headers = {"Content-Type": "application/json"}
        if self._api_key:
            headers["Authorization"] = f"Bearer {self._api_key}"

        req = urllib.request.Request(self._url, data=payload, headers=headers, method="POST")
        started = now_ms()
        try:
            with urllib.request.urlopen(req, timeout=self._timeout_s) as response:
                body = response.read().decode("utf-8")
        except urllib.error.HTTPError as error:
            detail = error.read().decode("utf-8", errors="replace")[:500]
            raise RuntimeError(f"vLLM HTTP {error.code}: {detail}") from error
        except urllib.error.URLError as error:
            raise RuntimeError(f"vLLM unreachable at {self._url}: {error.reason}") from error
        elapsed = max(0, now_ms() - started)

        text = _extract_chat_content(body)
        deadline = now_ms() + max(DEFAULT_DEADLINE_MS, elapsed * 2 + 250)
        return parse_action_chunk(text, session_id, frame_seq, width, height, deadline_ms=deadline)


def _extract_chat_content(body: str) -> str:
    try:
        parsed = json.loads(body)
    except (json.JSONDecodeError, ValueError):
        return body
    choices = parsed.get("choices") if isinstance(parsed, dict) else None
    if isinstance(choices, list) and choices:
        message = choices[0].get("message") or {}
        content = message.get("content")
        if isinstance(content, str):
            return content
        if isinstance(content, list):
            parts = [str(block.get("text", "")) for block in content if isinstance(block, dict)]
            return "".join(parts)
    return body


def _mlx_available() -> bool:
    try:
        import mlx_vlm  # type: ignore  # noqa: F401

        return True
    except ImportError:
        return False


def resolve_backend(
    name: str,
    *,
    model: Optional[str] = None,
    vllm_url: Optional[str] = None,
) -> VlaBackend:
    """Resolve a backend by name, honoring ``auto`` selection semantics.

    ``auto`` picks MLX when ``mlx_vlm`` is importable on Apple Silicon, else
    vLLM when a vLLM URL is configured, else the deterministic mock backend.
    """
    choice = (name or "auto").strip().lower()
    env_vllm_url = vllm_url or os.environ.get("ZENFORGE_VLLM_URL")

    if choice == "auto":
        is_apple_silicon = platform.system() == "Darwin" and platform.machine() == "arm64"
        if is_apple_silicon and _mlx_available():
            LOG.info("auto-selected mlx backend (Apple Silicon with mlx_vlm)")
            return MlxVlaBackend(model=model or DEFAULT_MLX_MODEL)
        if env_vllm_url:
            LOG.info("auto-selected vllm backend (%s)", env_vllm_url)
            return VllmVlaBackend(model=model or DEFAULT_VLLM_MODEL, vllm_url=env_vllm_url)
        LOG.warning(
            "auto-selected mock backend: no MLX runtime and no ZENFORGE_VLLM_URL configured; "
            "predictions are deterministic placeholders"
        )
        return MockVlaBackend(model=model or "mock-vla-v1")

    if choice == "mlx":
        return MlxVlaBackend(model=model or DEFAULT_MLX_MODEL)
    if choice == "vllm":
        return VllmVlaBackend(model=model or DEFAULT_VLLM_MODEL, vllm_url=env_vllm_url or DEFAULT_VLLM_URL)
    if choice == "mock":
        return MockVlaBackend(model=model or "mock-vla-v1")
    raise ValueError(f"unknown backend {name!r}; expected one of auto|mlx|vllm|mock")
