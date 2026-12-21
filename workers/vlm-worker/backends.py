"""VLM inference backends for the ZenForge local vision-language worker.

Three concrete implementations of :class:`VlmBackend`:

- ``MockVlmBackend``: zero-dependency deterministic backend for E2E tests and CI.
- ``MlxVlmBackend``: Apple Silicon Metal inference through ``mlx_vlm`` (lazy import).
- ``RemoteProxyVlmBackend``: forwards OpenAI-compatible chat completions to a
  remote vLLM / Ollama endpoint (e.g. an RTX 5070 Ti node) over stdlib HTTP.

Every backend answers one OpenAI-shaped ``POST /v1/chat/completions`` payload,
so the worker speaks the same protocol as the vision chat endpoints consumed by
``zf-computer-use``.
"""

from __future__ import annotations

import base64
import json
import logging
import os
import platform
import threading
import urllib.error
import urllib.request
from typing import Any, Dict, List, Optional

LOG = logging.getLogger("vlm-worker.backends")

DEFAULT_MLX_MODEL = "mlx-community/Qwen2.5-VL-7B-Instruct-4bit"
DEFAULT_REMOTE_MODEL = "Qwen/Qwen2.5-VL-7B-Instruct"
DEFAULT_REMOTE_URL = "http://127.0.0.1:8000/v1/chat/completions"

# Distinctive markers from the system prompts used by zf-computer-use's
# perception and policy stages; they let the deterministic mock backend answer
# with a perception snapshot or a policy decision as appropriate.
PERCEPTION_PROMPT_MARKER = "perception stage"
POLICY_PROMPT_MARKER = "policy stage"


def normalize_chat_url(url: str) -> str:
    """Normalize a base URL or partial path into ``.../v1/chat/completions``."""
    trimmed = (url or "").strip().rstrip("/")
    if not trimmed:
        raise ValueError("empty remote VLM URL")
    if trimmed.endswith("/chat/completions"):
        return trimmed
    if trimmed.endswith("/v1"):
        return f"{trimmed}/chat/completions"
    return f"{trimmed}/v1/chat/completions"


def extract_text_content(content: Any) -> str:
    """Flatten an OpenAI message ``content`` (string or block list) to text."""
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        parts: List[str] = []
        for block in content:
            if isinstance(block, str):
                parts.append(block)
            elif isinstance(block, dict):
                text = block.get("text")
                if isinstance(text, str):
                    parts.append(text)
        return "\n".join(part for part in parts if part)
    return ""


def _messages(request: Dict[str, Any]) -> List[Dict[str, Any]]:
    messages = request.get("messages")
    if not isinstance(messages, list):
        return []
    return [m for m in messages if isinstance(m, dict)]


def _system_text(messages: List[Dict[str, Any]]) -> str:
    for message in messages:
        if message.get("role") == "system":
            text = extract_text_content(message.get("content"))
            if text:
                return text
    return ""


def _user_text(messages: List[Dict[str, Any]]) -> str:
    for message in reversed(messages):
        if message.get("role") == "user":
            text = extract_text_content(message.get("content"))
            if text:
                return text
    return ""


def _count_images(messages: List[Dict[str, Any]]) -> int:
    count = 0
    for message in messages:
        content = message.get("content")
        if isinstance(content, list):
            for block in content:
                if isinstance(block, dict) and block.get("type") == "image_url":
                    count += 1
    return count


def _image_urls(messages: List[Dict[str, Any]]) -> List[str]:
    urls: List[str] = []
    for message in messages:
        content = message.get("content")
        if not isinstance(content, list):
            continue
        for block in content:
            if not isinstance(block, dict) or block.get("type") != "image_url":
                continue
            image = block.get("image_url")
            url = image.get("url") if isinstance(image, dict) else image
            if isinstance(url, str) and url.strip():
                urls.append(url.strip())
    return urls


def decode_data_url(data_url: str) -> bytes:
    """Decode a ``data:image/...;base64,...`` URL into raw image bytes."""
    text = (data_url or "").strip()
    if not text.startswith("data:"):
        raise ValueError("not a data URL")
    comma = text.find(",")
    if comma == -1:
        raise ValueError("malformed data URL")
    return base64.b64decode(text[comma + 1 :], validate=True)


def classify_prompt(messages: List[Dict[str, Any]]) -> str:
    """Return ``"perception"`` or ``"policy"`` based on the system prompt."""
    system = _system_text(messages).lower()
    if POLICY_PROMPT_MARKER in system:
        return "policy"
    if PERCEPTION_PROMPT_MARKER in system:
        return "perception"
    return "policy"


def chat_completion_body(model: str, content: str) -> Dict[str, Any]:
    return {
        "id": "chatcmpl-local-vlm",
        "object": "chat.completion",
        "model": model,
        "choices": [
            {
                "index": 0,
                "message": {"role": "assistant", "content": content},
                "finish_reason": "stop",
            }
        ],
    }


class VlmBackend:
    """Interface every VLM backend implements."""

    name: str = "base"

    def model_name(self) -> str:
        raise NotImplementedError

    def complete(self, request: Dict[str, Any]) -> Dict[str, Any]:
        raise NotImplementedError

    def close(self) -> None:
        return None


class MockVlmBackend(VlmBackend):
    """Deterministic zero-dependency backend for E2E verification and CI."""

    name = "mock"

    def __init__(self, model: str = "mock-vlm-v1") -> None:
        self._model = model
        self._lock = threading.Lock()
        self._calls: Dict[str, int] = {}

    def model_name(self) -> str:
        return self._model

    def complete(self, request: Dict[str, Any]) -> Dict[str, Any]:
        messages = _messages(request)
        task = classify_prompt(messages)
        user_text = _user_text(messages)
        if task == "perception":
            content = self._perception_json(messages)
        else:
            content = self._policy_json(user_text)
        return chat_completion_body(self._model, content)

    def _perception_json(self, messages: List[Dict[str, Any]]) -> str:
        user_text = _user_text(messages)
        goal = ""
        for line in user_text.splitlines():
            if line.lower().startswith("goal:"):
                goal = line.split(":", 1)[1].strip()
                break
        images = _count_images(messages)
        summary = f"Mock screen showing the desktop for goal: {goal}" if goal else "Mock desktop screen"
        payload = {
            "summary": summary,
            "elements": [
                {
                    "role": "AXButton",
                    "title": "Continue",
                    "value": "",
                    "x": 100,
                    "y": 100,
                    "width": 120,
                    "height": 32,
                }
            ],
            "structured": {"mock": True, "images": images, "goal": goal},
        }
        return json.dumps(payload, separators=(",", ":"))

    def _policy_json(self, user_text: str) -> str:
        goal = ""
        for line in user_text.splitlines():
            if line.lower().startswith("goal:"):
                goal = line.split(":", 1)[1].strip()
                break
        key = goal or "session"
        with self._lock:
            call_index = self._calls.get(key, 0)
            self._calls[key] = call_index + 1
        lowered = goal.lower()
        if lowered.startswith("done") or call_index >= 2:
            return json.dumps({"action": "done", "summary": "mock task complete"}, separators=(",", ":"))
        if lowered.startswith("impossible") or "impossible" in lowered:
            return json.dumps(
                {"action": "impossible", "reason": "mock task impossible"}, separators=(",", ":")
            )
        # Rotate a click and a move so a mock-driven session makes real progress.
        if call_index == 0:
            return json.dumps({"action": "click", "x": 160, "y": 116}, separators=(",", ":"))
        return json.dumps({"action": "move", "x": 240, "y": 180}, separators=(",", ":"))


class MlxVlmBackend(VlmBackend):
    """Apple Silicon Metal backend powered by ``mlx_vlm`` (lazy import)."""

    name = "mlx"

    def __init__(self, model: str = DEFAULT_MLX_MODEL, max_tokens: int = 1024) -> None:
        self._model_ref = model or DEFAULT_MLX_MODEL
        self._max_tokens = max_tokens
        self._model: Any = None
        self._processor: Any = None
        self._config: Any = None
        self._mlx_vlm: Any = None
        self._lock = threading.Lock()

    def model_name(self) -> str:
        return self._model_ref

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
                "`uv pip install -e 'workers/vlm-worker[mlx]'` "
                f"(import error: {error})"
            ) from error
        LOG.info("loading MLX VLM model %s (this may download weights)...", self._model_ref)
        self._model, self._processor = load(self._model_ref)
        self._config = getattr(self._model, "config", None)
        self._mlx_vlm = {"generate": generate, "apply_chat_template": apply_chat_template}
        LOG.info("MLX VLM model loaded: %s", self._model_ref)

    def complete(self, request: Dict[str, Any]) -> Dict[str, Any]:
        from io import BytesIO

        from PIL import Image  # type: ignore

        messages = _messages(request)
        max_tokens = int(request.get("max_tokens") or self._max_tokens)

        with self._lock:
            self._ensure_loaded()

            prompt = _system_text(messages)
            user_text = _user_text(messages)
            prompt = f"{prompt}\n\n{user_text}".strip() if prompt else user_text

            images: List[Any] = []
            for url in _image_urls(messages):
                if not url.startswith("data:"):
                    raise ValueError("MLX backend only accepts data: image URLs")
                images.append(Image.open(BytesIO(decode_data_url(url))).convert("RGB"))

            if images:
                formatted = self._mlx_vlm["apply_chat_template"](
                    self._processor, self._config, prompt, num_images=len(images)
                )
                output = self._mlx_vlm["generate"](
                    self._model,
                    self._processor,
                    formatted,
                    image=images,
                    max_tokens=max_tokens,
                    verbose=False,
                )
            else:
                formatted = self._mlx_vlm["apply_chat_template"](
                    self._processor, self._config, prompt, num_images=0
                )
                output = self._mlx_vlm["generate"](
                    self._model,
                    self._processor,
                    formatted,
                    max_tokens=max_tokens,
                    verbose=False,
                )
            text = getattr(output, "text", output)

        return chat_completion_body(self._model_ref, str(text))

    def close(self) -> None:
        self._model = None
        self._processor = None
        self._config = None


class RemoteProxyVlmBackend(VlmBackend):
    """Forwards chat completions to a remote OpenAI-compatible vLLM/Ollama URL.

    The request body is relayed verbatim (with ``model`` defaulted when the
    client omitted it) so multimodal ``image_url`` blocks pass through
    untouched. The upstream response body is returned as the worker response.
    """

    name = "remote"

    def __init__(
        self,
        remote_url: str = DEFAULT_REMOTE_URL,
        model: str = DEFAULT_REMOTE_MODEL,
        api_key: Optional[str] = None,
        timeout_s: float = 60.0,
    ) -> None:
        self._url = normalize_chat_url(remote_url)
        self._model = model or DEFAULT_REMOTE_MODEL
        self._api_key = api_key or os.environ.get("ZENFORGE_REMOTE_VLM_API_KEY")
        self._timeout_s = timeout_s

    def model_name(self) -> str:
        return self._model

    def remote_url(self) -> str:
        return self._url

    def complete(self, request: Dict[str, Any]) -> Dict[str, Any]:
        body = dict(request)
        if not body.get("model"):
            body["model"] = self._model
        payload = json.dumps(body).encode("utf-8")
        headers = {"Content-Type": "application/json"}
        if self._api_key:
            headers["Authorization"] = f"Bearer {self._api_key}"

        req = urllib.request.Request(self._url, data=payload, headers=headers, method="POST")
        try:
            with urllib.request.urlopen(req, timeout=self._timeout_s) as response:
                raw = response.read().decode("utf-8", errors="replace")
        except urllib.error.HTTPError as error:
            detail = error.read().decode("utf-8", errors="replace")[:500]
            raise RuntimeError(f"remote VLM HTTP {error.code}: {detail}") from error
        except urllib.error.URLError as error:
            raise RuntimeError(f"remote VLM unreachable at {self._url}: {error.reason}") from error
        try:
            parsed = json.loads(raw)
        except (json.JSONDecodeError, ValueError) as error:
            raise RuntimeError(f"remote VLM returned non-JSON: {raw[:200]}") from error
        if not isinstance(parsed, dict) or not isinstance(parsed.get("choices"), list):
            raise RuntimeError("remote VLM response is missing `choices`")
        return parsed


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
    remote_url: Optional[str] = None,
) -> VlmBackend:
    """Resolve a backend by name, honoring ``auto`` selection semantics.

    ``auto`` prefers MLX when ``mlx_vlm`` is importable on Apple Silicon, then
    the remote proxy when ``--remote-url`` / ``ZENFORGE_REMOTE_VLM_URL`` is
    configured, and finally the deterministic mock backend.
    """
    choice = (name or "auto").strip().lower()
    env_remote_url = remote_url or os.environ.get("ZENFORGE_REMOTE_VLM_URL")

    if choice == "auto":
        is_apple_silicon = platform.system() == "Darwin" and platform.machine() == "arm64"
        if is_apple_silicon and _mlx_available():
            LOG.info("auto-selected mlx backend (Apple Silicon with mlx_vlm)")
            return MlxVlmBackend(model=model or DEFAULT_MLX_MODEL)
        if env_remote_url:
            LOG.info("auto-selected remote backend (%s)", env_remote_url)
            return RemoteProxyVlmBackend(
                remote_url=env_remote_url, model=model or DEFAULT_REMOTE_MODEL
            )
        LOG.warning(
            "auto-selected mock backend: no MLX runtime and no ZENFORGE_REMOTE_VLM_URL "
            "configured; responses are deterministic placeholders"
        )
        return MockVlmBackend(model=model or "mock-vlm-v1")

    if choice == "mlx":
        return MlxVlmBackend(model=model or DEFAULT_MLX_MODEL)
    if choice in {"remote", "vllm", "ollama"}:
        return RemoteProxyVlmBackend(
            remote_url=env_remote_url or DEFAULT_REMOTE_URL,
            model=model or DEFAULT_REMOTE_MODEL,
        )
    if choice == "mock":
        return MockVlmBackend(model=model or "mock-vlm-v1")
    raise ValueError(f"unknown backend {name!r}; expected one of auto|mlx|remote|mock")
