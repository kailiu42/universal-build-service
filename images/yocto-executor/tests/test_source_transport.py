# SPDX-License-Identifier: GPL-2.0-only

from contextlib import redirect_stderr, redirect_stdout
import io
import json
from pathlib import Path
import ssl
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from https_fixture import BODY, NESTED, REF, TOKEN, create_certificate, serve

RUNNER = Path(__file__).resolve().parents[1] / "runner"
sys.path.insert(0, str(RUNNER))
from source_transport import (
    MAX_GRANTS_BYTES, TransportError, _git_config, download, load_grants, main, parse_https_url,
    validate_metadata_urls,
)


def grant(port, path="/releases", authorization=TOKEN):
    return dict(host="localhost", port=port, path_prefix=path, authorization=authorization)


class HTTPSDownloadTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        directory = tempfile.TemporaryDirectory()
        cls.addClassCleanup(directory.cleanup)
        cls.cert = Path(directory.name)
        create_certificate(cls.cert)

    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.output = self.root / "output"
        server = serve(self.cert)
        self.server = server.__enter__()
        self.addCleanup(server.__exit__, None, None, None)
        self.port = self.server.server_port
        self.base = f"https://localhost:{self.port}"

    def grants(self, *records):
        (self.root / "grants.json").write_text(json.dumps(records), encoding="utf-8")
        return load_grants(self.root)

    def invoke(self, url, grants):
        stderr, stdout = io.StringIO(), io.StringIO()
        with patch("source_transport.SYSTEM_CA", self.cert / "cert.pem"), \
                patch("source_transport.load_grants", return_value=grants), \
                patch.object(sys, "argv", ["source_transport.py", "-O", str(self.output),
                                           "-c", "-P", str(self.root), url, "--progress=dot", "-v"]), \
                redirect_stderr(stderr), redirect_stdout(stdout):
            code = main()
        self.assertEqual(stdout.getvalue(), "")
        for secret in (TOKEN, NESTED):
            self.assertNotIn(secret.partition(" ")[2], stderr.getvalue())
        return code, stderr.getvalue()

    def test_requires_grants_and_uses_longest_segment_prefix(self):
        grants = self.grants(grant(self.port), grant(self.port, "/releases/nested", NESTED))
        for path, auth in (("/releases/fixture.tar.gz", TOKEN),
                           ("/releases/nested/fixture.tar.gz?query=1", NESTED)):
            self.assertEqual(self.invoke(self.base + path, grants), (0, ""))
            self.assertEqual(self.output.read_bytes(), BODY)
            self.assertEqual(self.server.requests[-1], (path, auth, None))

        path = "/releases/fixture.tar.gz"
        for url, wrong_grants in (
            (self.base + path, {}),
            (self.base + path, self.grants(grant(self.port, "/release"))),
            (f"https://127.0.0.1:{self.port}{path}", grants),
            (self.base + path, self.grants(grant(443 if self.port != 443 else 444))),
        ):
            self.output.unlink(missing_ok=True)
            self.assertEqual(self.invoke(url, wrong_grants),
                             (1, "source download: HTTP 401\n"))
            self.assertEqual(self.server.requests[-1], (path, None, None))
            self.assertFalse(self.output.exists())

    def test_resolves_redirect_and_reselects_grant_without_cookies(self):
        self.server.redirects["/releases/start"] = "nested/fixture.tar.gz?redirect=1"
        grants = self.grants(grant(self.port), grant(self.port, "/releases/nested", NESTED))
        self.assertEqual(self.invoke(self.base + "/releases/start", grants), (0, ""))
        self.assertEqual(self.server.requests, [
            ("/releases/start", TOKEN, None),
            ("/releases/nested/fixture.tar.gz?redirect=1", NESTED, None),
        ])
        self.assertEqual(self.output.read_bytes(), BODY)

    def test_unsafe_redirect_never_issues_a_second_request(self):
        grants = self.grants(grant(self.port))
        with serve(self.cert) as other:
            for location in (
                "/releases-other/fixture.tar.gz",
                "/releases/%2e%2e/fixture.tar.gz",
                "/releases/%2f/fixture.tar.gz",
                f"//127.0.0.1:{self.port}/releases/fixture.tar.gz",
                f"https://localhost:{other.server_port}/releases/fixture.tar.gz",
                f"http://localhost:{self.port}/releases/fixture.tar.gz",
                f"https://user:secret@localhost:{self.port}/releases/fixture.tar.gz",
            ):
                with self.subTest(location=location):
                    self.server.requests.clear()
                    self.server.redirects["/releases/start"] = location
                    code, stderr = self.invoke(self.base + "/releases/start", grants)
                    self.assertEqual(code, 1)
                    self.assertIn("redirect", stderr)
                    self.assertNotIn("secret", stderr)
                    self.assertEqual(self.server.requests, [("/releases/start", TOKEN, None)])
                    self.assertEqual(other.requests, [])
                    self.assertFalse(self.output.exists())

    def test_rejects_untrusted_certificate_before_request(self):
        path = self.base + "/releases/fixture.tar.gz"
        other_ca = self.root / "other-ca"
        other_ca.mkdir()
        create_certificate(other_ca)
        with patch("source_transport.SYSTEM_CA", other_ca / "cert.pem"):
            with self.assertRaises(ssl.SSLCertVerificationError):
                download(path, self.output, self.grants(grant(self.port)))
        self.assertEqual(self.server.requests, [])
        self.assertFalse(self.output.exists())

    def test_rejects_raw_http_and_userinfo_before_request(self):
        for url in (self.base.replace("https:", "http:"),
                    self.base.replace("//", "//user:secret@"),
                    self.base.replace("//", "//@")):
            code, stderr = self.invoke(url + "/releases/fixture.tar.gz", self.grants())
            self.assertEqual(code, 1)
            self.assertNotIn("secret", stderr)
            self.assertEqual(self.server.requests, [])

    def git_remote(self, url):
        return subprocess.run([
            sys.executable, "-B", "-c",
            "import sys; from pathlib import Path; sys.path.insert(0, sys.argv[1]); "
            "import source_transport as t; t.SYSTEM_CA = sys.argv[2]; "
            "t.AUTH_DIR = Path(sys.argv[3]); sys.exit(t.git_main(['ls-remote', sys.argv[4]]))",
            RUNNER, self.cert / "cert.pem", self.root, url,
        ], capture_output=True, timeout=10)

    def test_native_git_prefers_only_the_longest_grant_and_does_not_follow_redirects(self):
        self.grants(grant(self.port), grant(self.port, "/releases/nested", NESTED))
        nested = "/releases/nested/source.git"
        result = self.git_remote(self.base + nested)
        self.assertEqual((result.returncode, result.stderr), (0, b""))
        self.assertIn(REF + b"\trefs/heads/main\n", result.stdout)
        self.assertEqual(self.server.git_requests, [(nested, [NESTED])])

        self.server.git_requests.clear()
        source = "/releases/source.git"
        self.server.git_redirects[source] = self.base + nested + "/info/refs?service=git-upload-pack"
        result = self.git_remote(self.base + source)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.server.git_requests, [(source, [TOKEN])])
        self.assertEqual(result.stdout, b"")
        self.assertNotIn(TOKEN.encode(), result.stderr)


class GrantFileTests(unittest.TestCase):
    def test_conflict_and_bounded_read(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            file = root / "grants.json"
            self.assertEqual(load_grants(root), {})
            file.write_text(json.dumps([grant(443), grant(443, "/%72eleases/", NESTED)]))
            with self.assertRaisesRegex(TransportError, "conflicting source grants"):
                load_grants(root)
            file.write_bytes(b" " * MAX_GRANTS_BYTES + b"[]")
            with self.assertRaisesRegex(TransportError, "exceed 256 KiB"):
                load_grants(root)

    def test_effective_https_authority_and_ambiguous_paths(self):
        implicit = parse_https_url("https://LOCALHOST/releases/a")
        explicit = parse_https_url("https://localhost:443/releases/a")
        self.assertEqual(implicit.origin, explicit.origin)
        self.assertNotEqual(implicit.origin, parse_https_url("https://localhost:444/").origin)
        for path in ("/releases//sub", "/releases/%252e%252e/a", "/releases/%5Csub",
                     "/releases/%2E%2E/a", "/releases/name;param/a"):
            with self.subTest(path=path), self.assertRaisesRegex(TransportError, "ambiguous"):
                parse_https_url("https://localhost" + path)

    def test_native_git_config_path_segment_and_effective_port(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            (root / "grants.json").write_text(json.dumps([grant(443)]))
            target = parse_https_url("https://localhost:443/releases")
            config = root / "gitconfig"
            config.write_bytes(_git_config(target.url, load_grants(root)[target.origin][0]))
            config.chmod(0o600)
            for url, expected in (
                ("https://localhost/releases/source", 0),
                ("https://localhost:443/releases/source", 0),
                ("https://localhost:444/releases/source", 1),
                ("https://localhost/releases-other/source", 1),
                ("https://localhost.example/releases/source", 1),
            ):
                result = subprocess.run([
                    "git", "config", "--file", config, "--get-urlmatch", "http.extraHeader", url,
                ], capture_output=True, timeout=10)
                self.assertEqual(result.returncode, expected, url)

    def test_rejects_metadata_credentials_without_echoing_them(self):
        for key, value in (
            ("SRC_URI", "https://user:secret@example.com/releases/${PV}"),
            ("SRC_URI", "git://example.com/repo;protocol=https;user=secret"),
            ("MIRRORS", "https://.*/.* https://@mirror.invalid/"),
            ("PREMIRRORS", "https://.*/.* https://user:secret@mirror.invalid/"),
        ):
            class Datastore:
                def getVar(self, name, expand=True):
                    return value if name == key else None

            with self.subTest(key=key), self.assertRaises(TransportError) as error:
                validate_metadata_urls(Datastore())
            self.assertEqual(str(error.exception), f"{key} must not embed URL credentials")


if __name__ == "__main__":
    unittest.main()
