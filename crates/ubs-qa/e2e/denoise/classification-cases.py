#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0

import argparse
import filecmp
import json
from pathlib import Path
import platform
import shutil
import struct
import subprocess


MATERIALIZE = Path(__file__).with_name("materialize.sh")
FORMATS = ("rpm", "deb", "arch", "apk")
MAGIC_WIDTH = {"rpm": 96, "deb": 8, "arch": 6, "apk": 3}


def native(*args):
    subprocess.run(["bash", str(MATERIALIZE), *map(str, args)], check=True)


def only_file(path):
    files = list(path.iterdir())
    if len(files) != 1 or not files[0].is_file():
        raise RuntimeError(f"{path}: expected exactly one native binary package")
    return files[0]


def gzip_mtime(source, target):
    shutil.copyfile(source, target)
    with target.open("r+b") as stream:
        header = stream.read(10)
        if len(header) != 10 or header[:3] != b"\x1f\x8b\x08" or header[3] & 0xE2:
            raise RuntimeError(f"{source}: expected gzip without a header checksum")
        old = struct.unpack_from("<I", header, 4)[0]
        stream.seek(4)
        stream.write(struct.pack("<I", (old + 1) & 0xFFFFFFFF))


def malformed(format_name, source, target):
    shutil.copyfile(source, target)
    with target.open("r+b") as stream:
        if format_name in ("rpm", "deb"):
            stream.write(b"\0")  # Invalid RPM lead or Debian ar magic.
        else:
            stream.write(b"\x1f\x8b\x08\xe0")  # Gzip with reserved flags set.


def generate(root):
    cases = []
    target_arch = platform.machine()

    def add(format_name, label, left, right, class_name, reason, *, stage="build", **limits):
        case = {
            "id": f"{format_name}-{label}",
            "format": format_name,
            "profile": f"native-probe-{format_name}-v1",
            "arch": target_arch,
            "stage": stage,
            "left": str(left.relative_to(root)),
            "right": str(right.relative_to(root)),
            "class": class_name,
            "reason": reason,
        }
        if limits:
            case["limits"] = limits
        cases.append(case)

    for format_name in FORMATS:
        area = root / format_name
        variants = ["base", "mode", "link", "script", "version", "split"]
        if format_name in ("rpm", "deb"):
            variants.append("debug")
        area.mkdir()
        native("build-many", format_name, area, *variants)

        base = area / "base"
        package = only_file(base)
        exact = area / "exact"
        shutil.copytree(base, exact)
        add(format_name, "exact", base, exact, "Exact", "exact")

        for variant, reason in (
            ("mode", "tree_changed"),
            ("link", "tree_changed"),
            ("script", "metadata_changed"),
        ):
            add(format_name, variant, base, area / variant, "Changed", reason)

        # Release filenames contain the version in every native toolchain.
        # Compare under one filename to exercise identity, not set membership.
        version = area / "version-stable-filename"
        version.mkdir()
        shutil.copyfile(only_file(area / "version"), version / package.name)
        add(format_name, "version", base, version, "Changed", "identity_changed")

        split = area / "split"
        added = {path.name for path in split.iterdir()} - {package.name}
        if not added or not (split / package.name).is_file():
            raise RuntimeError(f"{split}: split build must retain the main package and add a subpackage")
        add(format_name, "split-added", base, split, "Changed", "set_changed")
        missing = area / "missing"
        shutil.copytree(split, missing)
        (missing / min(added)).unlink()
        add(format_name, "split-missing", split, missing, "Changed", "set_changed")

        corrupt = area / "malformed"
        corrupt.mkdir()
        malformed(format_name, package, corrupt / package.name)
        corrupt_copy = area / "malformed-copy"
        shutil.copytree(corrupt, corrupt_copy)
        add(format_name, "malformed", corrupt, corrupt_copy, "Unknown", "malformed")

        truncated = area / "truncated"
        truncated.mkdir()
        width = MAGIC_WIDTH[format_name]
        with package.open("rb") as source:
            prefix = source.read(width)
        if len(prefix) != width:
            raise RuntimeError(f"{package}: base package is already truncated")
        (truncated / package.name).write_bytes(prefix[:-1])
        truncated_copy = area / "truncated-copy"
        shutil.copytree(truncated, truncated_copy)
        add(format_name, "truncated", truncated, truncated_copy, "Unknown", "truncated")
        add(format_name, "entry-limit", base, exact, "Unknown", "limit_entries", entries=1)
        add(format_name, "byte-limit", base, exact, "Unknown", "limit_bytes", expanded_bytes=1)

        if "debug" in variants:
            debug = area / "debug"
            debug_names = {path.name for path in debug.iterdir()} - {package.name}
            if not (debug / package.name).is_file() or not any(
                "debug" in name or "dbgsym" in name for name in debug_names
            ):
                raise RuntimeError(f"{debug}: expected the main package and a separate debug package")
            add(format_name, "debug-package", base, debug, "Changed", "set_changed")

        if format_name == "apk":
            # The first gzip wrapper is not bound, even when there is an APK
            # signature. The data member and its datahash stay byte-identical.
            mtime = area / "gzip-mtime"
            mtime.mkdir()
            gzip_mtime(package, mtime / package.name)
            add(format_name, "gzip-mtime", base, mtime, "ContainerOnly", "gzip_mtime")

        if format_name == "arch":
            signed = [area / "signed-left", area / "signed-right"]
            for path in signed:
                path.mkdir()
                native("sign", format_name, base, path)
                if not filecmp.cmp(package, path / package.name, shallow=False):
                    raise RuntimeError(f"{path}: signing changed the package bytes")
            signature_name = package.name + ".sig"
            if filecmp.cmp(*(path / signature_name for path in signed), shallow=False):
                raise RuntimeError(f"{area}: independent signatures must have different bytes")
            add(format_name, "signature", *signed, "Changed", "signature_changed", stage="signed")
            add(format_name, "signature-removed", signed[0], exact, "Changed", "set_changed", stage="signed")

    (root / "cases.json").write_text(json.dumps({"case": cases}, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description="Build native denoise fixtures and write cases.json.")
    parser.add_argument("output", type=Path, help="fresh or empty case directory")
    root = parser.parse_args().output.resolve()
    root.mkdir(parents=True, exist_ok=True)
    if any(root.iterdir()):
        parser.error(f"{root} is not empty")
    generate(root)
