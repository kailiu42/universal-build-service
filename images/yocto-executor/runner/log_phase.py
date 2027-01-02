# SPDX-License-Identifier: GPL-2.0-only
"""Emit phase records to stderr and, for Kubernetes builds, archive staging."""

from contextlib import contextmanager
from contextvars import ContextVar
from pathlib import Path
import re
import sys
import time


_BANNER = "=" * 72
_ESCAPE = re.compile(r'["\\\x00-\x1f\x7f-\x9f\u2028\u2029]')
_TRANSCRIPT_PATH = Path("/ubs/work/ubs-phases.log")
_MAX_TRANSCRIPT_BYTES = 4096
_transcript = ContextVar("phase_transcript", default=None)


@contextmanager
def build_transcript():
    records = bytearray()
    token = _transcript.set(records)
    try:
        yield
    finally:
        _transcript.reset(token)
        if records:
            try:
                # Create only after the build has unwound, so no build child can
                # inherit the descriptor. Never open an existing path.
                with _TRANSCRIPT_PATH.open("xb") as transcript:
                    transcript.write(records)
            except OSError:
                pass  # Diagnostics must not change the build result.


def _emit(record):
    sys.stderr.write(record)
    sys.stderr.flush()
    records = _transcript.get()
    if records is not None:
        encoded = record.encode("utf-8")
        if len(records) + len(encoded) <= _MAX_TRANSCRIPT_BYTES:
            records.extend(encoded)


def _quote(text):
    def escape(match):
        char = match[0]
        return "\\" + char if char in '"\\' else f"\\u{ord(char):04x}"

    return '"' + _ESCAPE.sub(escape, text) + '"'


class Phase:
    """Use fixed, trusted labels and set returncode only for an observed process."""

    def __init__(self, phase, source, message, *, command=None, provider=None):
        self.fields = f"phase={phase} source={source} format=yocto"
        if provider is not None:
            self.fields += f" provider={provider}"
        self.metadata = f" command={_quote(command)}" if command is not None else ""
        self.metadata += f" msg={_quote(message)}"
        self.returncode = None

    def __enter__(self):
        self.started = time.monotonic_ns()
        _emit(
            f"\n{_BANNER}\n[ubs-phase] event=start {self.fields}{self.metadata}\n{_BANNER}\n"
        )
        return self

    def __exit__(self, exc_type, _exc, _traceback):
        duration = (time.monotonic_ns() - self.started) // 1_000_000
        status = "ok" if exc_type is None and self.returncode in (None, 0) else "failed"
        outcome = ""
        if self.returncode is not None:
            if self.returncode < 0:
                outcome = f" signal={-self.returncode}"
            else:
                outcome = f" exit_code={self.returncode}"
        _emit(
            f"\n[ubs-phase] event=end {self.fields} status={status} duration_ms={duration}{outcome}\n"
        )
