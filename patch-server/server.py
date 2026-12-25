#!/usr/bin/env python3
"""Friheim patch server (test/local component).

Presentation/DML only: serves static Friheim files from a read-only
directory over HTTP with Range support and request logging. It never
hosts official game data (GRF/System/BGM/client zip): the signed
manifest points players at the official/archived source, verified by
hash on the client side. Signing happens outside this container; the
private key is never in the image, the volume or git.
"""
import http.server, os, socketserver, sys
from urllib.parse import unquote, urlparse

# i18n: English is the source locale. Add locales as sibling dicts and
# select one here; HTTP error pages come from the stdlib (English).
MESSAGES = {
    "en": {
        "health": "ok\n",
        "log_prefix": "patch-server",
        "serving": "friheim patch server serving {root} on :{port}\n",
    },
}
STRINGS = MESSAGES["en"]

ROOT = os.environ.get("FRIHEIM_PATCH_ROOT", "/srv/friheim")
PORT = int(os.environ.get("FRIHEIM_PATCH_PORT", "8080"))

class Handler(http.server.SimpleHTTPRequestHandler):
    def __init__(self, *a, **kw):
        super().__init__(*a, directory=ROOT, **kw)
    def log_message(self, fmt, *args):
        sys.stderr.write("%s %s - %s\n" % (STRINGS["log_prefix"], self.address_string(), fmt % args))
    def do_GET(self):
        if urlparse(self.path).path == "/healthz":
            body = STRINGS["health"].encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/plain")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        # Range support for resumable downloads.
        range_header = self.headers.get("Range")
        path = self.translate_path(unquote(urlparse(self.path).path))
        if range_header and os.path.isfile(path):
            try:
                unit, _, spec = range_header.partition("=")
                start_s, _, end_s = spec.partition("-")
                size = os.path.getsize(path)
                start = int(start_s) if start_s else 0
                end = int(end_s) if end_s else size - 1
                end = min(end, size - 1)
                if unit.strip() != "bytes" or start > end or start >= size:
                    raise ValueError
            except ValueError:
                self.send_error(416)
                return
            self.send_response(206)
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("Accept-Ranges", "bytes")
            self.send_header("Content-Range", f"bytes {start}-{end}/{size}")
            self.send_header("Content-Length", str(end - start + 1))
            self.end_headers()
            with open(path, "rb") as f:
                f.seek(start)
                remaining = end - start + 1
                while remaining > 0:
                    chunk = f.read(min(65536, remaining))
                    if not chunk:
                        break
                    self.wfile.write(chunk)
                    remaining -= len(chunk)
            return
        super().do_GET()

if __name__ == "__main__":
    socketserver.ThreadingTCPServer.allow_reuse_address = True
    with socketserver.ThreadingTCPServer(("0.0.0.0", PORT), Handler) as httpd:
        sys.stderr.write(STRINGS["serving"].format(root=ROOT, port=PORT))
        httpd.serve_forever()
