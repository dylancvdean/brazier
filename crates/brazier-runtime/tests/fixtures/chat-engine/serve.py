#!/usr/bin/env python3
"""Deterministic OpenAI chat worker used by daemon integration tests."""
import json
import os
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class Handler(BaseHTTPRequestHandler):
    def send_body(self, content_type, body):
        self.send_response(200)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path == "/health":
            self.send_body("application/json", b'{"status":"ready"}')
        elif self.path == "/v1/models":
            self.send_body("application/json", b'{"data":[{"id":"fixture"}]}')
        else:
            self.send_error(404)

    def do_POST(self):
        if self.path not in ("/v1/chat/completions", "/v1/embeddings"):
            self.send_error(404)
            return
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if request["model"] != "fixture" or os.getenv("BRAZIER_API_KEY"):
            self.send_error(400)
            return
        if self.path == "/v1/embeddings":
            inputs = request["input"]
            rows = [{"index": i, "embedding": [0.25, 0.75]} for i, _ in enumerate(inputs)]
            self.send_body("application/json", json.dumps({"data": rows}).encode())
        elif request.get("stream"):
            chunk = {"choices": [{"index": 0, "delta": {"content": "fixture reply"}}]}
            self.send_body("text/event-stream", ("data: " + json.dumps(chunk) + "\n\ndata: [DONE]\n\n").encode())
        else:
            self.send_body("application/json", b'{"choices":[{"message":{"role":"assistant","content":"fixture reply"},"finish_reason":"stop"}]}')


ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), Handler).serve_forever()
