#!/usr/bin/env python3
"""Tiny logging relay for Claude Code traffic (localhost only).

Listens on 127.0.0.1:8899, records every request (headers masked) + body,
forwards to api.anthropic.com over real TLS, relays the response back.
Captures (credential headers masked, bodies in full) land in CAP_DIR with
0600 perms; a one-line status per request is printed.
"""
import http.client
import json
import os
import ssl
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

CAP_DIR = os.environ.get("CAP_DIR") or os.path.expanduser("~/.cache/cc_capture")
os.makedirs(CAP_DIR, mode=0o700, exist_ok=True)
REDACT = {"authorization", "cookie", "x-api-key", "anthropic-api-key"}
n = 0


def _private(path, flags):
    """Opener that creates capture files readable by the owner only."""
    return os.open(path, flags, 0o600)


def dump(method, path, headers, body, status, dur):
    global n
    n += 1
    hdrs = dict(headers)
    masked = {
        k: (v[:14] + "…REDACTED" if k.lower() in REDACT else v) for k, v in hdrs.items()
    }
    raw = {
        "n": n,
        "ts": time.strftime("%H:%M:%S"),
        "method": method,
        "path": path,
        "headers": hdrs,
        "body": body.decode("utf-8", "replace"),
        "status": status,
        "dur_s": round(dur, 2),
    }
    safe = {**raw, "headers": masked}
    with open(f"{CAP_DIR}/raw_{n:03d}.json", "w", opener=_private) as f:
        json.dump(safe, f, indent=1)
    with open(f"{CAP_DIR}/summary.log", "a", opener=_private) as f:
        f.write(json.dumps(safe) + "\n")
    print(f"[cap] #{n} {method} {path} -> {status} ({dur:.1f}s)", flush=True)


class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def _relay(self):
        t0 = time.time()
        length = int(self.headers.get("Content-Length") or 0)
        body = self.rfile.read(length) if length else b""
        hdrs = {
            k: v
            for k, v in self.headers.items()
            if k.lower() not in ("host", "connection", "content-length", "transfer-encoding")
        }
        ctx = ssl.create_default_context()
        conn = http.client.HTTPSConnection("api.anthropic.com", timeout=180, context=ctx)
        try:
            conn.request(self.command, self.path, body=body or None, headers=hdrs)
            resp = conn.getresponse()
            data = resp.read()  # buffers SSE until end; fine for one-shot captures
            self.send_response(resp.status)
            for k, v in resp.getheaders():
                if k.lower() not in ("transfer-encoding", "connection", "content-length"):
                    self.send_header(k, v)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
            dump(self.command, self.path, self.headers, body, resp.status, time.time() - t0)
        except Exception as e:  # noqa: BLE001
            print(f"[cap] upstream error: {e}", file=sys.stderr, flush=True)
            try:
                self.send_error(502, str(e))
            except Exception:  # noqa: BLE001
                pass
        finally:
            conn.close()

    do_GET = do_POST = do_PUT = do_DELETE = _relay

    def log_message(self, *a):  # silence default spam
        pass


if __name__ == "__main__":
    print(f"[cap] relay on http://127.0.0.1:8899 -> api.anthropic.com, dir={CAP_DIR}", flush=True)
    ThreadingHTTPServer(("127.0.0.1", 8899), H).serve_forever()
