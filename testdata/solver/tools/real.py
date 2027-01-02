#!/usr/bin/env python3
"""Prepare pinned distribution indexes for the BSSolv differential corpus."""

import argparse
import base64
from collections import defaultdict, deque
from concurrent.futures import ProcessPoolExecutor, ThreadPoolExecutor
from dataclasses import dataclass
import gzip
import hashlib
import io
import json
import lzma
import os
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import tempfile
import tomllib
import urllib.request
import xml.etree.ElementTree as ET


HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
CORPUS = HERE.parent / "real"
COMMON = "{http://linux.duke.edu/metadata/common}"
RPM = "{http://linux.duke.edu/metadata/rpm}"
FILELISTS = "{http://linux.duke.edu/metadata/filelists}"
RPM_ARCHES = {"x86_64", "noarch", "i686", "i586", "i486", "i386"}
RELATIONS = {"LT": "<", "LE": "<=", "EQ": "=", "GE": ">=", "GT": ">"}
PRIMARY_HEADER = (
    f'<metadata xmlns="{COMMON[1:-1]}" xmlns:rpm="{RPM[1:-1]}">'
).encode()
PRIMARY_ARCH = re.compile(rb"<arch>([^<]+)</arch>")
PRIMARY_ID = re.compile(rb"<checksum\b[^>]*>([^<]+)</checksum>")
PACKAGE_START = re.compile(rb"<package(?=[\s>])")


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def write_json(path, value):
    with path.open("w", encoding="utf-8") as stream:
        json.dump(value, stream, ensure_ascii=False, separators=(",", ":"))
        stream.write("\n")


def artifacts(spec):
    for repo in spec["repository"]:
        yield repo["index"]
        if "filelists" in repo:
            yield repo["filelists"]
    yield from spec.get("source", [])
    if "multibuild" in spec:
        yield spec["multibuild"]
    if "prjconf_input" in spec:
        yield spec["prjconf_input"]


def fetch(specs, workspace, full=False):
    downloads = workspace / "downloads"
    downloads.mkdir(exist_ok=True)

    def download(item):
        artifact, rolling = item
        filename = artifact["file"]
        target = downloads / ("rolling-" + filename if rolling else filename)
        digest = artifact["sha256"]
        if rolling or not target.exists() or sha256(target) != digest:
            partial = target.with_suffix(target.suffix + ".part")
            try:
                request = urllib.request.Request(
                    artifact["url"], headers={"User-Agent": "UBS differential corpus"}
                )
                with urllib.request.urlopen(request, timeout=120) as source, partial.open("wb") as out:
                    shutil.copyfileobj(source, out, length=1024 * 1024)
                digest = sha256(partial)
                if not rolling and digest != artifact["sha256"]:
                    raise ValueError(f"{artifact['url']}: unexpected SHA256 {digest}")
                partial.replace(target)
            finally:
                partial.unlink(missing_ok=True)
        return filename, (target, digest)

    items = [
        (artifact, full and spec.get("rolling", False) and artifact not in spec.get("source", []))
        for spec in specs
        for artifact in artifacts(spec)
    ]
    with ThreadPoolExecutor(max_workers=5) as threads:
        return dict(threads.map(download, items))


def oracle(workspace, mode, data):
    return json.loads(subprocess.check_output(
        ["bash", str(ROOT / "tools/solver-oracle/run.sh"), mode],
        input=json.dumps(data).encode(),
        env={**os.environ, "UBS_SOLV_WORKDIR": str(workspace)},
    ))


def unpack(source, digest, dist, workspace):
    output = workspace / "unpacked" / f"{digest}-{source.name.split('.')[0]}"
    output.parent.mkdir(exist_ok=True)
    if output.exists():
        return output
    partial = output.with_suffix(".part")
    try:
        with partial.open("wb") as out:
            if source.suffix == ".zst":
                subprocess.run(["zstd", "-dc", source], stdout=out, check=True)
            elif source.suffix == ".xz":
                with lzma.open(source) as stream:
                    shutil.copyfileobj(stream, out)
            elif dist == "apk":
                with tarfile.open(source) as archive, archive.extractfile("APKINDEX") as stream:
                    shutil.copyfileobj(stream, out)
            elif dist == "arch":
                # libsolv's archrepo2solv reads a plain tar from stdin.
                with tarfile.open(source) as archive, tarfile.open(fileobj=out, mode="w") as tar:
                    for entry in archive:
                        if entry.isfile():
                            with archive.extractfile(entry) as stream:
                                tar.addfile(entry, stream)
        partial.replace(output)
    finally:
        partial.unlink(missing_ok=True)
    return output


def items_xml(path, namespace):
    # Keep at most one completed package in the tree.
    with path.open("rb") as stream:
        context = iter(ET.iterparse(stream, ("start", "end")))
        _, root = next(context)
        for event, element in context:
            if event == "end" and element.tag == namespace + "package":
                yield element
                root.remove(element)


def rpm_xml_records(path):
    # RPM metadata encodes literal `<` in tag contents. Split on the package
    # end tag so multi-GiB indexes don't need an XML tree for records we discard.
    with path.open("rb") as stream:
        pending = b""
        marker = b"</package>"
        while chunk := stream.read(1024 * 1024):
            *records, pending = (pending + chunk).split(marker)
            for record in records:
                if match := PACKAGE_START.search(record):
                    yield record[match.start():] + marker
                else:
                    raise ValueError(f"{path}: malformed package")


def rpm_binary_records(path):
    allowed = {arch.encode() for arch in RPM_ARCHES}
    for raw in rpm_xml_records(path):
        if PRIMARY_ARCH.search(raw)[1] in allowed:
            yield raw


def paragraphs(path):
    with path.open(encoding="utf-8") as stream:
        lines = []
        for line in stream:
            if line == "\n":
                if lines:
                    yield "".join(lines)
                    lines.clear()
            else:
                lines.append(line)
        if lines:
            yield "".join(lines)


def fields(raw, sep=":"):
    result = {}
    for line in raw.splitlines():
        if line.startswith((" ", "\t")):
            result[key] += "\n" + line
        else:
            key, _, value = line.partition(sep)
            result[key] = value.lstrip()
    return result


def arch_entries(path):
    with tarfile.open(path) as archive:
        for entry in archive:
            if entry.name.endswith("/desc") and entry.isfile():
                with archive.extractfile(entry) as stream:
                    raw = stream.read()
                data = {}
                for part in raw.decode().strip().split("\n\n"):
                    key, *values = part.splitlines()
                    data[key.strip("%")] = values
                yield entry, raw, data


def rpm_version(attrs):
    epoch = attrs.get("epoch")
    return (
        (epoch + ":" if epoch and epoch != "0" else "")
        + attrs["ver"]
        + ("-" + attrs["rel"] if attrs.get("rel") else "")
    )


def rpm_dependencies(fmt, kind):
    for entry in fmt.iterfind(f"{RPM}{kind}/{RPM}entry"):
        attrs = entry.attrib
        name = attrs["name"]
        if attrs.get("flags") in RELATIONS and "ver" in attrs:
            yield f"{name} {RELATIONS[attrs['flags']]} {rpm_version(attrs)}"
        else:
            yield name


def deb_dependencies(text):
    # Keep the alternatives intact for BSSolv. OBS's .dsc reader consumes the
    # original paragraph for its own architecture and profile filtering.
    for item in text.split(","):
        if item.strip():
            yield " | ".join(
                re.sub(r"\s*\(([^)]+)\)", r" \1", re.split(r"\s+\[|\s+<[^<=>]", dep.strip(), maxsplit=1)[0])
                for dep in item.split("|")
            )


CAP = re.compile(r"(?:\([^()\s]+\)|[^()\s<>=|&!])+")


def capabilities(dependency):
    # Tokenize RPM rich terms without mistaking pkgconfig(foo) or ELF soname
    # qualifiers for groups. A token matching a version only over-retains a
    # record if a repository happens to expose that exact token as a capability.
    if dependency.startswith("("):
        yield from CAP.findall(dependency)
    else:
        for term in dependency.split("|"):
            term = term.strip().lstrip("!")
            if term:
                name = re.split(r"[\s<>=~]", term, maxsplit=1)[0]
                yield name.removesuffix(":any").removesuffix(":native")


@dataclass(slots=True)
class Binary:
    name: str
    source: str
    provides: tuple
    requires: tuple


def binaries(path, dist):
    if dist == "rpm":
        for raw in rpm_binary_records(path):
            package = ET.fromstring(PRIMARY_HEADER + raw + b"</metadata>")[0]
            name = package.findtext(COMMON + "name")
            fmt = package.find(COMMON + "format")
            source = fmt.findtext(RPM + "sourcerpm", "").removesuffix(".rpm")
            source = source.rsplit("-", 2)[0] if source else name
            yield package, Binary(
                name, source,
                tuple(rpm_dependencies(fmt, "provides")) + tuple(
                    file.text for file in fmt.iterfind(COMMON + "file")
                ),
                tuple(rpm_dependencies(fmt, "requires")),
            )
    elif dist == "deb":
        for raw in paragraphs(path):
            data = fields(raw)
            name = data["Package"]
            yield raw, Binary(
                name, data.get("Source", name).split()[0],
                tuple(deb_dependencies(data.get("Provides", ""))),
                tuple(dep for field in ("Depends", "Pre-Depends")
                      for dep in deb_dependencies(data.get(field, ""))),
            )
    elif dist == "apk":
        for raw in paragraphs(path):
            data = fields(raw)
            name = data["P"]
            yield raw, Binary(name, data.get("o", name), tuple(data.get("p", "").split()),
                              tuple(data.get("D", "").split()))
    else:
        for entry, raw, data in arch_entries(path):
            name = data["NAME"][0]
            yield (entry, raw), Binary(name, data.get("BASE", [name])[0],
                                       tuple(data.get("PROVIDES", [])), tuple(data.get("DEPENDS", [])))


def retain(catalogs, spec, cases, source_packages, config_roots):
    by_capability = defaultdict(list)
    selected = set()
    pending = deque()
    seeds = set(spec["seeds"])
    for repo_pos, catalog in enumerate(catalogs):
        for position, pkg in enumerate(catalog):
            key = (repo_pos, position)
            for cap in (pkg.name, *(cap for dep in pkg.provides for cap in capabilities(dep))):
                by_capability[cap].append(key)
            if pkg.name in seeds or pkg.source in seeds:
                pending.append(key)

    def providers(deps):
        for dep in deps:
            for cap in capabilities(dep):
                pending.extend(key for key in by_capability[cap] if key not in selected)

    for case in cases:
        providers(case.get("queries", []))
        for request in case.get("requests", []):
            providers(dep for dep in request if not dep.startswith("--"))
        for names in case.get("config", {}).get("fileprovides", {}).values():
            providers(names)
    for package in source_packages:
        providers(package["deps"])
    providers(config_roots)
    while pending:
        key = pending.popleft()
        if key not in selected:
            selected.add(key)
            repo, position = key
            providers(catalogs[repo][position].requires)
    return [{pos for index, pos in selected if index == repo} for repo in range(len(catalogs))]


def sources(spec, indexes, catalogs, downloads, workspace, full):
    packages = {}
    versions = {}
    seeds = set(spec["seeds"])
    dist = spec["dist"]
    flavors = {}
    if "multibuild" in spec:
        definition = spec["multibuild"]
        package = definition["package"]
        document = ET.parse(downloads[definition["file"]][0])
        flavors = {f"{package}-{item.text}": (f"{package}:{item.text}", item.text)
                   for item in document.iterfind("package")}

    def record(name, version, deps, **extra):
        packages[name] = {
            "name": name, "version": version, "deps": list(dict.fromkeys(deps)),
            "subpacks": [], **extra,
        }

    if dist == "arch":
        for path in indexes:
            for _, _, data in arch_entries(path):
                name = data["NAME"][0]
                source = data.get("BASE", [name])[0]
                if not (full or source in seeds or name in seeds):
                    continue
                deps = [dep for key in ("MAKEDEPENDS", "CHECKDEPENDS", "DEPENDS")
                        for dep in data.get(key, [])]
                if source not in packages:
                    record(source, data["VERSION"][0], deps)
                else:
                    pkg = packages[source]
                    pkg["deps"] = list(dict.fromkeys(pkg["deps"] + deps))
    elif dist == "apk":
        if not full:
            return []
        # The binary repositories are ordered main before community. A
        # package name present in both recipe directories has one graph node.
        main_recipes = set()
        with tarfile.open(downloads[spec["source"][0]["file"]][0]) as archive:
            for entry in archive:
                if not entry.isfile() or not entry.name.endswith("/APKBUILD"):
                    continue
                parts = entry.name.split("/")
                if len(parts) != 4 or parts[1] not in {"main", "community"}:
                    continue
                with archive.extractfile(entry) as stream:
                    raw = stream.read().decode()
                # APKINDEX does not describe build dependencies. Retain the
                # original shell text for the production APKBUILD parser.
                name = parts[2]
                if name not in main_recipes:
                    version = re.search(r"^pkgver=([^\n]+)", raw, re.M)[1].strip("\"'")
                    release = re.search(r"^pkgrel=([^\n]+)", raw, re.M)[1].strip("\"'")
                    record(name, f"{version}-r{release}", [], apkbuild=raw)
                    if parts[1] == "main":
                        main_recipes.add(name)
    else:
        for artifact in spec["source"]:
            path = unpack(*downloads[artifact["file"]], dist, workspace)
            if dist == "rpm":
                for item in items_xml(path, COMMON):
                    name = item.findtext(COMMON + "name")
                    if not (full or name in seeds):
                        continue
                    if item.findtext(COMMON + "arch") not in {"src", "nosrc"}:
                        continue
                    build_time = int(item.find(COMMON + "time").get("build"))
                    if build_time <= versions.get(name, -1):
                        continue
                    versions[name] = build_time
                    extra = {}
                    if name in flavors:
                        name, flavor = flavors[name]
                        extra["multibuild"] = flavor
                    fmt = item.find(COMMON + "format")
                    deps = (dep for dep in rpm_dependencies(fmt, "requires")
                            if not dep.startswith("rpmlib("))
                    record(name, rpm_version(item.find(COMMON + "version").attrib), deps, **extra)
            else:
                for raw in paragraphs(path):
                    data = fields(raw)
                    name = data["Package"]
                    if full or name in seeds:
                        deps = (dep for field in ("Build-Depends", "Build-Depends-Arch", "Build-Depends-Indep")
                                for dep in deb_dependencies(data.get(field, "")))
                        record(name, data["Version"], deps, dsc=raw)

    owned = defaultdict(set)
    for catalog in catalogs:
        for pkg in catalog:
            owned[pkg.source].add(pkg.name)
    originals = {name: source for source, (name, _) in flavors.items()}
    for name, pkg in packages.items():
        source = originals.get(name, name)
        pkg["subpacks"] = sorted(owned[source])
    return [packages[name] for name in sorted(packages)]


def rpm_filelists(path, output_path, kept, needed_files):
    # RPM filelists can unpack to several GiB. Reject non-selected records
    # before parsing their file elements. RPM metadata XML escapes `<` in
    # file names, so closing package tags are unambiguous record delimiters.
    pkgid = re.compile(rb'<package\s+pkgid="([^"]+)"')
    kept = {key.encode() for key in kept}
    with output_path.open("wb") as out:
        out.write(f'<filelists xmlns="{FILELISTS[1:-1]}">\n'.encode())
        for raw in rpm_xml_records(path):
            if pkgid.search(raw)[1] not in kept:
                continue
            if needed_files is None:
                out.write(raw + b"\n")
                continue
            item = ET.fromstring(raw)
            for item_file in item.findall("file"):
                if item_file.text not in needed_files:
                    item.remove(item_file)
            if item.find("file") is not None:
                out.write(ET.tostring(item, encoding="utf-8") + b"\n")
        out.write(b"</filelists>\n")


def filtered(dist, origin, target, selected):
    ids = set()
    if dist == "rpm":
        with target.open("wb") as out:
            out.write(PRIMARY_HEADER[:-1] + f' packages="{len(selected)}">\n'.encode())
            for position, raw in enumerate(rpm_binary_records(origin)):
                if position in selected:
                    ids.add(PRIMARY_ID.search(raw)[1].decode())
                    out.write(raw + b"\n")
            out.write(b"</metadata>\n")
        return ids
    if dist == "arch":
        with tarfile.open(target, mode="w") as tar:
            for position, ((entry, raw), _) in enumerate(binaries(origin, dist)):
                if position in selected:
                    tar.addfile(entry, io.BytesIO(raw))
        return ids
    with target.open("wb") as out:
        for position, (raw, _) in enumerate(binaries(origin, dist)):
            if position in selected:
                out.write(raw.encode())
                out.write(b"\n")
    return ids


def project_config(spec, target, downloads):
    config = spec["prjconf"]
    if "prjconf_input" in spec:
        source = downloads[spec["prjconf_input"]["file"]][0]
        if excluded := spec.get("prjconf_remove"):
            remove = {line.encode() for line in excluded}
            with source.open("rb") as stream, target.open("wb") as out:
                out.writelines(line for line in stream if line.rstrip(b"\r\n") not in remove)
        else:
            shutil.copyfile(source, target)
    elif config.startswith("obs-build:"):
        name = config.split(":", 1)[1]
        target.write_bytes(subprocess.check_output([
            os.getenv("CONTAINER_ENGINE", "docker"), "run", "--rm", "--network", "none",
            "--entrypoint", "/bin/sh", os.getenv("UBS_SOLV_IMAGE", "ubs-bssolv-oracle"),
            "-c", 'exec cat "$OBS_BUILD/configs/$1.conf"', "project-config", name,
        ]))
    else:
        source = ROOT / config if "/" in config else CORPUS / config
        if source.resolve() != target.resolve():
            shutil.copyfile(source, target)
    if overlay := spec.get("prjconf_overlay"):
        with target.open("a", encoding="utf-8") as stream:
            stream.write("\n" + overlay + "\n")


def repository_specs(spec):
    return [{"name": repo["name"], "solv": f"{spec['name']}-{repo['name']}.solv"}
            for repo in spec["repository"]]


def case_specs(spec):
    repositories = repository_specs(spec)
    for case in spec["cases"]:
        data = dict(case)
        order = repositories[::-1] if data.pop("reverse_repositories", False) else repositories
        yield {
            **data, "name": f"{spec['name']}/{case['name']}",
            "kind": "providers" if "queries" in case else "expand",
            "pool": {"dist": spec["dist"], "repositories": order},
        }


def apk_archive(index, target):
    # The gzip envelope also distinguishes v2 from libsolv's APKv3 probe:
    # a plain tar whose first member is APKINDEX starts with b"A".
    member = tarfile.TarInfo("APKINDEX")
    member.size = index.stat().st_size
    with tarfile.open(target, mode="w:gz") as archive, index.open("rb") as stream:
        archive.addfile(member, stream)
    return target


def combine_catalog(workspace, name, dist, inputs):
    target = workspace / f"{name}-catalog.index"
    if dist == "arch":
        with tarfile.open(target, mode="w") as output:
            for path in inputs:
                with tarfile.open(workspace / path) as archive:
                    for entry in archive:
                        if entry.isfile():
                            with archive.extractfile(entry) as content:
                                output.addfile(entry, content)
    else:
        with target.open("wb") as output:
            for path in inputs:
                with (workspace / path).open("rb") as content:
                    shutil.copyfileobj(content, output)
                output.write(b"\n\n")
        target = apk_archive(target, target.with_suffix(".tar.gz"))
    return {"file": target.name, "solv": f"{name}-catalog.solv"}


def prepare(spec, downloads, workspace, full):
    name, dist = spec["name"], spec["dist"]
    print(f"Preparing {name} ({'full' if full else 'curated'})", flush=True)
    repositories = repository_specs(spec)
    cases = list(case_specs(spec))
    indexes = [unpack(*downloads[repo["index"]["file"]], dist, workspace)
               for repo in spec["repository"]]
    catalogs = [[pkg for _, pkg in binaries(path, dist)] for path in indexes]
    packages = sources(spec, indexes, catalogs, downloads, workspace, full)
    config_file = f"{name}.prjconf"
    roots = spec.get("extra_build_roots", [])
    if packages:
        project_config(spec, workspace / config_file, downloads)
        if not full:
            roots = roots + oracle(workspace, "config_roots", {
                "dist": dist, "arch": spec["arch"], "prjconf": config_file,
            })
    selection = (
        [range(len(catalog)) for catalog in catalogs] if full
        else retain(catalogs, spec, cases, packages, roots)
    )
    inputs = []
    text_indexes = []
    counts = {}
    for repo, binary_repo, path, selected, catalog in zip(
        spec["repository"], repositories, indexes, selection, catalogs
    ):
        filename = binary_repo["solv"]
        counts[filename] = len(selected)
        index_path = workspace / f"{filename}.index"
        # Non-RPM full indexes have no records for unrelated architectures.
        if full and dist != "rpm":
            index_path = path
        else:
            ids = filtered(dist, path, index_path, selected)
        text_indexes.append(str(index_path.relative_to(workspace)))
        if dist == "apk":
            index_path = apk_archive(index_path, workspace / f"{filename}.tar.gz")
        job = {"file": str(index_path.relative_to(workspace)), "solv": filename, "count": len(selected)}
        if "filelists" in repo:
            file_paths = None if full else {
                dep for pos in selected for dep in catalog[pos].requires if dep.startswith("/")
            } | set(spec.get("files", {}))
            filelist = unpack(*downloads[repo["filelists"]["file"]], dist, workspace)
            trimmed = workspace / f"{filename}.filelists.xml"
            rpm_filelists(filelist, trimmed, ids, file_paths)
            job["filelists"] = trimmed.name
        inputs.append(job)

    graph_repos = repositories
    if packages and dist in {"arch", "apk"}:
        combined = combine_catalog(workspace, name, dist, text_indexes)
        inputs.append(combined)
        counts[combined["solv"]] = sum(counts.values())
        combined["count"] = counts[combined["solv"]]
        graph_repos = [{"name": "catalog", "solv": combined["solv"]}]
    oracle(workspace, "prepare_index", {"dist": dist, "inputs": inputs})
    if packages:
        graph = {
            "dist": dist, "arch": spec["arch"], "repositories": graph_repos,
            "prjconf": config_file, "packages": packages,
        }
        write_json(workspace / f"{name}.graph.json", graph)
    size = sum(counts[repo["solv"]] for repo in repositories)
    print(f"{name}: {size} binary records, {len(packages)} source records", flush=True)
    return cases, counts, len(packages)


def snapshot(specs, workspace):
    lock = json.loads((CORPUS / "snapshots.json").read_text())
    cases = []
    for spec in specs:
        name = spec["name"]
        for solv, info in lock[name]["repositories"].items():
            target = workspace / solv
            with tempfile.TemporaryFile() as compressed:
                with (CORPUS / f"{solv}.b64").open("rb") as encoded:
                    base64.decode(encoded, compressed)
                compressed.seek(0)
                with gzip.GzipFile(fileobj=compressed) as binary, target.open("wb") as out:
                    shutil.copyfileobj(binary, out)
            if sha256(target) != info["sha256"]:
                raise ValueError(f"{solv}: snapshot SHA256 mismatch")
        if lock[name]["sources"]:
            for suffix in ("graph.json", "prjconf"):
                path = f"{name}.{suffix}"
                shutil.copyfile(CORPUS / path, workspace / path)
        cases.extend(case_specs(spec))
    case_file = CORPUS / "real-cases.json"
    if json.loads(case_file.read_text()) != cases:
        raise ValueError("real-cases.json differs from manifest; rerun real.py trim")
    shutil.copyfile(case_file, workspace / case_file.name)


def save_curated(workspace, name, counts, sources_count):
    lock = {"sources": sources_count, "repositories": {}}
    for filename, count in counts.items():
        path = workspace / filename
        lock["repositories"][filename] = {
            "sha256": sha256(path), "bytes": path.stat().st_size, "binaries": count,
        }
        encode_snapshot(path, CORPUS / f"{filename}.b64")
    if sources_count:
        for suffix in ("graph.json", "prjconf"):
            path = f"{name}.{suffix}"
            shutil.copyfile(workspace / path, CORPUS / path)
    return lock


def encode_snapshot(path, target):
    with tempfile.TemporaryFile() as compressed:
        with path.open("rb") as binary, gzip.GzipFile(
            filename="", fileobj=compressed, mode="wb", mtime=0, compresslevel=6
        ) as stream:
            shutil.copyfileobj(binary, stream)
        compressed.seek(0)
        with target.open("wb") as encoded:
            base64.encode(compressed, encoded)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["fetch", "trim", "full", "snapshot"])
    parser.add_argument("workdir", type=Path)
    args = parser.parse_args()
    workspace = args.workdir.resolve()
    workspace.mkdir(parents=True, exist_ok=True)
    specs = tomllib.loads((CORPUS / "manifest.toml").read_text())["distribution"]
    if args.command == "snapshot":
        snapshot(specs, workspace)
        return
    full = args.command == "full"
    downloads = fetch(specs, workspace, full)
    write_json(workspace / "index-digests.json", {name: digest for name, (_, digest) in downloads.items()})
    if args.command == "fetch":
        return
    cases = []
    lock = {}
    with ProcessPoolExecutor(max_workers=len(specs)) as workers:
        jobs = [workers.submit(prepare, spec, downloads, workspace, full) for spec in specs]
        for spec, job in zip(specs, jobs):
            new_cases, counts, sources_count = job.result()
            cases.extend(new_cases)
            if not full:
                name = spec["name"]
                lock[name] = save_curated(workspace, name, counts, sources_count)
    if not full:
        write_json(CORPUS / "snapshots.json", lock)
        write_json(CORPUS / "real-cases.json", cases)
    write_json(workspace / ("full-cases.json" if full else "real-cases.json"), cases)


if __name__ == "__main__":
    main()
