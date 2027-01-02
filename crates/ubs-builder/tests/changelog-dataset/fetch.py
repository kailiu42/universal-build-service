#!/usr/bin/env python3
"""Fetch revision-locked OBS changelogs and their pinned obs-build results."""

import argparse
import base64
from concurrent.futures import ThreadPoolExecutor
import hashlib
from http.client import IncompleteRead
from itertools import islice
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time
from urllib.error import HTTPError, URLError
from urllib.parse import quote
from urllib.request import Request, urlopen
from xml.etree import ElementTree

API = "https://api.opensuse.org/public/source"
PROJECTS = {"SUSE:SLFO:1.2": "slfo", "openSUSE:Leap:16.0": "leap"}
ORACLE = Path(__file__).resolve().parents[4] / "tools/recipe-parity/oracle/run.sh"
XML_LIMIT = 32 * 1024 * 1024
FILE_LIMIT = 32 * 1024 * 1024


def download(url, limit):
    request = Request(url, headers={"User-Agent": "ubs-changelog-oracle/1.0"})
    for attempt in range(5):
        delay = 2**attempt
        try:
            with urlopen(request, timeout=90) as response:
                data = response.read(limit + 1)
            if len(data) > limit:
                raise ValueError(f"{url}: response exceeds {limit} bytes")
            return data
        except HTTPError as error:
            if attempt == 4 or error.code not in (408, 429, 500, 502, 503, 504):
                raise
            retry_after = error.headers.get("Retry-After", "")
            if retry_after.isdecimal():
                delay = max(delay, int(retry_after))
        except (URLError, TimeoutError, IncompleteRead):
            if attempt == 4:
                raise
        time.sleep(delay)


def atomic_write(path, data):
    with tempfile.TemporaryDirectory(dir=path.parent) as temp:
        scratch = Path(temp) / path.name
        scratch.write_bytes(data)
        scratch.replace(path)


def parse_xml(data, tag, url):
    root = ElementTree.fromstring(data)
    if root.tag != tag:
        raise ValueError(f"{url}: expected <{tag}>, found <{root.tag}>")
    return root


def source_md5(value, context):
    if not re.fullmatch("[0-9a-f]{32}", value):
        raise ValueError(f"{context}: invalid OBS MD5 {value!r}")
    return value


def sources(project, selected):
    url = f"{API}/{quote(project, safe=':')}?view=info"
    root = parse_xml(download(url, XML_LIMIT), "sourceinfolist", url)
    if not len(root):
        raise ValueError(f"{url}: empty project snapshot")
    entries = {}
    for info in root.findall("sourceinfo"):
        package = info.attrib["package"]
        if selected and package not in selected:
            continue
        error = info.findtext("error")
        if error == "no source uploaded":
            continue
        if error or package in entries:
            raise ValueError(f"{project}/{package}: {error or 'duplicate source'}")
        entries[package] = (
            source_md5(info.attrib["srcmd5"], f"{project}/{package}"),
            info.findtext("originpackage"),
        )
    for package, (revision, origin) in sorted(entries.items()):
        # OBS multibuild flavors of the same source do not have their own files.
        if not selected and origin and entries.get(origin, (None,))[0] == revision:
            continue
        yield project, origin or package, revision


def package_files(cache, source):
    project, package, revision = source
    package_url = f"{API}/{quote(project, safe=':')}/{quote(package, safe='')}"
    query = f"?rev={revision}&expand=1"
    url = package_url + query
    listing = cache / "directories" / hashlib.sha256(url.encode()).hexdigest()

    def changes(data):
        root = parse_xml(data, "directory", url)
        if root.get("srcmd5") != revision or root.find(".//error") is not None:
            raise ValueError(f"{url}: invalid pinned OBS source directory")
        files = {}
        for entry in root.findall("entry"):
            name = entry.attrib["name"]
            if not name.endswith(".changes"):
                continue
            size = int(entry.attrib["size"])
            if name in files or not 0 <= size <= FILE_LIMIT:
                raise ValueError(f"{url}: invalid changelog entry {name!r} (size {size})")
            files[name] = source_md5(entry.attrib["md5"], url), size
        return files

    if listing.is_file():
        files = changes(listing.read_bytes())
    else:
        data = download(url, XML_LIMIT)
        files = changes(data)
        atomic_write(listing, data)

    results = []
    for name, (checksum, size) in sorted(files.items()):
        file_url = f"{package_url}/{quote(name, safe='')}{query}"
        path = cache / "files" / checksum

        def verified(data):
            return len(data) == size and hashlib.md5(data, usedforsecurity=False).hexdigest() == checksum

        if not path.is_file() or not verified(path.read_bytes()):
            data = download(file_url, size)
            if not verified(data):
                raise ValueError(f"{file_url}: content does not match advertised size and MD5")
            atomic_write(path, data)
        results.append((name, checksum, path))
    return results


def fetch_sources(cache, projects, packages, jobs):
    snapshot = list(dict.fromkeys(
        source for project in projects for source in sources(project, packages)
    ))
    if not snapshot:
        raise ValueError("no matching packages in the OBS snapshot")
    print(f"Fetching pinned sources for {len(snapshot)} packages", flush=True)
    cases = []
    with ThreadPoolExecutor(max_workers=jobs) as pool:
        pending = iter(snapshot)
        # Submit a bounded batch so an error does not leave the entire dataset queued.
        while batch := list(islice(pending, 4 * jobs)):
            for source, files in zip(batch, pool.map(lambda s: package_files(cache, s), batch)):
                cases.extend((*source, name, md5, path) for name, md5, path in files)
    if not cases:
        raise ValueError("no .changes files in the selected OBS sources")
    return cases


def generate(out, cases):
    print(f"Converting {len(cases)} changelogs with the pinned oracle", flush=True)
    out.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=out.parent) as temp:
        staged = Path(temp) / "dataset"
        staged.mkdir()
        with subprocess.Popen(
            [ORACLE, "--changelog-batch"], stdin=subprocess.PIPE, stdout=subprocess.PIPE
        ) as oracle, (staged / "sources.jsonl").open("w", encoding="utf-8") as manifest:
            try:
                for index, (project, package, revision, name, checksum, path) in enumerate(cases, 1):
                    stem = f"{index:05d}--{PROJECTS[project]}--{quote(package, safe='')[:120]}"
                    data = path.read_bytes()
                    oracle.stdin.write(base64.b64encode(data))
                    oracle.stdin.write(b"\n")
                    oracle.stdin.flush()
                    response = oracle.stdout.readline()
                    if not response:
                        raise ValueError("changelog oracle stopped without a response")
                    result = json.loads(response)
                    if result.keys() == {"stdout"}:
                        (staged / f"{stem}.expected").write_bytes(
                            base64.b64decode(result["stdout"], validate=True)
                        )
                    elif result == {"rejected": True}:
                        (staged / f"{stem}.rejected").touch()
                    else:
                        raise ValueError(f"changelog oracle failed for {project}/{package}/{name}: {result}")
                    (staged / f"{stem}.changes").write_bytes(data)
                    print(json.dumps({
                        "case": f"{stem}.changes", "project": project, "package": package,
                        "srcmd5": revision, "file": name, "md5": checksum,
                    }), file=manifest)
                oracle.stdin.close()
                if oracle.stdout.readline():
                    raise ValueError("unexpected extra output from changelog oracle")
                if (status := oracle.wait()) != 0:
                    raise ValueError(f"changelog oracle exited with status {status}")
            except BaseException:
                oracle.terminate()
                raise
        staged.rename(out)
    print(f"Wrote {len(cases)} cases to {out}", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True, help="new output directory")
    parser.add_argument("--cache", type=Path, required=True, help="reusable OBS source cache")
    parser.add_argument("--project", choices=PROJECTS, action="append", help="limit to this project")
    parser.add_argument("--package", action="append", help="limit to this exact package name")
    parser.add_argument("--jobs", type=int, choices=range(1, 5), default=4)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"output already exists: {args.out}")
    for directory in ("directories", "files"):
        (args.cache / directory).mkdir(parents=True, exist_ok=True)
    cases = fetch_sources(args.cache, args.project or PROJECTS, set(args.package or []), args.jobs)
    generate(args.out, cases)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, ElementTree.ParseError, subprocess.SubprocessError) as error:
        sys.exit(f"changelog dataset: {error}")
