"""Stands in for the providers in tests: Codex Responses at /responses and
Claude Messages at /v1/messages.

Records which credential each request carried, answers with a short streamed
message, and returns rate-limit headers like the real backends. The 5-hour usage
rises by one point per request of each login so donation shares run out. Send
client_metadata.relay_test = "limit" (Codex) or metadata.user_id = "relay_test:limit" (Claude)
in the body to get a usage-limit 429, or relay_test = "slow" for a slow answer. A login
whose token contains "expired" gets a 401.
"""
from __future__ import annotations

import json
import sys
import time
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

SEEN = []
# client_metadata.relay_test = "slow" holds the answer this long: longer than the gateway once
# waited for a donor to pick a request up before calling it offline.
SLOW_SECONDS = 21


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def do_GET(self):
        body = json.dumps(SEEN).encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("Content-Length", "0")))
        data = json.loads(body)
        SEEN.append({"path": self.path, "authorization": self.headers.get("Authorization"),
                     "account": self.headers.get("ChatGPT-Account-ID"),
                     "session_id": self.headers.get("session_id") or self.headers.get("X-Claude-Code-Session-Id"),
                     "beta": self.headers.get("anthropic-beta"),
                     "all_headers": " ".join(f"{k}:{v}" for k, v in self.headers.items()),
                     "model": data.get("model"), "body": data})
        if "expired" in (self.headers.get("Authorization") or ""):
            raw = json.dumps({"error": {"type": "invalid_token", "message": "token expired"}}).encode()
            self.send_response(401)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)
            return
        if (data.get("client_metadata") or {}).get("relay_test") == "slow":
            time.sleep(SLOW_SECONDS)
        if self.path.startswith("/v1/messages"):
            self.messages(data)
            return
        n = sum(1 for s in SEEN if s["authorization"] == SEEN[-1]["authorization"])  # this login's requests
        limits = {"x-codex-primary-used-percent": f"{14.0 + n - 1:.1f}", "x-codex-secondary-used-percent": "37.0",
                  "x-codex-primary-reset-at": str(int(time.time()) + 3600),
                  "x-codex-secondary-reset-at": str(int(time.time()) + 86400)}
        if (data.get("client_metadata") or {}).get("relay_test") == "limit":
            raw = json.dumps({"error": {"type": "usage_limit_reached", "message": "limit"}}).encode()
            self.send_response(429)
            for k, v in limits.items():
                self.send_header(k, v)
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        for k, v in limits.items():
            self.send_header(k, v)
        self.send_header("Connection", "close")
        self.end_headers()
        rid = "resp_" + uuid.uuid4().hex
        seq = 0

        def event(kind, **values):
            nonlocal seq
            self.wfile.write(f"event: {kind}\ndata: {json.dumps({'type': kind, 'sequence_number': seq, **values})}\n\n".encode())
            self.wfile.flush()
            seq += 1
        text = "RELAY_OK"
        item = {"id": "msg_" + rid, "type": "message", "role": "assistant", "status": "completed",
                "content": [{"type": "output_text", "text": text, "annotations": []}]}
        response = {"id": rid, "object": "response", "created_at": int(time.time()),
                    "status": "in_progress", "model": data.get("model"), "output": []}
        event("response.created", response=response)
        event("response.output_item.added", output_index=0, item={**item, "status": "in_progress", "content": []})
        event("response.content_part.added", output_index=0, content_index=0, item_id=item["id"],
              part={"type": "output_text", "text": "", "annotations": []})
        for piece in ("RELAY", "_OK"):
            time.sleep(0.05)
            event("response.output_text.delta", output_index=0, content_index=0, item_id=item["id"], delta=piece)
        event("response.output_text.done", output_index=0, content_index=0, item_id=item["id"], text=text)
        event("response.content_part.done", output_index=0, content_index=0, item_id=item["id"], part=item["content"][0])
        event("response.output_item.done", output_index=0, item=item)
        response.update(status="completed", output=[item], usage={
            "input_tokens": 1200, "input_tokens_details": {"cached_tokens": 1024},
            "output_tokens": 30, "output_tokens_details": {"reasoning_tokens": 0}, "total_tokens": 1230})
        event("response.completed", response=response)
        self.close_connection = True

    def messages(self, data):
        n = sum(1 for s in SEEN if s["path"].startswith("/v1/messages"))
        limits = {"anthropic-ratelimit-unified-status": "allowed",
                  "anthropic-ratelimit-unified-5h-utilization": f"{0.08 + (n - 1) / 100:.2f}",
                  "anthropic-ratelimit-unified-5h-reset": str(int(time.time()) + 3600),
                  "anthropic-ratelimit-unified-7d-utilization": "0.21",
                  "anthropic-ratelimit-unified-7d-reset": str(int(time.time()) + 86400)}
        if (data.get("metadata") or {}).get("user_id") == "relay_test:limit":
            raw = json.dumps({"type": "error", "error": {"type": "rate_limit_error", "message": "limit"}}).encode()
            self.send_response(429)
            for k, v in {**limits, "anthropic-ratelimit-unified-status": "rejected"}.items():
                self.send_header(k, v)
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        for k, v in limits.items():
            self.send_header(k, v)
        self.send_header("Connection", "close")
        self.end_headers()

        def event(kind, **values):
            self.wfile.write(f"event: {kind}\ndata: {json.dumps({'type': kind, **values})}\n\n".encode())
            self.wfile.flush()
        event("message_start", message={
            "id": "msg_" + uuid.uuid4().hex, "type": "message", "role": "assistant", "model": data.get("model"),
            "content": [], "stop_reason": None, "stop_sequence": None,
            "usage": {"input_tokens": 12, "cache_creation_input_tokens": 200,
                      "cache_read_input_tokens": 1800, "output_tokens": 1}})
        event("content_block_start", index=0, content_block={"type": "text", "text": ""})
        for piece in ("RELAY", "_OK"):
            time.sleep(0.05)
            event("content_block_delta", index=0, delta={"type": "text_delta", "text": piece})
        event("content_block_stop", index=0)
        event("message_delta", delta={"stop_reason": "end_turn", "stop_sequence": None}, usage={"output_tokens": 25})
        event("message_stop")
        self.close_connection = True


if __name__ == "__main__":
    ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), Handler).serve_forever()
