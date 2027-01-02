# SPDX-License-Identifier: Apache-2.0
from argparse import Namespace
from contextlib import contextmanager, redirect_stdout
from hashlib import md5, sha256
from io import BytesIO, StringIO
import json
from pathlib import Path
from subprocess import CalledProcessError
import tarfile
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import fetch
import openeuler


def tar_stream(files):
    stream = BytesIO()
    with tarfile.open(fileobj=stream, mode="w") as archive:
        for name, data in files:
            info = tarfile.TarInfo(name)
            if data is None:
                info.type = tarfile.SYMTYPE
                info.linkname = "input.spec"
                archive.addfile(info)
            else:
                info.size = len(data)
                archive.addfile(info, BytesIO(data))
    stream.seek(0)
    return stream


class OpenEulerTest(unittest.TestCase):
    def setUp(self):
        self.directory = Path(self.enterContext(TemporaryDirectory()))

    def test_checksum_failover_never_accepts_wrong_digest(self):
        filename = self.directory / "payload"
        correct = b"exact source bytes"
        urls = ["https://example.org/a", "https://example.org/b"]

        def download(url, path, limit, *, large):
            self.assertEqual(limit, len(correct))
            path.write_bytes(correct if url == urls[1] else b"\0" * len(correct))

        with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
            openeuler.download_verified(urls[:1], filename, sha256(correct).hexdigest(),
                                        len(correct), download, size=len(correct))
        self.assertFalse(filename.exists())
        openeuler.download_verified(urls, filename, sha256(correct).hexdigest(),
                                    len(correct), download, size=len(correct))
        self.assertEqual(filename.read_bytes(), correct)

    def test_extract_retains_exact_include_limit_and_sizes(self):
        spec = b"Name: sample\n%{?load:macros.inc}\n"
        small = b"a" * openeuler.INCLUDE_BYTES
        large = small + b"b"
        openeuler.extract(tar_stream([
            ("macros.inc", small), ("large.inc", large), ("input.spec", spec),
        ]), self.directory)
        specs, includes, sizes = openeuler.cached_members(self.directory)
        self.assertEqual(specs, {"input.spec": spec})
        self.assertEqual(includes, {"input.spec": spec, "macros.inc": small})
        self.assertEqual(sizes, {"input.spec": len(spec), "macros.inc": len(small), "large.inc": len(large)})
        (self.directory / "files" / "macros.inc").write_bytes(b"overwritten")
        with self.assertRaisesRegex(ValueError, "corrupt cached SRPM member"):
            openeuler.cached_members(self.directory)

    def test_extract_rejects_non_top_level_and_nonregular_members_without_losing_spec(self):
        spec = b"Name: example\n%include macros.inc\n"
        openeuler.extract(tar_stream([
            ("nested/other.spec", b"invalid"),
            ("../escaped", b"invalid"),
            ("index..patch", b"invalid"),
            ("link", None),
            ("input.spec", spec),
            ("macros.inc", b"valid"),
        ]), self.directory)
        specs, includes, sizes = openeuler.cached_members(self.directory)
        self.assertEqual(specs, {"input.spec": spec})
        self.assertEqual(includes, {"input.spec": spec, "macros.inc": b"valid"})
        self.assertEqual(set(sizes), {"input.spec", "macros.inc"})
        self.assertFalse((self.directory / "escaped").exists())

    def test_extract_rejects_ambiguous_duplicate_recipe(self):
        with self.assertRaisesRegex(ValueError, "duplicate SRPM member"):
            openeuler.extract(tar_stream([
                ("input.spec", b"valid"), ("input.spec", b"duplicate"),
            ]), self.directory)

    def test_extract_accepts_the_rfc_spec_limit_without_truncating(self):
        spec = b"#" * openeuler.SPEC_LIMIT
        openeuler.extract(tar_stream([("kernel.spec", spec)]), self.directory)
        self.assertEqual(openeuler.cached_members(self.directory)[0], {"kernel.spec": spec})
        with TemporaryDirectory(dir=self.directory) as separate:
            with self.assertRaisesRegex(ValueError, "spec exceeds 4194304 bytes"):
                openeuler.extract(tar_stream([("kernel.spec", spec + b"\n")]), Path(separate))

    def test_extract_drops_unneeded_small_sources(self):
        openeuler.extract(tar_stream([
            ("macros.inc", b"unused"), ("input.spec", b"Name: sample\n"),
        ]), self.directory)
        self.assertEqual(openeuler.cached_members(self.directory), ({"input.spec": b"Name: sample\n"}, {}, {}))
        self.assertFalse((self.directory / "files" / "macros.inc").exists())

    def test_prefetch_caches_only_extracted_bytes_and_resumes(self):
        source_bytes = b"pinned source payload"
        spec_bytes = b"Name: sample\n"
        source = openeuler.Source("Packages/sample.src.rpm", sha256(source_bytes).hexdigest(),
                                  len(source_bytes))
        calls = []

        def download(url, path, limit, *, large):
            calls.append(url)
            path.write_bytes(source_bytes)

        @contextmanager
        def convert(command):
            archive = Path(command[-1].removeprefix("@"))
            self.assertEqual(archive.read_bytes(), source_bytes)
            yield tar_stream([("input.spec", spec_bytes)])

        mirrors = ["https://example.org/"]
        with patch.object(openeuler, "process_output", convert):
            openeuler.source_files(self.directory, mirrors, source, download, load=False)
            self.assertEqual(openeuler.source_files(self.directory, mirrors, source, download),
                             ({"input.spec": spec_bytes}, {}, {}))
        self.assertEqual(calls, ["https://example.org/Packages/sample.src.rpm"])
        self.assertEqual([child.name for child in self.directory.iterdir()], [source.checksum])

    def test_primary_rejects_traversal_and_enforces_inventory_count(self):
        document = self.directory / "primary.xml"
        package = f"""
          <package type="rpm">
            <arch>src</arch>
            <checksum type="sha256">{"a" * 64}</checksum>
            <size package="42"/>
            <location href="{{}}"/>
          </package>
        """
        document.write_text(f'<metadata xmlns="{openeuler.PRIMARY_NS[1:-1]}" packages="2">'
                            + package.format("Packages/valid.src.rpm") + "</metadata>", encoding="ascii")
        with self.assertRaisesRegex(ValueError, "count mismatch"):
            list(openeuler.metadata(document))
        document.write_text(f'<metadata xmlns="{openeuler.PRIMARY_NS[1:-1]}" packages="1">'
                            + package.format("Packages/../other.src.rpm") + "</metadata>", encoding="ascii")
        with self.assertRaisesRegex(ValueError, "unsafe repository path"):
            list(openeuler.metadata(document))


class ObsSpecTest(unittest.TestCase):
    def setUp(self):
        self.directory = Path(self.enterContext(TemporaryDirectory()))

    def test_retry_dropped_tls_handshake_but_not_http_failure(self):
        path = self.directory / "download"
        url = "https://example.org/pinned.spec"

        def write(args, **_):
            self.assertEqual(args[-1], url)
            path.write_bytes(b"spec")

        for code in (35, 22):
            with self.subTest(code=code), patch.object(fetch, "run") as curl:
                def request(args, **kwargs):
                    if curl.call_count == 1:
                        raise CalledProcessError(code, args)
                    write(args, **kwargs)

                curl.side_effect = request
                if code == 35:
                    fetch.download(url, path, 4)
                    self.assertEqual(path.read_bytes(), b"spec")
                    self.assertEqual(curl.call_count, 2)
                else:
                    with self.assertRaises(CalledProcessError):
                        fetch.download(url, path, 4)
                    curl.assert_called_once()

    def test_link_fallback_uses_expanded_revision_and_checks_file_bytes(self):
        spec = b"Name: sample\n%include extra.inc\n"
        include = b"Requires: example\n"
        expanded, link = "a" * 32, "b" * 32
        files = {"sample.spec": spec, "extra.inc": include}
        entries = "".join(
            f'<entry name="{name}" md5="{md5(contents, usedforsecurity=False).hexdigest()}"'
            f' size="{len(contents)}"/>'
            for name, contents in files.items()
        )
        calls = []

        def download(url, path, limit, *, large=False):
            calls.append(url)
            if f"?rev={expanded}&expand=1" in url:
                raise CalledProcessError(22, "curl")
            self.assertIn(f"?rev={link}&expand=1", url)
            name = url.split("?")[0].rsplit("/", 1)[1]
            body = f'<directory srcmd5="{expanded}">{entries}</directory>'.encode()
            path.write_bytes(files.get(name, body))

        project, key = "https://example.org/project", ("sample", expanded)
        with patch.object(fetch, "download", download):
            for _ in range(2):
                specs, includes, sizes = fetch.obs_files(project, self.directory, key, {key: link})
                self.assertEqual(specs, {"sample.spec": spec})
                self.assertEqual(includes["extra.inc"], fetch.encode(include))
                self.assertEqual(sizes["extra.inc"], len(include))
        self.assertEqual(len(calls), 4)

    def test_spec_limit_applies_to_case_ids_with_both_profiles(self):
        out = self.directory
        args = Namespace(family="spec-leap", shard=(1, 1), jobs=1, cache_only=False,
                         config_sets=out / "prelude", limit=1, lock=out / "lock")

        def sources(source, *rest):
            self.assertEqual(source, "leap")
            yield "pkg+flavor", "sub", "input.spec", b"Name: package\n", {}, {}
            self.fail("must not pull another case beyond --limit")

        config = out / "config"
        config.write_bytes(b"Config input")
        with (patch.object(fetch, "snapshot", return_value=config),
              patch.object(fetch, "family_cases", sources), redirect_stdout(StringIO()) as stdout):
            fetch.spec_cases(out, args, None)
        record = json.loads(stdout.getvalue())
        self.assertEqual(record["id"], "leap:pkg%2Bflavor:input.spec:sub")
        self.assertEqual(record["profiles"], ["backend", "default"])
        self.assertEqual(record["buildflavor"], "sub")
        self.assertEqual(json.loads(args.config_sets.read_bytes())["configs"], [fetch.encode(b"Config input")])
