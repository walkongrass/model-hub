#!/usr/bin/env python3
"""Minimal OpenAI + Anthropic compatible upstream for local end-to-end tests."""
import json
import sys
from http.server import BaseHTTPRequestHandler, HTTPServer


class Handler(BaseHTTPRequestHandler):
    def log_message(self, fmt, *args):
        sys.stderr.write("[mock] " + (fmt % args) + "\n")

    def _json(self, status, payload):
        raw = json.dumps(payload, ensure_ascii=False).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def do_GET(self):
        if self.path.endswith("/models"):
            self._json(200, {"data": [{"id": "mock-model-a"}, {"id": "mock-model-b"}]})
        else:
            self._json(404, {"error": "not found"})

    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        body = json.loads(self.rfile.read(length).decode("utf-8") or "{}")
        sys.stderr.write("[mock] POST %s model=%s auth=%s\n" % (
            self.path, body.get("model"),
            self.headers.get("Authorization") or self.headers.get("x-api-key"),
        ))
        model = body.get("model", "mock-model-a")
        stream = body.get("stream", False)

        # 模拟第三方 Anthropic 兼容厂商：不认别家签名的 thinking 块，直接 400
        if self.path.endswith("/messages"):
            for msg in body.get("messages", []):
                content = msg.get("content")
                if isinstance(content, list) and any(
                    isinstance(b, dict) and b.get("type") in ("thinking", "redacted_thinking") for b in content
                ):
                    sys.stderr.write("[mock] reject thinking block\n")
                    self._json(400, {"type": "error", "error": {"type": "invalid_request_error",
                                      "message": "invalid thinking block signature"}})
                    return

        if self.path.endswith("/chat/completions"):
            if stream:
                self._sse([
                    {"model": model, "choices": [{"index": 0, "delta": {"role": "assistant"}, "finish_reason": None}]},
                    {"choices": [{"index": 0, "delta": {"content": "pong"}, "finish_reason": None}]},
                    {"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
                     "usage": {"prompt_tokens": 12, "completion_tokens": 7}},
                ])
            else:
                self._json(200, {
                    "id": "chatcmpl-mock", "object": "chat.completion", "model": model,
                    "choices": [{"index": 0, "message": {"role": "assistant", "content": "pong"}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 12, "completion_tokens": 7},
                })
        elif self.path.endswith("/messages"):
            if stream:
                self._sse([
                    {"type": "message_start", "message": {"id": "msg-mock", "model": model, "usage": {"input_tokens": 15, "output_tokens": 0}}},
                    {"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": ""}},
                    {"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "pondering"}},
                    {"type": "content_block_stop", "index": 0},
                    {"type": "content_block_start", "index": 1, "content_block": {"type": "text", "text": ""}},
                    {"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": "pong"}},
                    {"type": "content_block_stop", "index": 1},
                    {"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 9}},
                    {"type": "message_stop"},
                ])
            else:
                self._json(200, {
                    "id": "msg-mock", "type": "message", "role": "assistant", "model": model,
                    "content": [{"type": "text", "text": "pong"}], "stop_reason": "end_turn",
                    "usage": {"input_tokens": 15, "output_tokens": 9},
                })
        else:
            self._json(404, {"error": "not found"})

    def _sse(self, frames):
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.end_headers()
        for f in frames:
            self.wfile.write(("data: " + json.dumps(f) + "\n\n").encode("utf-8"))
            self.wfile.flush()
        self.wfile.write(b"data: [DONE]\n\n")
        self.wfile.flush()


if __name__ == "__main__":
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 9900
    print("mock upstream on http://127.0.0.1:%d/v1" % port, flush=True)
    HTTPServer(("127.0.0.1", port), Handler).serve_forever()
