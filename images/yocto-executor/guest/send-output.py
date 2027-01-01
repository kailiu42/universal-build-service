# SPDX-License-Identifier: GPL-2.0-only
"""Stream stage outputs from the guest job disk without following links."""

from contextlib import contextmanager, ExitStack
import errno
import json
import os
import select
import socket
import stat
import struct
import sys


WORK = "/ubs/work"
FRAME = struct.Struct("!IQ")
DIR_FLAGS = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
MAX_DEPTH = 17  # Includes the output root and file, as on the receiver.
MAX_RESULT_BYTES = 8 * 1024 * 1024
MAX_PLAN_BYTES = 16 * 1024 * 1024
SWEEP_SECONDS = 5
SOCKET_TIMEOUT = 30
UNAVAILABLE = {errno.ENOENT, errno.ENOTDIR, errno.ELOOP, errno.EACCES}


@contextmanager
def opened(path, flags, parent=None):
    try:
        fd = os.open(path, flags, dir_fd=parent)
    except OSError as error:
        if parent is None or error.errno not in UNAVAILABLE:
            raise
        yield None  # The runner may replace or remove its files concurrently.
        return
    try:
        yield fd
    finally:
        os.close(fd)


def sstate_file(path, name):
    # OE publishes its completed archive and siginfo atomically.
    # Walk only the final hash buckets (with optional arch prefix),
    # not the temporary locations used to generate them.
    if len(path) not in (3, 4):
        return False
    buckets = path[-2:]
    return (all(len(part) == 2 and all(c in "0123456789abcdef" for c in part)
                for part in buckets)
            and name.startswith("sstate:")
            and name.endswith((".tar.zst", ".tar.zst.siginfo")))


def log_file(_path, name):
    return name.endswith(".log")


def artifact_file(_path, _name):
    return True


class Output:
    def __init__(self, stream, work):
        self.stream = stream
        self.work = work
        self.device = os.fstat(work).st_dev
        self.sent = set()
        self.buffer = memoryview(bytearray(1024 * 1024))

    def file(self, directory, path, name, *, limit=None):
        encoded = path.encode("utf-8")
        if len(encoded) > 4095 or encoded in self.sent:
            return
        # Classify via O_PATH, then reopen that exact inode. Even a raced
        # symlink, mount, FIFO or device must not become a data source.
        with opened(name, os.O_PATH | os.O_NOFOLLOW, directory) as entry:
            if entry is None:
                return
            metadata = os.fstat(entry)
            if (not stat.S_ISREG(metadata.st_mode) or metadata.st_nlink != 1
                    or metadata.st_dev != self.device):
                return
            try:
                source = open(f"/proc/self/fd/{entry}", "rb", buffering=0)
            except PermissionError:
                return
            with source:
                metadata = os.fstat(source.fileno())
                if metadata.st_nlink != 1:
                    return
                if limit is not None and metadata.st_size > limit:
                    raise ValueError("result.json exceeds its stage size limit")
                remaining = metadata.st_size
                self.stream.sendall(FRAME.pack(len(encoded), remaining) + encoded)
                while remaining:
                    count = source.readinto(self.buffer[:min(remaining, len(self.buffer))])
                    if not count:
                        raise OSError(f"{path} truncated during transfer")
                    self.stream.sendall(self.buffer[:count])
                    remaining -= count
        self.sent.add(encoded)

    def tree(self, parent, name, path, match, depth):
        with opened(name, DIR_FLAGS, parent) as directory:
            if directory is None or os.fstat(directory).st_dev != self.device:
                return
            with os.scandir(directory) as entries:
                for entry in entries:
                    name = entry.name
                    if any(c == "\\" or ord(c) < 32 or 127 <= ord(c) < 160 for c in name):
                        continue
                    try:
                        if len(name.encode("utf-8")) > 255:
                            continue
                    except UnicodeEncodeError:
                        continue
                    if match(path, name) and entry.is_file(follow_symlinks=False):
                        self.file(directory, "/".join((*path, name)), name)
                    elif depth > 2 and entry.is_dir(follow_symlinks=False):
                        self.tree(directory, name, (*path, name), match, depth - 1)

    def sstate(self):
        self.tree(self.work, "sstate-cache", ("sstate-cache",), sstate_file, 5)

    def downloads(self):
        with opened("result.json", os.O_PATH | os.O_NOFOLLOW, self.work) as entry:
            if entry is None:
                return
            metadata = os.fstat(entry)
            if (not stat.S_ISREG(metadata.st_mode) or metadata.st_nlink != 1
                    or metadata.st_dev != self.device or metadata.st_size > MAX_RESULT_BYTES):
                raise ValueError("invalid fetch report")
            with open(f"/proc/self/fd/{entry}", "rb") as source:
                report = json.loads(source.read(MAX_RESULT_BYTES + 1))
        for download in report["downloads"]:
            name = download["filename"]
            parts = name.split("/")
            if (not 1 <= len(parts) < MAX_DEPTH
                    or any(part in ("", ".", "..") or len(part.encode("utf-8")) > 255 for part in parts)
                    or any(c == "\\" or ord(c) < 32 or 127 <= ord(c) < 160 for c in name)):
                raise ValueError("invalid download path in fetch report")
            with ExitStack() as stack:
                directory = self.work
                for part in ("downloads", *parts[:-1]):
                    directory = stack.enter_context(opened(part, DIR_FLAGS, directory))
                    if directory is None or os.fstat(directory).st_dev != self.device:
                        raise ValueError("missing download directory in fetch output")
                self.file(directory, f"downloads/{name}", parts[-1])

    def finish(self, status, mode):
        if mode == "build":
            self.sstate()
            self.tree(self.work, "logs", ("logs",), log_file, 2)
            self.tree(self.work, "artifacts", ("artifacts",), artifact_file, MAX_DEPTH)
            self.file(self.work, "cache-delta.json", "cache-delta.json")
        elif status == 0 and mode == "plan":
            with opened("tmp", DIR_FLAGS, self.work) as tmp:
                if tmp is not None and os.fstat(tmp).st_dev == self.device:
                    self.tree(tmp, "ubs-sigdata", ("tmp", "ubs-sigdata"),
                              lambda _, name: name.endswith((".sigdata", ".diff")), 3)
            self.file(self.work, "targets.json", "targets.json")
        elif status == 0 and mode == "fetch":
            self.downloads()
        limit = MAX_PLAN_BYTES if mode == "plan" else MAX_RESULT_BYTES
        self.file(self.work, "result.json", "result.json", limit=limit)
        self.stream.sendall(FRAME.pack(0, status))


def relay(port, mode, completion):
    with socket.socket(socket.AF_VSOCK, socket.SOCK_STREAM) as stream:
        stream.settimeout(SOCKET_TIMEOUT)
        stream.connect((socket.VMADDR_CID_HOST, port))
        with opened(WORK, DIR_FLAGS) as work:
            output = Output(stream, work)
            while not select.select([completion], [], [], SWEEP_SECONDS)[0]:
                if mode == "build":
                    output.sstate()
            # EOF without a complete record is an interrupted guest, not a
            # runner exit. Neither this status nor the files attest anything.
            record = completion.readline(5)
            if not record.endswith(b"\n") or not record[:-1].isdigit():
                raise ValueError("missing runner exit status")
            status = int(record)
            if status > 255:
                raise ValueError("runner exit status out of range")
            output.finish(status, mode)
        # Keep the VM alive until the receiver has drained and closed the
        # stream. Half-close so a receiver checking for trailing data sees EOF.
        stream.shutdown(socket.SHUT_WR)
        if stream.recv(1):
            raise ValueError("unexpected data from output receiver")


if __name__ == "__main__":
    try:
        relay(int(sys.argv[1]), sys.argv[2], sys.stdin.buffer)
    except (OSError, ValueError) as error:
        sys.exit(f"ubs guest output: {error}")
