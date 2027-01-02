# SPDX-License-Identifier: GPL-2.0-only

from contextlib import redirect_stderr
import io
import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "runner"))
from log_phase import Phase, build_transcript


class PhaseTests(unittest.TestCase):
    def test_transcript_is_exclusive_and_contains_only_phase_records(self):
        with TemporaryDirectory() as root:
            path = Path(root) / "ubs-phases.log"
            log = io.StringIO()
            with patch("log_phase._TRANSCRIPT_PATH", path), redirect_stderr(log):
                native = "native output without a newline"
                with build_transcript(), Phase("package_build", "bitbake", "Build targets"):
                    print(native, file=sys.stderr, end="")
                    self.assertFalse(path.exists())
                archived = path.read_text(encoding="utf-8")
                self.assertIn("[ubs-phase] event=start phase=package_build", archived)
                self.assertIn("[ubs-phase] event=end phase=package_build", archived)
                self.assertEqual(archived, log.getvalue().replace(native, ""))

                with build_transcript(), Phase("post_check", "yocto-runner", "Check build"):
                    pass
                self.assertIn("event=end phase=post_check", log.getvalue())
                self.assertEqual(path.read_text(encoding="utf-8"), archived)

    def test_phase_records_match_the_wire_format_and_escape_controls(self):
        log = io.StringIO()
        message = '构建 "Yocto"\\\n\x1b\x85\u2028\u2029'
        banner = "=" * 72
        with (redirect_stderr(log),
              patch("log_phase.time.monotonic_ns", side_effect=[1_000_000_000, 1_009_999_999])):
            with Phase("package_build", "bitbake", message,
                       provider="podman", command="bitbake -k") as phase:
                log.write("native output without a newline")
                phase.returncode = 7
        fields = "phase=package_build source=bitbake format=yocto provider=podman"
        quoted = r'"构建 \"Yocto\"\\\u000a\u001b\u0085\u2028\u2029"'
        self.assertEqual(log.getvalue(),
                         f"\n{banner}\n[ubs-phase] event=start {fields} "
                         f'command="bitbake -k" msg={quoted}\n{banner}\n'
                         "native output without a newline\n"
                         f"[ubs-phase] event=end {fields} status=failed duration_ms=9 exit_code=7\n")
        self.assertEqual(json.loads(quoted), message)

    def test_exception_is_not_a_process_exit(self):
        log = io.StringIO()
        with redirect_stderr(log), self.assertRaisesRegex(OSError, "could not spawn"):
            with Phase("package_build", "bitbake", "Build targets"):
                raise OSError("could not spawn")
        self.assertRegex(
            log.getvalue(),
            r"\n\[ubs-phase\] event=end phase=package_build source=bitbake format=yocto "
            r"status=failed duration_ms=\d+\n\Z",
        )
