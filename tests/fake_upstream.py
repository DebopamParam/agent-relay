"""Stands in for the provider's Codex Responses endpoint in tests.

Records which credential each request carried, answers with a short streamed
message, and returns rate-limit headers like the real backend. The 5-hour usage rises by one point per
request so donation shares run out. Send
metadata.relay_test = "limit" in the body to get a usage-limit 429.
"""
from __future__ import annotations

import json
import sys
import time
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

SEEN = []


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
                     "session_id": self.headers.get("session_id"),
                     "all_headers": " ".join(f"{k}:{v}" for k, v in self.headers.items()),
                     "model": data.get("model")})
        limits = {"x-codex-primary-used-percent": f"{14.0 + len(SEEN) - 1:.1f}", "x-codex-secondary-used-percent": "37.0",
                  "x-codex-primary-reset-at": str(int(time.time()) + 3600),
                  "x-codex-secondary-reset-at": str(int(time.time()) + 86400)}
        if (data.get("metadata") or {}).get("relay_test") == "limit":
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


if __name__ == "__main__":
    ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), Handler).serve_forever()
