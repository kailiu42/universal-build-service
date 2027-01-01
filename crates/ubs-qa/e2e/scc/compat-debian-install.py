#!/usr/bin/env python3
"""Run the existing Debian consumer fixture on the archived native binaries."""

import argparse
import json
import os
from pathlib import Path
import re
import subprocess


INSTALL = (
    "grep -qx ID=debian /etc/os-release;"
    " test \"$(dpkg --print-architecture)\" = amd64;"
    " sha256sum /packages/ubs-app/*.deb /packages/ubs-lib/*.deb /packages/ubs-support/*.deb;"
    " exec /bin/sh /fixture/install.sh debian"
)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("image", help="local Debian image reference pinned by @sha256:…")
    args = parser.parse_args()
    if not re.fullmatch(r"[^@\s]+@sha256:[a-f0-9]{64}", args.image):
        parser.error("expected a digest-pinned Debian image")
    if os.uname().machine != "x86_64":
        parser.error("the x86_64 Debian fixture must be installed natively")

    evidence = args.archive.resolve(strict=True) / "compat" / "debian"
    artifacts = (evidence / "artifacts").resolve(strict=True)
    fixture = Path(__file__).resolve().parents[1] / "fixtures" / "pod-worker" / "packages"
    if (evidence / "install.json").exists():
        raise SystemExit("refusing to overwrite prior native install evidence")
    container = subprocess.check_output(
        [
            "podman", "create", "--pull=never", "--platform=linux/amd64", "--network=none",
            "--mount", f"type=bind,src={artifacts},target=/packages,ro",
            "--mount", f"type=bind,src={fixture},target=/fixture,ro",
            "--entrypoint", "/bin/sh", args.image, "-ec", INSTALL,
        ],
        text=True,
        timeout=30,
    ).strip()
    try:
        run = subprocess.run(
            ["podman", "start", "--attach", container], capture_output=True, text=True, timeout=120
        )
        [inspect] = json.loads(
            subprocess.check_output(["podman", "container", "inspect", container], timeout=30)
        )
        with (evidence / "install.json").open("x") as output:
            json.dump(
                {"image": args.image, "inspect": inspect, "stdout": run.stdout, "stderr": run.stderr, "exit": run.returncode},
                output,
                indent=2,
            )
            output.write("\n")
        run.check_returncode()
    finally:
        subprocess.run(["podman", "rm", "--force", container], stdout=subprocess.DEVNULL, check=True, timeout=30)


if __name__ == "__main__":
    main()
