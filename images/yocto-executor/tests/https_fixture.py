# SPDX-License-Identifier: GPL-2.0-only
"""Local HTTPS source fixture for transport and native BitBake contracts."""

from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import shutil
import ssl
import subprocess
import sys
from threading import Thread


TOKEN = "Bearer " + "archive-fixture-only"
NESTED = "Basic Zml4dHVyZTpuZXN0ZWQ="
BODY = b"fixture"
PORT = 18443
REF = b"abcd" * 10


def create_certificate(root):
    subprocess.run([
        "openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2",
        "-subj", "/CN=localhost", "-addext", "subjectAltName=DNS:localhost,IP:127.0.0.1",
        "-keyout", root / "key.pem", "-out", root / "cert.pem",
    ], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path.endswith("/info/refs?service=git-upload-pack"):
            self.serve_git()
            return
        auth = self.headers.get("Authorization")
        self.server.requests.append((self.path, auth, self.headers.get("Cookie")))
        if self.path in self.server.redirects:
            if auth != TOKEN:
                self.send_error(401, "Authorization required")
                return
            self.send_response(302)
            self.send_header("Location", self.server.redirects[self.path])
            self.send_header("Set-Cookie", "session=must-not-be-forwarded")
            self.end_headers()
            return
        if self.path.partition("?")[0] in {"/releases/fixture.tar.gz", "/releases/nested/fixture.tar.gz"}:
            expected = NESTED if "/nested/" in self.path else TOKEN
            if auth != expected:
                self.send_error(401, "Authorization required")
                return
            self.send_response(200)
            self.send_header("Content-Length", str(len(BODY)))
            self.end_headers()
            self.wfile.write(BODY)
            return
        loader = self.server.loader
        if loader and self.path == f"/releases/{loader.name}":
            if auth != TOKEN:
                self.send_error(401, "Authorization required")
                return
            self.send_response(200)
            self.send_header("Content-Length", str(loader.stat().st_size))
            self.end_headers()
            with loader.open("rb") as source:
                shutil.copyfileobj(source, self.wfile)
            return
        self.send_error(404, "Not Found")

    def serve_git(self):
        path = self.path.removesuffix("/info/refs?service=git-upload-pack")
        headers = self.headers.get_all("Authorization", [])
        self.server.git_requests.append((path, headers))
        expected = NESTED if "/nested/" in path else TOKEN
        if headers != [expected]:
            self.send_error(401, "Authorization required")
            return
        if path in self.server.git_redirects:
            self.send_response(302)
            self.send_header("Location", self.server.git_redirects[path])
            self.end_headers()
            return

        def pkt(payload):
            return f"{len(payload) + 4:04x}".encode() + payload

        body = (pkt(b"# service=git-upload-pack\n") + b"0000"
                + pkt(REF + b" HEAD\0symref=HEAD:refs/heads/main\n")
                + pkt(REF + b" refs/heads/main\n") + b"0000")
        self.send_response(200)
        self.send_header("Content-Type", "application/x-git-upload-pack-advertisement")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


@contextmanager
def serve(root, port=0):
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.load_cert_chain(root / "cert.pem", root / "key.pem")
    with ThreadingHTTPServer(("127.0.0.1", port), Handler) as server:
        server.socket = tls.wrap_socket(server.socket, server_side=True)
        server.requests = []
        server.redirects = {}
        server.git_requests = []
        server.git_redirects = {}
        loaders = list((root / "loader").glob("*.tar.xz"))
        server.loader = loaders[0] if len(loaders) == 1 else None
        thread = Thread(target=server.serve_forever, kwargs={"poll_interval": 0.02})
        thread.start()
        try:
            yield server
        finally:
            server.shutdown()
            thread.join()


if __name__ == "__main__":
    with serve(Path("/ubs/previous"), PORT):
        sys.exit(subprocess.call(["/usr/bin/python3", "/opt/ubs/runner/main.py", "fetch"]))
