#!/usr/bin/env python3
"""Run the lab ubsc against recorded UBS HTTP responses."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import parse_qsl, unquote, urlsplit


MODES = ("unconfigured", "legacy", "observe")
SURFACES = ("reason", "result", "buildinfo", "history", "jobs", "rebuild")


def digest(path):
    with open(path, "rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def target_key(path, allow_debug=False):
    target = urlsplit(path)
    query = parse_qsl(target.query, keep_blank_values=True)
    if allow_debug and query.count(("debug", "0")) == 1:
        query.remove(("debug", "0"))
    return unquote(target.path), sorted(query, key=lambda entry: entry[0])


def command_args(surface, target):
    project, package = target["project"], target["package"]
    repository, arch = target["repository"], target["arch"]
    if surface == "result":
        return ["prjresults", "--xml", project]
    if surface in ("buildinfo", "rebuild"):
        return [surface, project, package, repository, arch]
    path = f"/build/{project}/{repository}/{arch}"
    if surface == "jobs":
        return ["api", f"{path}/_jobhistory?package={package}"]
    return ["api", f"{path}/{package}/_{surface}"]


def run(client, reply, argv, surface):
    requests = []

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def capture(self):
            body = self.rfile.read(int(self.headers.get("Content-Length", "0")))
            requests.append({"method": self.command, "path": self.path, "body": body.decode()})
            expected = reply["request"]
            if (
                len(requests) != 1
                or self.command != expected["method"]
                or body
                or target_key(self.path) != target_key(expected["path"], surface == "buildinfo")
            ):
                self.send_error(400, "unexpected frozen request")
                return
            payload = reply["body"].encode()
            self.send_response(reply["status"])
            self.send_header("Content-Type", "application/xml")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)

        do_GET = do_POST = capture

    with tempfile.TemporaryDirectory() as tmp, HTTPServer(("127.0.0.1", 0), Handler) as server:
        api = f"http://127.0.0.1:{server.server_port}"
        root = Path(tmp)
        config = root / "oscrc"
        config.write_text(
            f"[general]\napiurl={api}\ncheck_for_request_on_action=0\nhttp_retries=1\n"
            f"[{api}]\nallow_http=1\noidc_token_store=file\n"
        )
        config.chmod(0o600)
        env = {
            "HOME": tmp,
            "PATH": os.environ["PATH"],
            "LANG": "C.UTF-8",
            "TZ": "UTC",
            "OSC_CONFIG": str(config),
            "XDG_CACHE_HOME": str(root / "cache"),
            "XDG_STATE_HOME": str(root / "state"),
        }
        server_thread = threading.Thread(target=server.serve_forever, daemon=True)
        server_thread.start()
        try:
            output = subprocess.run([*client, *argv], env=env, cwd=root, capture_output=True, timeout=15)
        finally:
            server.shutdown()
            server_thread.join()
    return {
        "argv": argv,
        "exit": output.returncode,
        "stdout": output.stdout.decode(),
        "stderr": output.stderr.decode(),
        "requests": requests,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("ubsc", type=Path)
    args = parser.parse_args()
    ubsc_path = args.ubsc.resolve(strict=True)
    ubsc = [str(ubsc_path)]
    compat = args.archive / "compat"
    target = json.loads((compat / "target.json").read_text())
    revision = json.loads((args.archive / "manifest.json").read_text())["revision"]
    client = {
        "version": subprocess.check_output([*ubsc, "--version"], text=True).strip(),
        "executable_sha256": digest(ubsc_path),
        "revision": revision,
    }
    for mode in MODES:
        directory = compat / mode
        observations = json.loads((directory / "ubs.json").read_text())
        commands = {}
        for surface in SURFACES:
            reply = observations[surface]
            argv = command_args(surface, target)
            commands[surface] = run(ubsc, reply, argv, surface)
        with (directory / "frozen.json").open("x") as output:
            json.dump({"ubsc": client, "commands": commands}, output, indent=2)
            output.write("\n")


if __name__ == "__main__":
    main()
