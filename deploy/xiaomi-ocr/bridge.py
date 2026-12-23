#!/usr/bin/env python3
"""WayPin-compatible HTTP bridge for Xiaomi-OCR-0 running in Ollama.

WayPin's reserved OCR API contract (v1):
  POST /ocr
  Content-Type: image/png
  Optional: Authorization: Bearer <key>
  Body: raw PNG bytes
  Response: {"text": "..."}

The bridge normalizes the image and calls Ollama using the same prompt,
image grid and generation options as Xiaomi-OCR-0's official
pipeline/ollama_backend.py. It depends only on the standard library and
Pillow.
"""
from __future__ import annotations

import base64
import hmac
import io
import json
import math
import os
import sys
import threading
import time
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any

from PIL import Image, ImageOps

OLLAMA_URL = os.environ.get("XIAOMI_OCR_URL", "http://127.0.0.1:11434").strip().rstrip("/")
MODEL = os.environ.get("XIAOMI_OCR_MODEL", "longwayxu/xiaomi-ocr-0:bf16").strip()
HOST = os.environ.get("WAYPIN_OCR_HOST", "127.0.0.1").strip()
PORT = int(os.environ.get("WAYPIN_OCR_PORT", "8787"))
API_KEY = os.environ.get("WAYPIN_OCR_API_KEY", "").strip()
MAX_TOKENS = int(os.environ.get("WAYPIN_OCR_MAX_TOKENS", "4096"))
NUM_CTX = int(os.environ.get("WAYPIN_OCR_NUM_CTX", "32768"))
TIMEOUT = float(os.environ.get("WAYPIN_OCR_TIMEOUT", "300"))
PROMPT = os.environ.get("WAYPIN_OCR_PROMPT", "Extract the text in the image.")
WARMUP = os.environ.get("WAYPIN_OCR_WARMUP", "1").strip().lower() not in {"0", "false", "no", "off"}
MAX_BODY = 32 * 1024 * 1024

_warm_lock = threading.Lock()
_warm_state = "pending" if WARMUP else "disabled"
_warm_error = ""


def log(message: str) -> None:
    print(f"[xiaomi-ocr-bridge] {message}", file=sys.stderr, flush=True)


def set_warm(state: str, error: str = "") -> None:
    global _warm_state, _warm_error
    with _warm_lock:
        _warm_state = state
        _warm_error = error


def warm_status() -> tuple[str, str]:
    with _warm_lock:
        return _warm_state, _warm_error


def prepare_image(raw: bytes) -> tuple[bytes, int]:
    """Match Xiaomi-OCR-0's 16px patch / 2x merge dynamic image grid."""
    with Image.open(io.BytesIO(raw)) as source:
        image = ImageOps.exif_transpose(source).convert("RGB")
    h, w = image.height, image.width
    if min(h, w) <= 0:
        raise ValueError("image has zero width or height")
    if max(h, w) / min(h, w) > 200:
        raise ValueError("image aspect ratio exceeds the Qwen3.5 limit of 200")
    factor, min_pixels, max_pixels = 32, 65536, 16777216
    rh, rw = round(h / factor) * factor, round(w / factor) * factor
    if rh * rw > max_pixels:
        beta = math.sqrt(h * w / max_pixels)
        rh = max(factor, math.floor(h / beta / factor) * factor)
        rw = max(factor, math.floor(w / beta / factor) * factor)
    elif rh * rw < min_pixels:
        beta = math.sqrt(min_pixels / (h * w))
        rh = math.ceil(h * beta / factor) * factor
        rw = math.ceil(w * beta / factor) * factor
    if image.size != (rw, rh):
        image = image.resize((rw, rh), Image.Resampling.BICUBIC)
    output = io.BytesIO()
    image.save(output, format="PNG")
    return output.getvalue(), rh * rw // (factor * factor)


def render_prompt(prompt: str) -> str:
    """HF single-user, one-image template with thinking disabled."""
    return (
        "<|im_start|>user\n[img-0]"
        + prompt.strip()
        + "<|im_end|>\n<|im_start|>assistant\nthinking\n\n</think>\n\n"
    )


def generate(png: bytes, visual_tokens: int, max_tokens: int, *, allow_truncated: bool = False) -> dict[str, Any]:
    if max_tokens < 1 or visual_tokens + max_tokens >= NUM_CTX:
        raise ValueError(
            f"image ({visual_tokens} visual tokens) + max_tokens ({max_tokens}) "
            f"exceeds num_ctx ({NUM_CTX})"
        )
    payload = {
        "model": MODEL,
        "prompt": render_prompt(PROMPT),
        "images": [base64.b64encode(png).decode("ascii")],
        "raw": True,
        "stream": False,
        "truncate": False,
        "options": {
            "temperature": 0,
            "repeat_penalty": 1,
            "seed": 0,
            "num_ctx": NUM_CTX,
            "num_predict": max_tokens,
        },
    }
    request = urllib.request.Request(
        OLLAMA_URL + "/api/generate",
        data=json.dumps(payload).encode("utf-8"),
        headers={"Content-Type": "application/json"},
    )
    try:
        with urllib.request.urlopen(request, timeout=TIMEOUT) as response:
            data = json.load(response)
    except urllib.error.HTTPError as exc:
        body = exc.read().decode("utf-8", errors="replace")[:500]
        raise RuntimeError(f"Ollama HTTP {exc.code}: {body}") from exc
    except urllib.error.URLError as exc:
        raise RuntimeError(f"Ollama is unavailable at {OLLAMA_URL}: {exc.reason}") from exc
    except TimeoutError as exc:
        raise RuntimeError(f"Ollama timed out after {TIMEOUT:g}s") from exc
    if data.get("error"):
        raise RuntimeError(str(data["error"]))
    if data.get("done_reason") == "length" and not allow_truncated:
        raise RuntimeError(
            f"model output was truncated (max_tokens={max_tokens}); "
            "increase WAYPIN_OCR_MAX_TOKENS or crop the image"
        )
    text = data.get("response", "")
    if not isinstance(text, str):
        text = str(text)
    prompt_tokens = data.get("prompt_eval_count", 0)
    completion_tokens = data.get("eval_count", 0)
    return {
        "text": text,
        "usage": {
            "prompt_tokens": prompt_tokens,
            "completion_tokens": completion_tokens,
            "total_tokens": prompt_tokens + completion_tokens,
        },
    }


def warmup() -> None:
    if not WARMUP:
        log("warmup disabled")
        return
    set_warm("warming")
    started = time.monotonic()
    log(f"warming model {MODEL} via {OLLAMA_URL}")
    try:
        image = Image.new("RGB", (256, 256), "white")
        raw = io.BytesIO()
        image.save(raw, format="PNG")
        png, visual_tokens = prepare_image(raw.getvalue())
        generate(png, visual_tokens, min(8, MAX_TOKENS), allow_truncated=True)
    except Exception as exc:
        set_warm("failed", str(exc))
        log(f"warmup failed after {time.monotonic() - started:.2f}s: {exc}")
        return
    set_warm("ready")
    log(f"warmup ready in {time.monotonic() - started:.2f}s")


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server_version = "WayPinXiaomiOcrBridge/1.0"

    def log_message(self, fmt: str, *args: Any) -> None:
        log(fmt % args)

    def send_json(self, status: int, payload: dict[str, Any]) -> None:
        body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        if self.close_connection:
            self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self) -> None:  # noqa: N802
        if self.path.split("?", 1)[0] != "/health":
            self.send_json(404, {"error": "not found"})
            return
        state, error = warm_status()
        payload: dict[str, Any] = {
            "status": "ok" if state in {"ready", "disabled"} else "warming" if state in {"pending", "warming"} else "degraded",
            "model": MODEL,
            "warmup": state,
            "max_tokens": MAX_TOKENS,
            "num_ctx": NUM_CTX,
            "auth": bool(API_KEY),
        }
        if error:
            payload["warmup_error"] = error
        self.send_json(200, payload)

    def do_POST(self) -> None:  # noqa: N802
        if self.path.split("?", 1)[0] != "/ocr":
            self.send_json(404, {"error": "not found"})
            return
        if API_KEY:
            supplied = self.headers.get("Authorization", "")
            expected = f"Bearer {API_KEY}"
            if not hmac.compare_digest(supplied, expected):
                self.close_connection = True
                self.send_json(401, {"error": "unauthorized"})
                return
        content_type = self.headers.get("Content-Type", "").split(";", 1)[0].strip().lower()
        if content_type != "image/png":
            self.close_connection = True
            self.send_json(415, {"error": "Content-Type must be image/png"})
            return
        try:
            length = int(self.headers.get("Content-Length", ""))
        except ValueError:
            self.send_json(411, {"error": "Content-Length required"})
            return
        if length <= 0:
            self.send_json(400, {"error": "empty request body"})
            return
        if length > MAX_BODY:
            self.close_connection = True
            self.send_json(413, {"error": f"request body exceeds {MAX_BODY} bytes"})
            return
        body = self.rfile.read(length)
        if len(body) != length:
            self.send_json(400, {"error": "incomplete request body"})
            return
        started = time.monotonic()
        try:
            png, visual_tokens = prepare_image(body)
        except Exception as exc:
            self.send_json(400, {"error": f"invalid PNG image: {exc}"})
            return
        try:
            result = generate(png, visual_tokens, MAX_TOKENS)
        except ValueError as exc:
            self.send_json(400, {"error": str(exc)})
            return
        except Exception as exc:
            log(f"OCR failed: {exc}")
            self.send_json(502, {"error": str(exc)})
            return
        text = result["text"]
        elapsed = time.monotonic() - started
        log(
            f"OCR ok bytes={length} prepared={len(png)} visual_tokens={visual_tokens} "
            f"elapsed={elapsed:.2f}s chars={len(text)}"
        )
        self.send_json(200, {"text": text, "model": MODEL, "usage": result["usage"]})


class Server(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True


def main() -> None:
    server = Server((HOST, PORT), Handler)
    log(f"listening on http://{HOST}:{PORT} -> {OLLAMA_URL} model={MODEL}")
    if WARMUP:
        threading.Thread(target=warmup, name="warmup", daemon=True).start()
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()


if __name__ == "__main__":
    main()
