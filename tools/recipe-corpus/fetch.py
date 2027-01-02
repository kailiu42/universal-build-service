# SPDX-License-Identifier: Apache-2.0
"""Emit prjconf case paths or a locked shard of spec NDJSON requests."""

from argparse import ArgumentParser
from base64 import b64encode
from concurrent.futures import ThreadPoolExecutor
from errno import EEXIST, ENOTEMPTY
from fnmatch import fnmatchcase
from functools import partial
from hashlib import md5, sha256
from itertools import islice
import json
from pathlib import Path, PurePosixPath
import re
from subprocess import CalledProcessError, SubprocessError, TimeoutExpired, check_output, run
import sys
import tarfile
from tempfile import TemporaryDirectory
from time import monotonic
import tomllib
from xml.etree import ElementTree
from urllib.parse import quote

import openeuler
from openeuler import INCLUDE_BYTES, INCLUDE_USE, digest
from recipes.common import Excluded, FetchDeadline, RECIPE_LIMIT

here = Path(__file__).resolve().parent
root = here.parents[1]
testdata = root / "testdata/recipe"
API = "https://api.opensuse.org/public/source"
USER_AGENT = "ubs-recipe-corpus/1.0"
XML_BYTES = 32 * 1024 * 1024
CONFIG_BYTES = 1024 * 1024
ARCHIVE_BYTES = 128 * 1024 * 1024
DOWNLOAD_JOBS = 4
SPEC_FAMILIES = ("spec-factory", "spec-rawhide", "spec-leap", "spec-openeuler")
with (here / "datasets.toml").open("rb") as source:
    manifest = tomllib.load(source)
tag, commit = (manifest["obs_build"][key] for key in ("tag", "commit"))


def git(path, *args):
    return check_output(["git", "-C", path, *args], text=True).strip()


def checkout(out):
    dest = out / "obs-build"
    if not dest.is_dir():
        with TemporaryDirectory(dir=out) as temp:
            scratch = Path(temp) / "upstream"
            scratch.mkdir()
            git(scratch, "init", "-q")
            git(
                scratch, "fetch", "--depth=1", "https://github.com/openSUSE/obs-build.git",
                f"refs/tags/{tag}:refs/tags/{tag}",
            )
            if git(scratch, "rev-parse", f"refs/tags/{tag}^{{commit}}") != commit:
                raise ValueError(f"upstream tag {tag} does not point at {commit}")
            git(scratch, "checkout", "-q", "--detach", commit)
            try:
                scratch.rename(dest)
            except OSError as error:
                # Another shard may have installed the checkout first.
                if error.errno not in (EEXIST, ENOTEMPTY):
                    raise
    if git(dest, "rev-parse", "HEAD") != commit or git(dest, "status", "--porcelain"):
        raise ValueError(f"invalid cached upstream checkout: {dest}")
    return dest


def download(url, dest, limit, *, large=False, deadline=None):
    time_limits = (
        ["--max-time", "1800", "--speed-limit", "10240", "--speed-time", "60"]
        if large else ["--max-time", "180"]
    )
    args = [
        "curl", "--disable", "--fail", "--silent", "--show-error", "--location",
        "--proto", "=https", "--proto-redir", "=https",
        "--user-agent", USER_AGENT, "--retry", "6",
        "--connect-timeout", "10", *time_limits,
        "--max-filesize", str(max(1, limit)), "--output", dest, url,
    ]
    for attempt in range(2):
        remaining = None if deadline is None else deadline - monotonic()
        if remaining is not None and remaining <= 0:
            raise FetchDeadline
        try:
            run(args, check=True, timeout=remaining)
            break
        except TimeoutExpired as error:
            raise FetchDeadline from error
        except CalledProcessError as error:
            # curl --retry does not retry a dropped TLS handshake (35).
            # Reopen it once; don't retry HTTP errors or trust failures here.
            if error.returncode != 35 or attempt != 0:
                raise
    if dest.stat().st_size > limit:
        raise ValueError(f"{url} exceeded {limit} bytes")


def atomic_copy(url, dest, limit, verify=None, *, large=False):
    with TemporaryDirectory(dir=dest.parent) as temp:
        scratch = Path(temp) / "download"
        download(url, scratch, limit, large=large)
        if verify is not None:
            verify(scratch)
        scratch.replace(dest)


def snapshot(out, entry):
    checksum = entry["sha256"]
    if not re.fullmatch("[0-9a-f]{64}", checksum):
        raise ValueError(f"invalid sha256 {checksum!r}")
    cache = out / "snapshots"
    cache.mkdir(exist_ok=True)
    filename = cache / checksum

    def verify(path):
        if digest(path) != checksum:
            raise ValueError(f"sha256 mismatch for {path}")

    if not filename.is_file():
        project = quote(entry["project"], safe=":")
        revision = int(entry["revision"])
        url = f"{API}/{project}/_config?rev={revision}"
        atomic_copy(url, filename, CONFIG_BYTES, verify)
    else:
        verify(filename)
    return filename


def prjconf_cases(out, shard):
    upstream = checkout(out)
    inputs = {
        f"build:{name}": upstream / name
        for name in git(upstream, "ls-files", "--", "configs").splitlines()
        if fnmatchcase(name, manifest["upstream_configs"])
    }
    cases = {"upstream-" + filename.stem: [filename] for filename in inputs.values()}
    required = {layer for project in manifest["project"] for layer in project["layers"]}
    for entry in manifest["source"]:
        key = "obs:" + entry["id"]
        if key not in required:
            continue
        if key in inputs:
            raise ValueError(f"duplicate source {key}")
        inputs[key] = snapshot(out, entry)
    for project in manifest["project"]:
        case = "project-" + project["id"]
        if case in cases:
            raise ValueError(f"duplicate project {case}")
        cases[case] = [inputs[layer] for layer in project["layers"]]
    arches = json.dumps(manifest["arches"], ensure_ascii=True)

    for case, layers in sorted(cases.items()):
        if not in_shard(case, shard):
            continue
        if not re.fullmatch(r"[A-Za-z0-9_.-]+", case) or not layers:
            raise ValueError(f"empty or invalid case {case!r}")
        directory = out / "cases" / case
        directory.mkdir(parents=True, exist_ok=True)
        paths = [f"layer-{index}.conf" for index in range(len(layers) - 1)]
        for src, name in zip(layers, [*paths, "input.conf"], strict=True):
            (directory / name).write_bytes(src.read_bytes())
        (directory / "case.toml").write_text(
            f"arches = {arches}\nconfigs = {json.dumps(paths)}\nprobe_macros = true\n",
            encoding="utf-8",
        )
        print(directory)


def parse_shard(value):
    if not re.fullmatch(r"[1-9][0-9]*/[1-9][0-9]*", value):
        raise ValueError("expected a one-based INDEX/TOTAL shard")
    index, total = map(int, value.split("/"))
    if index > total:
        raise ValueError("shard index exceeds total")
    return index, total


def in_shard(key, shard):
    index, total = shard
    return total == 1 or 1 + int.from_bytes(sha256(key.encode()).digest()[:8], "big") % total == index


def encode(data):
    return b64encode(data).decode("ascii")


def emit(value, stream=None):
    print(json.dumps(value, separators=(",", ":")), file=stream)


def source_digest(value):
    if not re.fullmatch(r"[0-9a-f]{32}", value):
        raise ValueError(f"invalid OBS digest {value!r}")
    return value


def xml(path, tag):
    root = ElementTree.parse(path).getroot()
    if root.tag != tag:
        raise ValueError(f"unexpected XML root {root.tag!r} in {path} (expected {tag})")
    return root


def factory_sources(path):
    packages = {}
    empty = []
    seen = set()
    for info in xml(path, "sourceinfolist").findall("sourceinfo"):
        name = info.attrib["package"]
        if name in seen:
            raise ValueError(f"duplicate Factory package {name!r}")
        seen.add(name)
        package, separator, flavor = name.rpartition(":")
        if not separator or package in ("_product", "_patchinfo"):
            package, flavor = name, ""
        revision = info.get("srcmd5")
        error = info.findtext("error")
        if error == "no source uploaded":
            empty.append(name)
            continue
        if revision is None:
            raise ValueError(f"Factory {name!r} has no srcmd5: {error}")
        packages.setdefault((package, source_digest(revision)), {})[flavor] = info.findtext("filename")
    if not packages:
        raise ValueError("Factory source snapshot is empty")
    return packages, empty


def leap_sources(path):
    if digest(path) != manifest["spec"]["leap_sha256"]:
        raise ValueError(f"SHA-256 mismatch for Leap lock {path}")
    packages, fallbacks = {}, {}
    seen = set()
    with path.open(encoding="utf-8") as stream:
        if stream.readline().rstrip("\n") != "package\tflavor\tsrcmd5\tlsrcmd5\tfilename":
            raise ValueError(f"invalid Leap lock header in {path}")
        for row in stream:
            package, flavor, revision, link, filename = row.rstrip("\n").split("\t")
            flavor = "" if flavor == "-" else flavor
            key = package, source_digest(revision)
            flavors = packages.setdefault(key, {})
            if not package or (package, flavor) in seen:
                raise ValueError(f"invalid or duplicate Leap package {package!r}:{flavor!r}")
            seen.add((package, flavor))
            flavors[flavor] = None if filename == "-" else filename
            if link != "-" and fallbacks.setdefault(key, source_digest(link)) != link:
                raise ValueError(f"inconsistent Leap link digest for {key}")
    if not packages:
        raise ValueError("Leap source lock is empty")
    return packages, fallbacks


def obs_files(project, cache, key, fallbacks):
    package, revision = key
    package_url = f"{project}/{quote(package, safe='')}"
    directory = cache / revision
    directory.mkdir(exist_ok=True)
    listing = directory / "files.xml"

    def checked_listing(path):
        root = xml(path, "directory")
        if root.get("srcmd5") != revision or root.find(".//error") is not None:
            raise ValueError(f"invalid OBS source directory for {package_url} at {revision}")
        return root

    request_revision = revision
    if not listing.exists():
        def fetch_listing(rev):
            atomic_copy(f"{package_url}?rev={rev}&expand=1", listing, XML_BYTES, checked_listing)

        try:
            fetch_listing(revision)
        except (SubprocessError, ValueError, ElementTree.ParseError):
            if key not in fallbacks:
                raise
            request_revision = fallbacks[key]
            fetch_listing(request_revision)
    entries = {}
    for entry in checked_listing(listing).findall("entry"):
        name = entry.attrib["name"]
        size = int(entry.attrib["size"])
        if name in entries or size < 0:
            raise ValueError(f"malformed OBS source entry {package!r}/{name!r}")
        entries[name] = source_digest(entry.attrib["md5"]), size

    def read_file(name):
        checksum, size = entries[name]
        dest = directory / checksum
        file_url = f"{package_url}/{quote(name, safe='')}"
        if name.endswith(".spec") and size > RECIPE_LIMIT:
            raise ValueError(f"{file_url}: spec exceeds {RECIPE_LIMIT} bytes")

        def verified_bytes(path):
            if path.stat().st_size != size:
                raise ValueError(f"size mismatch for {file_url}")
            data = path.read_bytes()
            if md5(data, usedforsecurity=False).hexdigest() != checksum:
                raise ValueError(f"content does not match the OBS revision for {file_url}")
            return data

        if not dest.exists():
            with TemporaryDirectory(dir=directory) as temp:
                scratch = Path(temp) / "download"

                def fetch_file(rev):
                    download(f"{file_url}?rev={rev}&expand=1", scratch, size)
                    return verified_bytes(scratch)

                try:
                    data = fetch_file(request_revision)
                except (SubprocessError, ValueError):
                    if request_revision != revision or key not in fallbacks:
                        raise
                    data = fetch_file(fallbacks[key])
                scratch.replace(dest)
                return data
        return verified_bytes(dest)

    specs = {name: read_file(name) for name in sorted(entries) if name.endswith(".spec")}
    includes = {}
    include_sizes = {}
    if any(INCLUDE_USE.search(data) for data in specs.values()):
        include_sizes = {name: size for name, (_, size) in sorted(entries.items())}
        if sum(size for size in include_sizes.values() if size <= INCLUDE_BYTES) > openeuler.EXTRACTED_LIMIT:
            raise ValueError(f"{package_url}: total small includes exceed {openeuler.EXTRACTED_LIMIT} bytes")
        includes = {
            name: encode(specs[name] if name in specs else read_file(name))
            for name, size in include_sizes.items() if size <= INCLUDE_BYTES
        }
    return specs, includes, include_sizes


def bounded_map(fetch, keys, workers):
    workers = min(DOWNLOAD_JOBS, workers)
    keys = iter(keys)
    with ThreadPoolExecutor(max_workers=workers) as executor:
        # Bound both in-flight downloads and completed package payloads retained in memory.
        while group := list(islice(keys, workers)):
            yield from zip(group, executor.map(fetch, group), strict=True)


def obs_cases(project, cache, selected, workers, fallbacks):
    fetch = partial(obs_files, project, cache, fallbacks=fallbacks)
    for key, (specs, includes, sizes) in bounded_map(fetch, sorted(selected), workers):
        package, _ = key
        for flavor, chosen in sorted(selected[key].items()):
            if flavor and chosen:
                if chosen.endswith(".spec"):
                    if chosen not in specs:
                        raise ValueError(f"OBS {package}:{flavor} selected missing spec {chosen!r}")
                    yield package, flavor, chosen, specs[chosen], includes, sizes
            else:
                for name, data in specs.items():
                    yield package, flavor, name, data, includes, sizes


def rawhide_snapshot(lookaside, cache, scratch):
    index = scratch / "rawhide-index"
    download(lookaside, index, XML_BYTES)
    names = re.findall(rb'href="(rpm-specs-[0-9]{8}\.tar\.xz)"', index.read_bytes())
    if not names:
        raise ValueError(f"no dated Rawhide spec tarball in {lookaside}")
    name = max(names).decode("ascii")
    archive = cache / name
    if not archive.exists():
        atomic_copy(lookaside + name, archive, ARCHIVE_BYTES, large=True)
    return archive, {"url": lookaside + name, "sha256": digest(archive)}


def rawhide_cases(archive, shard):
    seen = set()
    with tarfile.open(archive, "r|xz") as source:
        for entry in source:
            if not entry.name.endswith(".spec"):
                continue
            name = PurePosixPath(entry.name)
            if name.is_absolute() or ".." in name.parts or not entry.isfile():
                raise ValueError(f"invalid Rawhide spec archive member {entry.name!r}")
            if name in seen:
                raise ValueError(f"duplicate Rawhide spec {entry.name!r}")
            seen.add(name)
            if in_shard(f"rawhide:{name}", shard):
                if entry.size > RECIPE_LIMIT:
                    raise ValueError(f"{name}: spec exceeds {RECIPE_LIMIT} bytes")
                with source.extractfile(entry) as stream:
                    yield name.stem, "", str(name), stream.read(), {}, {}
    if not seen:
        raise ValueError("Rawhide archive contains no specs")


def spec_configs(out, rows, config_sets, lock, factory_project, scratch):
    obs_sources = {entry["id"]: entry for entry in manifest["source"]}
    layers = {}
    for row in rows:
        for layer in row["layers"]:
            if layer in layers:
                continue
            origin, name = layer.split(":", 1)
            if origin == "obs":
                entry = obs_sources[name]
                data = snapshot(out, entry).read_bytes()
                provenance = {key: entry[key] for key in ("project", "revision", "sha256")}
            elif origin == "build":
                data = (checkout(out) / name).read_bytes()
                if re.fullmatch(rb"\S*", data.strip()):
                    raise ValueError(f"{layer} contains a filename or is empty, not a config")
                provenance = {"path": name, "sha256": sha256(data).hexdigest()}
            elif origin == "local":
                path = testdata / "real-corpus" / name
                data = path.read_bytes()
                provenance = {"path": str(path.relative_to(root)), "sha256": sha256(data).hexdigest()}
            elif layer == "rolling:factory":
                config = scratch / "factory.conf"
                url = f"{factory_project}/_config"
                download(url, config, CONFIG_BYTES)
                data = config.read_bytes()
                provenance = {"url": url, "sha256": sha256(data).hexdigest()}
            else:
                raise ValueError(f"unknown spec config layer {layer!r}")
            lock["configs"][layer] = provenance
            layers[layer] = encode(data)
        lock["matrix"][row["id"]] = row

    def emit_config_sets(stream):
        for row in rows:
            emit({
                "config_set": row["id"],
                "configs": [layers[layer] for layer in row["layers"]],
            }, stream)

    if config_sets is None:
        emit_config_sets(None)
    else:
        with config_sets.open("w", encoding="utf-8") as stream:
            emit_config_sets(stream)


def family_cases(source, out, shard, jobs, lock, factory_project, scratch, deadline, cache_only):
    spec = manifest["spec"]
    if source == "rawhide":
        archive, lock[source] = rawhide_snapshot(spec["rawhide_lookaside"], out, scratch)
        yield from rawhide_cases(archive, shard)
        return
    cache = out / source
    cache.mkdir(exist_ok=True)
    if source == "openeuler":
        download_before = partial(download, deadline=deadline)
        mirrors, packages, lock[source] = openeuler.repository(
            testdata / "datasets" / spec["openeuler_lock"], cache, download_before,
        )
        candidates = [package for package in packages if in_shard(f"{source}:{package.path}", shard)]
        fetch = partial(openeuler.source_files, cache, mirrors, download=download_before, load=not cache_only)
        for package, result in bounded_map(fetch, candidates, jobs):
            if cache_only:
                continue
            specs, includes, sizes = result
            includes = {name: encode(content) for name, content in includes.items()}
            identity = PurePosixPath(package.path).name.removesuffix(".rpm")
            for name, data in sorted(specs.items()):
                yield identity, "", name, data, includes, sizes
        if cache_only:
            print(f"cached {len(candidates)} verified openEuler SRPM extracts", file=sys.stderr)
        return
    if source == "leap":
        path = testdata / "datasets" / spec["leap_lock"]
        packages, fallbacks = leap_sources(path)
        project = f"{API}/{quote(spec['leap_project'], safe=':')}"
        lock[source] = {"project": project, "lock": path.name, "sha256": spec["leap_sha256"]}
    elif source == "factory":
        project, fallbacks = factory_project, {}
        listing = scratch / "factory-sourceinfo.xml"
        listing_url = f"{factory_project}?view=info"
        download(listing_url, listing, XML_BYTES, large=True)
        packages, empty = factory_sources(listing)
        lock[source] = {
            "url": listing_url,
            "sha256": digest(listing),
            "packages": {
                f"{package}:{revision}": sorted(flavors.items())
                for (package, revision), flavors in sorted(packages.items())
            },
            "empty_packages": sorted(empty),
        }
    else:
        raise ValueError(f"unknown spec source {source!r}")
    selected = {
        key: flavors for key, flavors in packages.items()
        if in_shard(f"{source}:{key[0]}", shard)
    }
    yield from obs_cases(project, cache, selected, jobs, fallbacks)


def spec_cases(out, args, deadline):
    spec = manifest["spec"]
    selected = [args.family.removeprefix("spec-")] if args.family else ["factory", "rawhide"]
    factory_project = f"{API}/{quote(spec['factory_project'], safe=':')}"
    lock = {"obs_build": commit, "shard": f"{args.shard[0]}/{args.shard[1]}", "configs": {}, "matrix": {}}
    counts = {}
    rows = [row for row in spec["matrix"] if row["source"] in selected]
    matrix = {
        source: [{
            "config_set": row["id"],
            "arches": row["arches"],
            "profiles": ["backend", "default"],
            "timeout_seconds": min(600, 60 + 30 * len(row["arches"])),
        } for row in rows if row["source"] == source]
        for source in selected
    }
    with TemporaryDirectory(dir=out) as temp:
        scratch = Path(temp)
        if not args.cache_only:
            spec_configs(out, rows, args.config_sets, lock, factory_project, scratch)
        for source in selected:
            def records():
                cases = family_cases(source, out, args.shard, args.jobs, lock, factory_project,
                                     scratch, deadline, args.cache_only)
                for package, flavor, name, data, includes, sizes in cases:
                    record = {"input": encode(data), "recipe_name": PurePosixPath(name).name}
                    if source in ("factory", "leap"):
                        record["obspackage"] = package
                    if flavor:
                        record["buildflavor"] = flavor
                    if sizes:
                        record.update(includes=includes, include_sizes=sizes)
                    for request in matrix[source]:
                        case = ":".join(
                            quote(part, safe="") for part in (request["config_set"], package, name, flavor)
                        )
                        yield {**record, "id": case, **request}

            counts[source] = 0
            for record in islice(records(), args.limit):
                emit(record)
                counts[source] += 1
    if args.cache_only:
        return
    if args.shard[1] == 1 and not all(counts.values()):
        raise ValueError(f"missing spec cases from a source: {counts}")
    lock["cases"] = counts
    lock_path = args.lock or out / "spec-lock.json"
    lock_path.write_text(json.dumps(lock, indent=2) + "\n", encoding="utf-8")


def main():
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, default=root / "target/recipe-corpus")
    parser.add_argument("--kind", choices=("prjconf", "spec"), default="prjconf")
    parser.add_argument("--family", choices=SPEC_FAMILIES, help="select one spec source")
    parser.add_argument("--shard", type=parse_shard, default=(1, 1), metavar="INDEX/TOTAL")
    parser.add_argument("--jobs", type=int, default=DOWNLOAD_JOBS)
    parser.add_argument("--lock", type=Path, help="write the spec snapshot lock to this path")
    parser.add_argument("--config-sets", type=Path, help="write batch prelude separately from requests")
    parser.add_argument("--limit", type=int, help="cap the number of emitted cases per spec source")
    parser.add_argument("--cache-only", action="store_true", help="prefetch the openEuler source cache")
    parser.add_argument("--max-seconds", type=int, help="limit openEuler prefetch time (exit 75)")
    args = parser.parse_args()
    if args.jobs < 1:
        parser.error("--jobs must be positive")
    if args.kind != "spec" and (args.family or args.limit is not None or args.cache_only):
        parser.error("--family, --limit and --cache-only require --kind spec")
    if args.limit is not None and (args.limit < 1 or args.cache_only):
        parser.error("--limit must be positive and is only available when emitting cases")
    if args.cache_only and args.family != "spec-openeuler":
        parser.error("--cache-only requires --family spec-openeuler")
    if args.max_seconds is not None and (args.max_seconds < 1 or not args.cache_only):
        parser.error("--max-seconds must be positive and requires --cache-only")
    args.out.mkdir(parents=True, exist_ok=True)
    out = args.out.resolve()
    deadline = monotonic() + args.max_seconds if args.max_seconds is not None else None
    try:
        if args.kind == "spec":
            spec_cases(out, args, deadline)
        else:
            prjconf_cases(out, args.shard)
    except FetchDeadline:
        print("recipe corpus fetch: time limit reached; rerun to resume", file=sys.stderr)
        return 75
    except (ValueError, OSError, SubprocessError, tarfile.TarError, Excluded, ElementTree.ParseError) as error:
        print(f"recipe corpus fetch: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
