#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
set -euo pipefail

if [[ $# != 2 || ( $1 != pr && $1 != full ) ]]; then
    printf 'Usage: %s pr|full DEST\n' "$0" >&2
    exit 2
fi

exec python3 - "$(dirname -- "$0")/upstream.lock" "$1" "$2" <<'PY'
import concurrent.futures
import hashlib
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path
from urllib.parse import urlsplit


MAX_LOCK_BYTES = 128 * 1024
MAX_CASES = 128
MAX_FILE_BYTES = 16 * 1024 * 1024
MAX_TOTAL_BYTES = 256 * 1024 * 1024
CHUNK = 64 * 1024
OPENEULER_CDN = "https://dl-cdn.openeuler.openatom.cn/"
OPENEULER_MIRRORS = ("https://de-repo.openeuler.org/", "https://repo.openeuler.org/", OPENEULER_CDN)


def artifact(entry):
    url, size, digest = (entry[key] for key in ("url", "size", "sha256"))
    if len(url) > 2048 or not url.isascii() or any(c.isspace() for c in url):
        raise ValueError(f"invalid URL: {url!r}")
    parsed = urlsplit(url)
    name = parsed.path.rsplit("/", 1)[-1]
    if (
        parsed.scheme != "https"
        or not parsed.hostname
        or parsed.username is not None
        or parsed.query
        or parsed.fragment
        or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._+%:~-]{0,254}", name)
    ):
        raise ValueError(f"invalid upstream URL: {url!r}")
    if type(size) is not int or not 0 < size <= MAX_FILE_BYTES:
        raise ValueError(f"invalid size for {name}: {size!r}")
    if not re.fullmatch(r"[a-f0-9]{64}", digest):
        raise ValueError(f"invalid SHA-256 for {name}")
    return name, (url, size, digest)


def selection(lock, tier):
    with lock.open("rb") as reader:
        header = reader.read(MAX_LOCK_BYTES + 1)
    if len(header) > MAX_LOCK_BYTES:
        raise ValueError("upstream.lock exceeds its size limit")
    cases = tomllib.loads(header.decode())["case"]
    if len(cases) > MAX_CASES:
        raise ValueError("too many corpus cases")

    ids, files, size = set(), [], 0
    for case in cases:
        ident = case["id"]
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,127}", ident) or ident in ids:
            raise ValueError(f"invalid or duplicate case ID: {ident!r}")
        ids.add(ident)
        if case["tier"] not in ("pr", "full"):
            raise ValueError(f"{ident}: invalid tier")
        if tier == "pr" and case["tier"] != "pr":
            continue
        for side in ("left", "right"):
            entry = case[side]
            name, key = artifact(entry)
            location = Path(ident, side)
            files.append((location / name, key))
            size += key[1]
            if "signature" in entry:
                sig_name, sig_key = artifact(entry["signature"])
                if sig_name != name + ".sig":
                    raise ValueError(f"{ident}/{side}: signature does not name {name}")
                files.append((location / sig_name, sig_key))
                size += sig_key[1]
    if not files or size > MAX_TOTAL_BYTES:
        raise ValueError("empty or oversized corpus selection")
    return files


def download_attempt(url, length, expected, target):
    sha = hashlib.sha256()
    total = 0
    with subprocess.Popen(
        [
            "curl", "--disable", "--fail", "--silent", "--show-error", "--location",
            "--globoff", "--proto", "=https", "--proto-redir", "=https",
            "--max-redirs", "8", "--connect-timeout", "10", "--max-time", "45",
            "--max-filesize", str(length), "--", url,
        ],
        stdout=subprocess.PIPE,
    ) as process:
        try:
            with target.open("xb") as out:
                while chunk := process.stdout.read(min(CHUNK, length + 1 - total)):
                    total += len(chunk)
                    if total > length:
                        raise ValueError(f"{url}: download exceeds pinned size")
                    sha.update(chunk)
                    out.write(chunk)
            status = process.wait()
        finally:
            if process.returncode is None:
                process.kill()
    if status == 0 and (total != length or sha.hexdigest() != expected):
        raise ValueError(f"{url}: download does not match pinned size/SHA-256")
    return status


def download(key, target):
    url, length, expected = key
    path = url.removeprefix(OPENEULER_CDN)
    urls = (url,) if path == url else tuple(mirror + path for mirror in OPENEULER_MIRRORS)
    failures = []
    for candidate in urls:
        status = download_attempt(candidate, length, expected, target)
        if status == 0:
            return
        failures.append(f"{candidate} (curl exit {status})")
        target.unlink()
    raise ValueError(f"{url}: curl download failed: {', '.join(failures)}")


def main(lock, tier, dest):
    files = selection(lock, tier)
    if dest.is_symlink() or (dest.exists() and (not dest.is_dir() or any(dest.iterdir()))):
        raise ValueError(f"{dest}: destination must be absent or an empty directory")
    dest.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".denoise-", dir=dest.parent) as tmp:
        root = Path(tmp)
        unique = dict.fromkeys(key for _, key in files)
        for number, key in enumerate(unique):
            unique[key] = root / str(number)
        with concurrent.futures.ThreadPoolExecutor(max_workers=6) as pool:
            list(pool.map(lambda item: download(*item), unique.items()))
        output = root / "output"
        for name, key in files:
            path = output / name
            path.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(unique[key], path)
        output.rename(dest)
    print(f"Fetched and verified {len(unique)} upstream files for {tier}: {dest}")


try:
    main(Path(sys.argv[1]), sys.argv[2], Path(sys.argv[3]))
except (OSError, ValueError, KeyError, TypeError) as error:
    sys.exit(f"fetch: {error}")
PY
