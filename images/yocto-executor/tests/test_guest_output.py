# SPDX-License-Identifier: GPL-2.0-only

import importlib.util
import io
import json
from pathlib import Path
import tempfile
import unittest


spec = importlib.util.spec_from_file_location(
    "guest_output", Path(__file__).resolve().parents[1] / "guest/send-output.py",
)
guest_output = importlib.util.module_from_spec(spec)
spec.loader.exec_module(guest_output)


class GuestOutputTests(unittest.TestCase):
    def framed_files(self, mode, files):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            for name, data in files.items():
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(data)

            class Sink(io.BytesIO):
                sendall = io.BytesIO.write

            stream = Sink()
            with guest_output.opened(root, guest_output.DIR_FLAGS) as work:
                guest_output.Output(stream, work).finish(0, mode)

        stream.seek(0)
        delivered = {}
        while True:
            name_size, contents_size = guest_output.FRAME.unpack(stream.read(guest_output.FRAME.size))
            if not name_size:
                self.assertEqual(contents_size, 0)
                self.assertEqual(stream.read(), b"")
                return delivered
            name = stream.read(name_size).decode()
            self.assertNotIn(name, delivered)
            delivered[name] = stream.read(contents_size)

    def test_build_transfers_cache_and_successful_artifacts_on_partial_result(self):
        files = {
            "result.json": b'{"units":[{"status":{"code":"failed"}}]}',
            "logs/failed.log": b"task failure",
            "artifacts/ok/deploy.bin": b"artifact",
            "sstate-cache/ab/cd/sstate:ok_deploy.tar.zst": b"sstate",
            "sstate-cache/ab/cd/sstate:ok_deploy.tar.zst.siginfo": b"siginfo",
            "cache-delta.json": b'{"hashes":[],"pr":[]}',
        }
        self.assertEqual(self.framed_files("build", files | {
            "sstate-cache/ab/cd/sstate:ok_deploy.tar.zst.tmp": b"incomplete",
            "cache-seed.json": b"not output",
        }), files)

    def test_plan_exports_target_mapping_and_signature_inputs_not_cache(self):
        files = {
            "result.json": b'{"units":[]}',
            "targets.json": b'{"schema_version":1,"targets":{}}',
            "tmp/ubs-sigdata/ok/do_deploy.sigdata": b"sigdata",
            "tmp/ubs-sigdata/ok/do_deploy.diff": b"diff",
        }
        self.assertEqual(self.framed_files("plan", files | {
            "sstate-cache/ab/cd/sstate:ok_deploy.tar.zst": b"not output",
        }), files)

    def test_fetch_exports_only_downloads_listed_in_partial_report(self):
        filename = "uninative/checksum/loader.tar.xz"
        files = {
            "result.json": json.dumps({
                "downloads": [{"filename": filename}], "failures": {"missing": "unavailable"},
            }).encode(),
            f"downloads/{filename}": b"loader",
        }
        self.assertEqual(self.framed_files("fetch", files | {
            "downloads/unreported.tar.gz": b"not output",
        }), files)

    def test_only_plan_can_transfer_a_16_mib_report(self):
        class Counter:
            count = 0

            def sendall(self, data):
                self.count += len(data)

        with tempfile.TemporaryDirectory() as temp:
            with (Path(temp) / "result.json").open("wb") as report:
                report.truncate(16 * 1024 * 1024)
            with guest_output.opened(temp, guest_output.DIR_FLAGS) as work:
                stream = Counter()
                guest_output.Output(stream, work).finish(0, "plan")
                self.assertEqual(stream.count, 16 * 1024 * 1024 + 12 + len("result.json") + 12)
                for mode in ("resolve", "fetch", "build"):
                    with self.subTest(mode=mode):
                        stream = Counter()
                        with self.assertRaisesRegex(ValueError, "size limit|invalid fetch report"):
                            guest_output.Output(stream, work).finish(0, mode)
                        self.assertEqual(stream.count, 0)
