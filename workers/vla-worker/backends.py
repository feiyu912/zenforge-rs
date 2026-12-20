"""VLA inference backends for the ZenForge dual-backend computer-use worker.

Four concrete implementations of :class:`VlaBackend`:

- ``MockVlaBackend``: zero-dependency deterministic backend for E2E tests and CI.
- ``MlxVlaBackend``: Apple Silicon Metal inference through ``mlx_vlm`` (lazy import).
- ``VllmVlaBackend``: NVIDIA CUDA / remote OpenAI-compatible VLM via ``httpx`` (lazy import).
- ``DexterVlaBackend``: Steelman Labs' official Dexter-1-0.8B policy through
  ``dexter_server.runner.ModelRunner`` (lazy import).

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
from pathlib import Path
from typing import Any, Dict, List, Optional, Sequence, Tuple

LOG = logging.getLogger("vla-worker.backends")

DEFAULT_MLX_MODEL = "mlx-community/Qwen2.5-VL-7B-Instruct-4bit"
DEFAULT_VLLM_MODEL = "Qwen/Qwen2.5-VL-7B-Instruct"
DEFAULT_DEXTER_MODEL = "SteelmanLabs/Dexter-1-0.8B"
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


def _dexter_click_gesture(
    left_this: bool, left_next: bool, right_this: bool, scroll: float
) -> str:
    """Map one Dexter action row onto a ZenForge controller gesture.

    Dexter rows carry the button/scroll state at each predicted frame; the
    ZenForge controller understands discrete ``move``/``click``/``hold``/
    ``release``/``scroll`` gestures, so button edges become ``click``/``hold``.
    """
    if left_this and not left_next:
        return "click"
    if left_this and left_next:
        return "hold"
    if right_this:
        return "click"
    if abs(scroll) >= 0.5:
        return "scroll"
    return "move"


def _dexter_row_to_step(
    row: Sequence[Any], next_row: Optional[Sequence[Any]], width: int, height: int, hold_ms: int
) -> Dict[str, Any]:
    def column(values: Sequence[Any], index: int) -> float:
        try:
            return float(values[index])
        except (TypeError, ValueError, IndexError):
            return 0.0

    x_norm = column(row, 0)
    y_norm = column(row, 1)
    left_this = column(row, 2) > 0.0
    right_this = column(row, 3) > 0.0
    scroll = column(row, 4)
    left_next = left_this if next_row is None else column(next_row, 2) > 0.0

    gesture = _dexter_click_gesture(left_this, left_next, right_this, scroll)
    # Dexter emits normalized 0..1 coordinates; map them onto the frame.
    px = _clamp_int(x_norm * float(max(0, width - 1)), 0, max(0, width - 1))
    py = _clamp_int(y_norm * float(max(0, height - 1)), 0, max(0, height - 1))
    return {"x": px, "y": py, "gesture": gesture, "hold_ms": hold_ms}


def dexter_actions_to_steps(
    actions: Any,
    width: int,
    height: int,
    hold_ms: int = DEFAULT_HOLD_MS,
    max_steps: int = MAX_STEPS_PER_CHUNK,
) -> List[Dict[str, Any]]:
    """Convert a Dexter ``FireResult.actions`` array into ZenForge steps.

    ``actions`` is a ``(chunk, 5)`` float array whose columns are
    ``[x_norm, y_norm, left, right, scroll]`` (or anything convertible via
    ``tolist()``). Rows are converted to screen pixels and gestures.
    """
    try:
        rows = actions.tolist() if hasattr(actions, "tolist") else list(actions)
    except (TypeError, ValueError):
        rows = []
    rows = [row for row in rows if isinstance(row, (list, tuple)) and len(row) >= 5]
    if not rows:
        return [
            {
                "x": max(0, width // 2 - 1),
                "y": max(0, height // 2 - 1),
                "gesture": "move",
                "hold_ms": hold_ms,
            }
        ]
    steps: List[Dict[str, Any]] = []
    limit = min(len(rows), max(1, max_steps))
    for index in range(limit):
        next_row = rows[index + 1] if index + 1 < len(rows) else None
        steps.append(
            _dexter_row_to_step(rows[index], next_row, width, height, hold_ms)
        )
    return steps


def dexter_status_to_status(
    task_status: Sequence[Any],
    complete_threshold: float = 0.6,
    impossible_threshold: float = 0.6,
) -> str:
    """Threshold Dexter ``(in_progress, complete, impossible)`` probabilities."""
    try:
        values = [float(value) for value in task_status]
    except (TypeError, ValueError):
        return "running"
    if len(values) < 3:
        return "running"
    complete = values[1]
    impossible = values[2]
    crosses_complete = complete >= complete_threshold
    crosses_impossible = impossible >= impossible_threshold
    if crosses_complete and (not crosses_impossible or complete >= impossible):
        return "done"
    if crosses_impossible:
        return "impossible"
    return "running"


def dexter_state_from_cursor(
    cursor: Optional[Dict[str, Any]],
    width: int,
    height: int,
    scroll: float = 0.0,
) -> List[float]:
    """Encode one ZenForge cursor sample as a Dexter observation state row.

    Dexter state rows are ``[x_norm, y_norm, left, right, scroll]``.
    """
    cursor = cursor or {}
    try:
        x = float(cursor.get("x", 0.0))
        y = float(cursor.get("y", 0.0))
    except (TypeError, ValueError):
        x, y = 0.0, 0.0
    x_norm = 0.0 if width <= 0 else max(0.0, min(1.0, x / float(width)))
    y_norm = 0.0 if height <= 0 else max(0.0, min(1.0, y / float(height)))
    button = 1.0 if cursor.get("button_down") else 0.0
    return [x_norm, y_norm, button, 0.0, float(scroll)]


def _dexter_history(
    request: Dict[str, Any], width: int, height: int
) -> Tuple[List[List[float]], List[float]]:
    """Build Dexter ``Fire.states`` / ``Fire.times`` from cursor history."""
    history = request.get("cursor_history")
    samples = [item for item in history if isinstance(item, dict)] if isinstance(history, list) else []
    if not samples:
        observation = request.get("observation") or {}
        cursor = request.get("cursor") or observation.get("cursor")
        if isinstance(cursor, dict):
            samples = [cursor]
    states = [dexter_state_from_cursor(sample, width, height) for sample in samples]
    if not states:
        states = [[0.0, 0.0, 0.0, 0.0, 0.0]]
    times: List[float] = []
    for sample in samples:
        try:
            times.append(float(sample.get("timestamp_ms") or 0.0) / 1000.0)
        except (TypeError, ValueError):
            times.append(0.0)
    while len(times) < len(states):
        times.append((times[-1] if times else 0.0) + 1.0 / 30.0)
    return states, times[-len(states) :]


def _extract_observation_bytes(observation: Dict[str, Any]) -> bytes:
    """Extract raw image bytes from ``png_base64``, ``png_bytes`` (list[int] or b64), or ``image_base64``."""
    b64 = observation.get("png_base64") or observation.get("image_base64")
    if isinstance(b64, str) and b64.strip():
        return _decode_png_base64(b64)
    raw_bytes = observation.get("png_bytes")
    if isinstance(raw_bytes, list) and raw_bytes:
        return bytes(raw_bytes)
    if isinstance(raw_bytes, (bytes, bytearray)) and raw_bytes:
        return bytes(raw_bytes)
    if isinstance(raw_bytes, str) and raw_bytes.strip():
        return _decode_png_base64(raw_bytes)
    return b""


_DEXTER_GRIDS: Tuple[Tuple[int, int], ...] = (
    (800, 608),
    (864, 576),
    (896, 544),
    (960, 512),
)


def _pick_dexter_grid(width: int, height: int) -> Tuple[int, int]:
    """Pick the Dexter-1 served capture grid whose aspect ratio best matches the screenshot."""
    ratio = width / max(1, height)
    return min(_DEXTER_GRIDS, key=lambda wh: abs((wh[0] / wh[1]) - ratio))


def _dexter_jpeg_from_observation(observation: Dict[str, Any]) -> bytes:
    """Decode an observation screenshot, resize to a Dexter-1 served grid, and encode as JPEG."""
    import io

    from PIL import Image  # type: ignore

    raw = _extract_observation_bytes(observation)
    if not raw:
        raise ValueError("observation has no png_base64 or png_bytes image")
    with Image.open(io.BytesIO(raw)) as image:
        rgb = image.convert("RGB")
        target = _pick_dexter_grid(rgb.width, rgb.height)
        if (rgb.width, rgb.height) != target:
            rgb = rgb.resize(target, Image.Resampling.BILINEAR)
        buffer = io.BytesIO()
        rgb.save(buffer, format="JPEG", quality=85)
        return buffer.getvalue()


def _dexter_jpeg_from_png_base64(png_base64: str) -> bytes:
    """Decode a base64 PNG screenshot and re-encode it as JPEG for ``Fire``."""
    return _dexter_jpeg_from_observation({"png_base64": png_base64})


def _select_dexter_device() -> str:
    """Apple Silicon runs Dexter-1 on MLX; CUDA hosts use the GPU, else CPU."""
    if platform.system() == "Darwin" and platform.machine() == "arm64":
        return "mlx"
    try:
        import torch  # type: ignore

        if torch.cuda.is_available():
            return "cuda:0"
    except Exception:  # noqa: BLE001 - torch is optional
        pass
    return "cpu"


class DexterVlaBackend(VlaBackend):
    """Steelman Labs Dexter-1-0.8B policy via ``dexter_server.runner``."""

    name = "dexter"

    def __init__(
        self,
        model: str = DEFAULT_DEXTER_MODEL,
        device: Optional[str] = None,
        hold_ms: int = DEFAULT_HOLD_MS,
    ) -> None:
        self._model_ref = model or DEFAULT_DEXTER_MODEL
        self._device = device
        self._hold_ms = hold_ms
        self._runner: Any = None
        self._fire_cls: Any = None
        self._format_task_prompt: Any = None
        self._thresholds: Tuple[float, float] = (0.6, 0.6)

    def model_version(self) -> str:
        return f"dexter:{self._model_ref}"

    def _ensure_loaded(self) -> None:
        if self._runner is not None:
            return
        try:
            from dexter_model.episode import format_task_prompt  # type: ignore
            from dexter_server.config import (  # type: ignore
                CAPTURE_SIZES,
                MODEL_REPO,
                SETTINGS_FILE,
            )
            from dexter_server.model_settings import load_model_settings  # type: ignore
            from dexter_server.runner import (  # type: ignore
                Fire,
                download_model_dir,
            )
            from dexter_server.server import load_runner  # type: ignore
        except ImportError as error:  # pragma: no cover - depends on host setup
            raise RuntimeError(
                "Dexter backend requires the Steelman Labs `dexter_server` package "
                "on sys.path (run with the dexter venv): "
                f"{error}"
            ) from error

        model_dir = Path(self._model_ref).expanduser()
        if self._model_ref == MODEL_REPO or not model_dir.exists():
            override = os.environ.get("ZENFORGE_DEXTER_MODEL_DIR")
            model_dir = (
                Path(override).expanduser() if override else download_model_dir()
            )
        settings = load_model_settings(model_dir / SETTINGS_FILE)
        self._thresholds = (
            float(settings.step_status.complete),
            float(settings.step_status.impossible),
        )
        device = self._device or _select_dexter_device()
        LOG.info("loading Dexter-1 model %s on %s", self._model_ref, device)
        self._runner = load_runner(model_dir, device)
        self._fire_cls = Fire
        self._format_task_prompt = format_task_prompt
        LOG.info("Dexter-1 model loaded on %s", device)

    def predict(self, request: Dict[str, Any]) -> Dict[str, Any]:
        self._ensure_loaded()
        observation = request.get("observation") or {}
        width, height = _frame_size(request)
        session_id = str(request.get("session_id") or "")
        frame_seq = int(observation.get("seq") or 0)

        jpeg = _dexter_jpeg_from_observation(observation)
        if not hasattr(self, "_prev_jpegs"):
            self._prev_jpegs: Dict[str, bytes] = {}
        prev_jpeg = self._prev_jpegs.get(session_id, jpeg)
        if len(self._prev_jpegs) > 16:
            self._prev_jpegs.clear()
        self._prev_jpegs[session_id] = jpeg

        raw_states, raw_times = _dexter_history(request, width, height)
        n_hist = int(getattr(self._runner.model_config, "n_history_cursor_states", len(raw_states)))
        action_dim = int(getattr(self._runner.model_config, "action_dim", 5))
        def _fit_row(row: List[float]) -> List[float]:
            if len(row) >= action_dim:
                return row[:action_dim]
            return row + [0.0] * (action_dim - len(row))
        fitted = [_fit_row(r) for r in raw_states]
        if len(fitted) < n_hist:
            pad_n = n_hist - len(fitted)
            states = [fitted[0]] * pad_n + fitted
            times = [raw_times[0]] * pad_n + raw_times
        else:
            states = fitted[-n_hist:]
            times = raw_times[-n_hist:]

        instruction = str(request.get("instruction") or "").strip()
        task = (
            self._format_task_prompt(instruction, "pc", width, height)
            if instruction
            else instruction
        )
        fire = self._fire_cls(
            jpegs=[prev_jpeg, jpeg],
            states=states,
            times=times,
            instruction_start=times[0],
            task=task,
        )

        import asyncio

        started = now_ms()
        result = asyncio.run(self._runner.fire(fire))
        elapsed = max(0, now_ms() - started)
        steps = dexter_actions_to_steps(
            result.actions, width, height, hold_ms=self._hold_ms
        )
        status = dexter_status_to_status(
            result.task_status, self._thresholds[0], self._thresholds[1]
        )
        deadline = now_ms() + max(DEFAULT_DEADLINE_MS, elapsed * 2 + 250)
        return {
            "session_id": session_id,
            "frame_seq": frame_seq,
            "deadline_ms": deadline,
            "status": status,
            "steps": steps,
        }

    def warmup(self) -> None:
        self._ensure_loaded()

    def close(self) -> None:
        self._runner = None


def _dexter_available() -> bool:
    try:
        import dexter_server.runner  # type: ignore  # noqa: F401

        return True
    except ImportError:
        return False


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

    ``auto`` prefers Dexter-1 when ``dexter_server`` is importable, then MLX
    when ``mlx_vlm`` is importable on Apple Silicon, then vLLM when a vLLM URL
    is configured, and finally the deterministic mock backend.
    """
    choice = (name or "auto").strip().lower()
    env_vllm_url = vllm_url or os.environ.get("ZENFORGE_VLLM_URL")

    if choice == "auto":
        if _dexter_available():
            LOG.info("auto-selected dexter backend (dexter_server importable)")
            return DexterVlaBackend(model=model or DEFAULT_DEXTER_MODEL)
        is_apple_silicon = platform.system() == "Darwin" and platform.machine() == "arm64"
        if is_apple_silicon and _mlx_available():
            LOG.info("auto-selected mlx backend (Apple Silicon with mlx_vlm)")
            return MlxVlaBackend(model=model or DEFAULT_MLX_MODEL)
        if env_vllm_url:
            LOG.info("auto-selected vllm backend (%s)", env_vllm_url)
            return VllmVlaBackend(model=model or DEFAULT_VLLM_MODEL, vllm_url=env_vllm_url)
        LOG.warning(
            "auto-selected mock backend: no Dexter/MLX runtime and no ZENFORGE_VLLM_URL configured; "
            "predictions are deterministic placeholders"
        )
        return MockVlaBackend(model=model or "mock-vla-v1")

    if choice == "dexter":
        return DexterVlaBackend(model=model or DEFAULT_DEXTER_MODEL)
    if choice == "mlx":
        return MlxVlaBackend(model=model or DEFAULT_MLX_MODEL)
    if choice == "vllm":
        return VllmVlaBackend(model=model or DEFAULT_VLLM_MODEL, vllm_url=env_vllm_url or DEFAULT_VLLM_URL)
    if choice == "mock":
        return MockVlaBackend(model=model or "mock-vla-v1")
    raise ValueError(f"unknown backend {name!r}; expected one of auto|dexter|mlx|vllm|mock")
