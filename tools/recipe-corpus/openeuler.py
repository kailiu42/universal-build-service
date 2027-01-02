# SPDX-License-Identifier: Apache-2.0
"""Verified, resumable streaming of the pinned openEuler source repository."""

from contextlib import contextmanager
from dataclasses import dataclass
from errno import EEXIST, ENOTEMPTY
from hashlib import file_digest, sha256
import json
from pathlib import Path
import re
from subprocess import PIPE, Popen, SubprocessError
import tarfile
from tempfile import TemporaryDirectory
import tomllib
from urllib.parse import quote
from xml.etree import ElementTree as ET

from recipes.common import LimitedReader, RECIPE_LIMIT

INCLUDE_BYTES = 100_000
INCLUDE_USE = re.compile(rb"%(?:\{(?:!?\?)?)?(?:include|load)\b")
REPOMD_LIMIT = 1 << 20
PRIMARY_LIMIT = 32 << 20
SRPM_LIMIT = 2 << 30
PAYLOAD_LIMIT = 8 << 30
EXTRACTED_LIMIT = 64 << 20
MEMBER_LIMIT = 16_384
CHUNK = 128 << 10
REPO_NS = "{http://linux.duke.edu/metadata/repo}"
PRIMARY_NS = "{http://linux.duke.edu/metadata/common}"


@dataclass(frozen=True)
class Source:
    path: str
    checksum: str
    size: int


def checksum(value):
    if not re.fullmatch(r"[0-9a-f]{64}", value or ""):
        raise ValueError(f"invalid SHA-256 {value!r}")
    return value


def positive_size(value, limit, label):
    size = int(value)
    if not 0 < size <= limit:
        raise ValueError(f"{label}: size {size} outside 1..{limit}")
    return size


def element(parent, tag):
    child = parent.find(tag)
    if child is None:
        raise ValueError(f"{parent.tag} has no {tag}")
    return child


def checked_location(data, namespace, directory, suffix):
    name = element(data, namespace + "location").attrib["href"]
    if not re.fullmatch(rf"{directory}/[A-Za-z0-9_.+~-]+{re.escape(suffix)}", name):
        raise ValueError(f"unsafe repository path {name!r}")
    return name


def xml_sha256(data, namespace, tag="checksum"):
    value = element(data, namespace + tag)
    if value.get("type") != "sha256":
        raise ValueError(f"unsupported checksum type {value.get('type')!r}")
    return checksum(value.text)


def digest(path):
    with path.open("rb") as stream:
        return file_digest(stream, "sha256").hexdigest()


def verify(path, checked, size=None):
    if size is not None and path.stat().st_size != size:
        raise ValueError(f"size mismatch, expected {size} bytes")
    if digest(path) != checked:
        raise ValueError(f"SHA-256 mismatch, expected {checked}")


def download_verified(urls, path, checked, max_bytes, download, *, size=None, large=False):
    errors = []
    for url in urls:
        try:
            download(url, path, max_bytes, large=large)
            verify(path, checked, size)
            return
        except (SubprocessError, ValueError) as error:
            errors.append(f"{url}: {error}")
            path.unlink(missing_ok=True)
    raise ValueError("; ".join(errors))


@contextmanager
def process_output(command):
    with Popen(command, stdout=PIPE) as child:
        try:
            yield child.stdout
        except BaseException:
            child.kill()
            raise
        if child.wait():
            raise ValueError(f"{command[0]} failed reading {command[-1]}")


def decompress_primary(compressed, path, checked, size):
    hasher = sha256()
    with process_output(["zstd", "-dc", "--", str(compressed)]) as stream, path.open("wb") as out:
        bounded = LimitedReader(stream, size, str(compressed))
        while chunk := bounded.read(CHUNK):
            hasher.update(chunk)
            out.write(chunk)
    if bounded.remaining or hasher.hexdigest() != checked:
        raise ValueError("openEuler decompressed primary size or SHA-256 mismatch")


def metadata(path):
    parser = iter(ET.iterparse(path, events=("start", "end")))
    _, root = next(parser)
    if root.tag != PRIMARY_NS + "metadata":
        raise ValueError(f"unexpected primary root {root.tag!r}")
    seen = set()
    for event, entry in parser:
        if event != "end" or entry.tag != PRIMARY_NS + "package":
            continue
        if entry.get("type") != "rpm" or entry.findtext(PRIMARY_NS + "arch") not in ("src", "nosrc"):
            raise ValueError("non-source package in openEuler source repository")
        href = checked_location(entry, PRIMARY_NS, "Packages", ".rpm")
        if not href.endswith((".src.rpm", ".nosrc.rpm")) or href in seen:
            raise ValueError(f"invalid or duplicate SRPM location {href!r}")
        seen.add(href)
        checked = xml_sha256(entry, PRIMARY_NS)
        size = positive_size(element(entry, PRIMARY_NS + "size").attrib["package"], SRPM_LIMIT, href)
        root.remove(entry)
        yield Source(href, checked, size)
    if not seen or len(seen) != int(root.attrib["packages"]):
        raise ValueError("openEuler primary package count mismatch")


def repository(lock_path, cache, download):
    with lock_path.open("rb") as stream:
        lock = tomllib.load(stream)
    repomd_url = lock["repomd"]
    base, separator, _ = repomd_url.partition("repodata/repomd.xml")
    if not separator or repomd_url != base + separator:
        raise ValueError(f"invalid repomd URL {repomd_url!r}")
    mirrors = [base, *lock["mirrors"]]
    repomd_sha = checksum(lock["sha256"])
    directory = cache / "metadata"
    directory.mkdir(exist_ok=True)
    repomd = directory / repomd_sha
    if not repomd.is_file():
        with TemporaryDirectory(dir=directory) as temporary:
            scratch = Path(temporary) / "repomd.xml"
            download_verified(
                [repomd_url, *(url + separator for url in mirrors[1:])],
                scratch, repomd_sha, REPOMD_LIMIT, download,
            )
            scratch.replace(repomd)
    else:
        verify(repomd, repomd_sha)
    root = ET.parse(repomd).getroot()
    if root.tag != REPO_NS + "repomd":
        raise ValueError(f"unexpected repomd root {root.tag!r}")
    primary, = root.findall(REPO_NS + "data[@type='primary']")
    href = checked_location(primary, REPO_NS, "repodata", ".xml.zst")
    primary_sha = xml_sha256(primary, REPO_NS)
    compressed_size = positive_size(primary.findtext(REPO_NS + "size"), PRIMARY_LIMIT, href)
    open_sha = xml_sha256(primary, REPO_NS, "open-checksum")
    open_size = positive_size(primary.findtext(REPO_NS + "open-size"), PRIMARY_LIMIT, href)
    expanded = directory / open_sha
    if not expanded.is_file():
        with TemporaryDirectory(dir=directory) as temporary:
            scratch = Path(temporary)
            compressed = scratch / "primary.xml.zst"
            download_verified(
                [url + quote(href) for url in mirrors], compressed, primary_sha, compressed_size,
                download, size=compressed_size,
            )
            decompress_primary(compressed, scratch / "primary.xml", open_sha, open_size)
            (scratch / "primary.xml").replace(expanded)
    else:
        verify(expanded, open_sha, open_size)
    provenance = {"repomd": repomd_url, "sha256": repomd_sha, "primary": href, "primary_sha256": primary_sha}
    return mirrors, metadata(expanded), provenance


def extract(stream, destination):
    """Validate every archive member; only write specs and small include candidates."""
    files = destination / "files"
    files.mkdir()
    sizes, hashes = {}, {}
    spec_names = []
    uses_includes = False
    total = 0
    stream = LimitedReader(stream, PAYLOAD_LIMIT, "SRPM payload")
    with tarfile.open(fileobj=stream, mode="r|", bufsize=CHUNK) as archive:
        for index, member in enumerate(archive, 1):
            if index > MEMBER_LIMIT:
                raise ValueError(f"SRPM has over {MEMBER_LIMIT} members")
            name = member.name
            # A source archive can contain auxiliary patch names outside the
            # recipe manifest's path policy. Reject those members, not its
            # valid top-level spec and includes.
            if (not name or name == "." or ".." in name or "/" in name or "\\" in name
                    or any(ord(char) < 32 or ord(char) == 127 for char in name)
                    or not member.isfile()):
                continue
            if member.size < 0 or name in sizes:
                raise ValueError(f"invalid size or duplicate SRPM member {name!r}")
            sizes[name] = member.size
            is_spec = name.endswith(".spec")
            if is_spec:
                if member.size > RECIPE_LIMIT:
                    raise ValueError(f"{name}: spec exceeds {RECIPE_LIMIT} bytes")
                spec_names.append(name)
            elif member.size > INCLUDE_BYTES:
                continue
            total += member.size
            if total > EXTRACTED_LIMIT:
                raise ValueError(f"SRPM extracted members exceed {EXTRACTED_LIMIT} bytes")
            with archive.extractfile(member) as source:
                data = source.read()
            (files / name).write_bytes(data)
            hashes[name] = sha256(data).hexdigest()
            if is_spec and INCLUDE_USE.search(data):
                uses_includes = True
    # Consume tar padding so the converter can finish, still under the payload cap.
    while stream.read(CHUNK):
        pass
    if not spec_names:
        raise ValueError("SRPM contains no top-level .spec")
    if not uses_includes:
        for name in hashes.keys() - set(spec_names):
            (files / name).unlink()
            del hashes[name]
        sizes.clear()
    (destination / "members.json").write_text(json.dumps([spec_names, sizes, hashes]), encoding="utf-8")


def cached_members(path):
    specs, sizes, hashes = json.loads((path / "members.json").read_bytes())
    inputs, includes = {}, {}
    for name, expected_sha in hashes.items():
        file = path / "files" / name
        data = file.read_bytes()
        if sha256(data).hexdigest() != expected_sha:
            raise ValueError(f"corrupt cached SRPM member {file}")
        if name in specs:
            inputs[name] = data
        if name in sizes and sizes[name] <= INCLUDE_BYTES:
            includes[name] = data
    return inputs, includes, sizes


def source_files(cache, mirrors, source, download, *, load=True):
    path = cache / source.checksum
    if not path.is_dir():
        with TemporaryDirectory(dir=cache) as temporary:
            scratch = Path(temporary)
            srpm = scratch / "source.rpm"
            download_verified(
                [url + quote(source.path) for url in mirrors], srpm, source.checksum,
                source.size, download, size=source.size, large=True,
            )
            output = scratch / "output"
            output.mkdir()
            # Convert to a tar stream without using archive extraction to write to the filesystem.
            # Preserve names for validation and never apply archive ownership or permissions.
            command = ["bsdtar", "-cPf", "-", "--format", "pax", f"@{srpm}"]
            try:
                with process_output(command) as stream:
                    extract(stream, output)
            except (ValueError, tarfile.TarError, SubprocessError) as error:
                raise ValueError(f"{source.path}: {error}") from error
            try:
                output.rename(path)
            except OSError as error:
                if error.errno not in (EEXIST, ENOTEMPTY):
                    raise
    if load:
        return cached_members(path)
