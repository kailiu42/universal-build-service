"""Verify pinned cassettes or collect the rolling manifest datasets."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from functools import partial
import hashlib
from itertools import islice
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
from tempfile import NamedTemporaryFile, TemporaryDirectory
from threading import Lock
import time
from urllib.parse import quote, urlencode
import xml.etree.ElementTree as ET


ROOT = Path(__file__).resolve().parent
ORACLE = ROOT.parents[2] / "oracle"
OBS_API = "https://api.opensuse.org/public/source"
OBS_COMMIT = "d0db5019b21101973cd2024a11ad0dc3c11525c8"
OBS_BUILD_TAG = "20261204"
OBS_BUILD_COMMIT = "a1d70618b41ab5bc2f31985ae20d9af106060745"
ORACLE_IMAGE = f"ubs-source-corpus-oracle:{OBS_COMMIT}"
EULER_BRANCH = "openEuler-24.03-LTS"
EULER_RELEASE = (
    "https://raw.githubusercontent.com/openeuler-mirror/release-management/"
    f"35a880edd992c1ddd9a6ffe8ef3f537867259551/{EULER_BRANCH}"
)
EULER_COUNT = 300
EULER_MAX_BYTES = 20 * 1024 * 1024
WORKERS = 4
FETCH_LOCK = Lock()
next_request = 0.0
GIT_ENV = {
    **os.environ,
    "GIT_TERMINAL_PROMPT": "0",
    "GIT_ALLOW_PROTOCOL": "https",
    "GIT_LFS_SKIP_SMUDGE": "1",
}


class OutsideWatch(Exception):
    """The actual package tree is outside the rolling cohort's size or shape."""


def run(args, *, timeout=90, env=None):
    result = subprocess.run(args, env=env, stdout=subprocess.PIPE,
                            stderr=subprocess.PIPE, timeout=timeout, check=False)
    if result.returncode:
        message = result.stderr.decode(errors="replace").strip()
        raise ValueError(f"{args[0]} exited {result.returncode}: {message}")
    return result.stdout


def pace():
    global next_request
    # Bound request starts across workers as well as the concurrent connections.
    with FETCH_LOCK:
        time.sleep(max(0, next_request - time.monotonic()))
        next_request = time.monotonic() + 0.25


def get(url):
    if not url.startswith("https://"):
        raise ValueError(f"expected HTTPS source URL: {url}")
    pace()
    try:
        # A seekable response file lets curl discard partial bytes before retries.
        with NamedTemporaryFile() as response:
            run([
                "curl", "--fail", "--silent", "--show-error", "--location",
                "--proto", "=https", "--proto-redir", "=https",
                "--connect-timeout", "10", "--max-time", "30", "--retry", "2",
                "--retry-max-time", "60", "--max-filesize", "67108864",
                "--user-agent", "UBS source-corpus verifier",
                "--output", response.name, "--", url,
            ], timeout=95)
            return response.read()
    except (ValueError, subprocess.TimeoutExpired) as error:
        raise ValueError(f"{url}: {error}") from error


def segment(name):
    if not isinstance(name, str) or not name or name in {".", ".."} or "/" in name:
        raise ValueError(f"invalid path segment: {name!r}")
    return name


def directory(data):
    bad_names = [
        name.hex()
        for name in re.findall(rb'<entry\s+[^>]*?\bname="([^"]*)"', data)
        if not utf8(name)
    ]
    if bad_names:
        raise ValueError(f"non-UTF-8 entry names (hex): {', '.join(bad_names)}")
    root = ET.fromstring(data)
    if root.tag != "directory":
        raise ValueError(f"expected directory XML, got {root.tag!r}")
    return root


def utf8(data):
    try:
        data.decode("utf-8")
    except UnicodeDecodeError:
        return False
    return True


def checked_hash(label, actual, expected):
    digest = hashlib.sha256(actual).hexdigest()
    if digest != expected:
        raise ValueError(f"{label}: SHA256 {digest} != {expected}")


def pinned_obs_rev(value):
    rev = str(value)
    if not re.fullmatch(r"[0-9]+|[a-f0-9]{32}", rev):
        raise ValueError(f"not a pinned OBS revision: {rev!r}")
    return rev


def obs_url(base, rev, key, *, link_rev=None):
    params = {"rev": rev}
    if link_rev is not None:
        params["linkrev"] = link_rev
    if key == "expanded.xml":
        params["expand"] = "1"
    elif key == "history.xml":
        base = f"{base}/_history"
    elif key != "upstream.xml":
        parent, separator, filename = key.partition("/")
        if not separator or parent not in {"files", "metadata"}:
            raise ValueError(f"unknown openSUSE SHA256 key: {key}")
        if parent == "metadata" and filename.startswith("expanded/"):
            filename = filename.removeprefix("expanded/")
        base = f"{base}/{quote(segment(filename), safe='')}"
    return f"{base}?{urlencode(params)}"


def git(path, *args, **kwargs):
    return run(["git", "-C", str(path), *args], env=GIT_ENV, **kwargs)


def fetch_revision(path, source, rev, *, blob_limit=None):
    git(path, "init", "--quiet")
    filters = [] if blob_limit is None else [f"--filter=blob:limit={blob_limit}"]
    pace()
    git(path, "-c", "protocol.version=2", "-c", "http.lowSpeedLimit=1024",
        "-c", "http.lowSpeedTime=30", "fetch", "--quiet", "--depth=1", "--no-tags",
        *filters, "--", source, rev, timeout=180)
    return git(path, "rev-parse", "FETCH_HEAD^{commit}").decode().strip()


def stage_tree(repo, rev, stage, *, watched=False):
    if watched:
        objects = git(repo, "rev-list", "--objects", "--missing=print", rev)
        if any(line.startswith(b"?") for line in objects.splitlines()):
            raise OutsideWatch("Git tree contains blobs larger than the transfer limit")
    fields = git(repo, "ls-tree", "-z", "-l", rev).split(b"\0")[:-1]
    entries = []
    for field in fields:
        attrs, name = field.split(b"\t", 1)
        mode, kind, oid, size = attrs.split()
        if kind != b"blob" or mode not in {b"100644", b"100755"}:
            raise OutsideWatch(f"non-flat or non-regular Git entry {os.fsdecode(name)!r}")
        entries.append((oid, int(size), segment(os.fsdecode(name))))
    if watched and (not entries or sum(size for _, size, _ in entries) > EULER_MAX_BYTES):
        raise OutsideWatch("empty or oversized Git tree")

    # Use blob bytes, not a checkout/archive (attributes can rewrite or omit files).
    stage.mkdir(mode=0o755)
    with subprocess.Popen(["git", "-C", str(repo), "cat-file", "--batch"],
                          env=GIT_ENV, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as blobs:
        for oid, size, name in entries:
            blobs.stdin.write(oid + b"\n")
            blobs.stdin.flush()
            if blobs.stdout.readline().split() != [oid, b"blob", str(size).encode()]:
                raise ValueError(f"Git did not return blob {oid.decode()} for {name!r}")
            with (stage / name).open("wb") as blob:
                remaining = size
                while remaining:
                    chunk = blobs.stdout.read(min(remaining, 1024 * 1024))
                    if not chunk:
                        raise ValueError(f"truncated Git blob for {name!r}")
                    blob.write(chunk)
                    remaining -= len(chunk)
            if blobs.stdout.read(1) != b"\n":
                raise ValueError(f"invalid Git blob delimiter for {name!r}")
        blobs.stdin.close()
        if blobs.wait() != 0:
            raise ValueError("Git blob reader failed")


def build_oracle():
    subprocess.run(
        ["docker", "build", "-f", str(ORACLE / "Containerfile"),
         "--build-arg", f"OBS_COMMIT={OBS_COMMIT}",
         "--build-arg", f"OBS_BUILD_TAG={OBS_BUILD_TAG}",
         "--build-arg", f"OBS_BUILD_COMMIT={OBS_BUILD_COMMIT}",
         "-t", ORACLE_IMAGE, str(ORACLE)],
        check=True, timeout=900,
    )


def oracle(stage, package, script):
    return run([
        "docker", "run", "--rm", "--network", "none", "--entrypoint", "/usr/bin/perl",
        "--mount", f"type=bind,source={stage.resolve()},target=/fixtures,readonly",
        ORACLE_IMAGE, "-I/obs-build", "-I/obs/src/backend", f"/oracle/{script}.pl",
        "/obs/src/backend", "/fixtures", package,
    ])


def commitinfo(stage, package, names, work):
    # The oracle's CASE identifier and physical fixture names are deliberately
    # stricter than packaging filenames; preserve the actual names as map keys.
    fixtures = work / "commitinfo"
    case = fixtures / "rolling"
    case.mkdir(parents=True)
    files = {}
    stage_blob = os.link if stage.stat().st_dev == case.stat().st_dev else shutil.copyfile
    for idx, name in enumerate(sorted(names)):
        suffix = Path(name).suffix
        if not re.fullmatch(r"\.[a-zA-Z0-9._-]+", suffix):
            suffix = ""
        alias = f"blob-{idx}{suffix}"
        stage_blob(stage / name, case / alias)
        files[name] = alias
    (case / "input.json").write_text(json.dumps({
        "package": package,
        "commits": [{"files": files}],
    }), encoding="utf-8")
    return oracle(fixtures, case.name, "commitinfo")


def verify_euler(sample, hashes):
    rev = sample["rev"]
    if not re.fullmatch(r"[a-f0-9]{40}", rev):
        raise ValueError(f"not a pinned Git commit: {rev!r}")
    with TemporaryDirectory(prefix="ubs-source-verify-") as temp:
        work = Path(temp)
        work.chmod(0o755)
        repo = work / "git"
        repo.mkdir()
        actual_rev = fetch_revision(repo, sample["source"], rev)
        if actual_rev != rev:
            raise ValueError(f"Git commit {actual_rev} != {rev}")
        package = segment(sample["id"])
        stage = work / "tree"
        stage_tree(repo, rev, stage)
        checked_hash("upstream.xml", oracle(stage, package, "tree"), hashes["upstream.xml"])
        for key, expected in hashes.items():
            if key in {"upstream.xml", "expect.json"}:
                continue
            parent, separator, name = key.partition("/")
            if not separator or parent not in {"files", "metadata"}:
                raise ValueError(f"unknown openEuler SHA256 key: {key}")
            checked_hash(key, (stage / segment(name)).read_bytes(), expected)
        if "expect.json" in hashes:
            names = [path.name for path in stage.iterdir()]
            checked_hash("expect.json", commitinfo(stage, package, names, work), hashes["expect.json"])


def verify_obs(sample, case, hashes):
    rev = pinned_obs_rev(sample["rev"])
    expanded_rev = pinned_obs_rev(sample.get("expanded_rev", rev))
    link_rev = sample.get("link_rev")
    if link_rev is not None:
        link_rev = pinned_obs_rev(link_rev)
    elif "linkrev=base" in sample["covers"]:
        link_rev = "base"
    for key, expected in hashes.items():
        if key == "expect.json":
            package = directory((case / "upstream.xml").read_bytes()).get("name")
            stage = case / "files"
            with TemporaryDirectory(prefix="ubs-source-commitinfo-") as temp:
                work = Path(temp)
                work.chmod(0o755)
                actual = commitinfo(stage, package, (path.name for path in stage.iterdir()), work)
            # Formatting is not part of the recorded commitinfo semantics.
            if json.loads(actual) != json.loads((case / key).read_bytes()):
                raise ValueError("pinned Perl commitinfo differs")
            continue
        expanded = key == "expanded.xml" or key.startswith("metadata/expanded/")
        url = obs_url(sample["source"], expanded_rev if expanded else rev, key, link_rev=link_rev)
        checked_hash(key, get(url), expected)


def verify_sample(distro, sample):
    case = ROOT / distro / segment(sample["id"])
    try:
        hashes = sample["sha256"]
        if "upstream.xml" not in hashes:
            raise ValueError("SHA256 map lacks upstream.xml")
        for key, expected in hashes.items():
            parts = [segment(part) for part in key.split("/")]
            checked_hash(key, case.joinpath(*parts).read_bytes(), expected)
        if distro == "opensuse":
            verify_obs(sample, case, hashes)
        else:
            verify_euler(sample, hashes)
    except (OSError, ValueError, OutsideWatch, ET.ParseError, subprocess.SubprocessError) as error:
        return f"{distro}/{case.name}: {error}"
    return None


def verify():
    build_oracle()
    failed = False
    for distro in ("opensuse", "openeuler"):
        index = json.loads((ROOT / distro / "index.json").read_bytes())
        if not isinstance(index, list) or not index:
            raise ValueError(f"{distro}: expected a nonempty index array")
        with ThreadPoolExecutor(max_workers=WORKERS) as pool:
            for error in pool.map(partial(verify_sample, distro), index):
                if error is not None:
                    print(error, file=sys.stderr)
                    failed = True
        print(f"{distro}: checked {len(index)} pinned samples")
    return failed


def output_dir(path):
    path.mkdir(parents=True, exist_ok=True)
    if any(path.iterdir()):
        raise ValueError(f"{path}: rolling output directory must be empty")


def obs_package(out, base, package):
    url = f"{base}/{quote(package, safe='')}"
    data = get(url)
    package_dir = out / package
    package_dir.mkdir()
    (package_dir / "upstream.xml").write_bytes(data)
    root = directory(data)
    if (root.find("linkinfo") is not None or root.get("tpackage") is not None
            or root.find("entry[@name='_link']") is not None):
        rev = root.get("rev") or root.get("srcmd5")
        if not rev:
            raise ValueError("unexpanded link manifest has no revision to expand")
        expanded = get(obs_url(url, rev, "expanded.xml"))
        (package_dir / "expanded.xml").write_bytes(expanded)
        directory(expanded)


def collect(work, package):
    try:
        return package, work(package), None
    except (OSError, ValueError, KeyError, TypeError, ET.ParseError,
            subprocess.SubprocessError) as error:
        return package, "failed", str(error)
    except OutsideWatch as error:
        return package, "excluded", str(error)


def report(out, results):
    captured = sum(status == "captured" for _, status, _ in results)
    report_path = out / "capture.json"
    report_path.write_text(json.dumps({
        "captured": captured,
        "packages": [{"package": name, "status": status, "detail": detail}
                     for name, status, detail in results],
    }, indent=2) + "\n", encoding="utf-8")
    for name, status, detail in results:
        if status == "failed":
            print(f"{name}: {detail}", file=sys.stderr)
    print(f"{out}: captured {captured}/{len(results)} manifests; see {report_path}")
    return captured


def full_obs(project, out):
    output_dir(out)
    base = f"{OBS_API}/{quote(segment(project), safe='')}"
    try:
        packages = [segment(entry.get("name")) for entry in directory(get(base)).findall("entry")]
        if not packages or len(packages) != len(set(packages)):
            raise ValueError("project listing has no packages or duplicate names")
    except (OSError, ValueError, ET.ParseError, subprocess.SubprocessError) as error:
        report(out, [(project, "failed", str(error))])
        return True

    def capture(package):
        obs_package(out, base, package)
        return "captured"

    with ThreadPoolExecutor(max_workers=WORKERS) as pool:
        results = list(pool.map(partial(collect, capture), packages))
    return report(out, results) != len(packages)


def release_names(bucket):
    data = get(f"{EULER_RELEASE}/{bucket}/pckg-mgmt.yaml").decode("utf-8")
    # The pinned release lists store one conventional package identifier per YAML
    # row. This intentionally accepts just that field from this fixed upstream file.
    names = set(re.findall(r"^- name: ([A-Za-z0-9_.+-]+)$", data, flags=re.MULTILINE))
    if not names:
        raise ValueError(f"no packages in openEuler release-management {bucket} list")
    return names


def euler_package(out, package):
    with TemporaryDirectory(prefix="ubs-source-rolling-") as temp:
        work = Path(temp)
        work.chmod(0o755)
        repo = work / "git"
        repo.mkdir()
        source = f"https://gitee.com/src-openeuler/{quote(package, safe='')}.git"
        # Anonymous REST quotas cannot support this sweep. Use a shallow Git
        # fetch with Gitee's blob-size filter to avoid transferring large trees.
        rev = fetch_revision(repo, source, f"refs/heads/{EULER_BRANCH}",
                             blob_limit=EULER_MAX_BYTES)
        stage = work / "tree"
        stage_tree(repo, rev, stage, watched=True)
        names = [entry.name for entry in stage.iterdir()]
        if not any(name.endswith(".spec") for name in names):
            raise OutsideWatch("no RPM spec")
        if any(name.endswith((".dsc", ".kiwi", ".productcompose"))
               or name in {"debian.control", "simpleimage"} or name.startswith("Dockerfile")
               for name in names):
            raise OutsideWatch("non-RPM fallback recipe outside the RPM watch")
        recipe_names = [name for name in names if name.endswith(".spec")
                        or name in {"_service", "_link", "_multibuild"}]
        xml = oracle(stage, package, "tree")
        directory(xml)
        expected = commitinfo(stage, package, recipe_names, work)
        metadata = out / package / "metadata"
        metadata.mkdir(parents=True)
        for name in recipe_names:
            shutil.copyfile(stage / name, metadata / name)
        package_dir = out / package
        (package_dir / "upstream.xml").write_bytes(xml)
        (package_dir / "revision.txt").write_text(rev + "\n", encoding="ascii")
        (package_dir / "expect.json").write_bytes(expected)
    return "captured"


def full_euler(out):
    output_dir(out)
    try:
        names = release_names("baseos") - release_names("delete")
        build_oracle()
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        report(out, [(EULER_BRANCH, "failed", str(error))])
        return True
    # Stable sampling avoids bias toward the alphabetically first package names.
    ranked = sorted(names, key=lambda name: hashlib.sha256(name.encode()).digest())
    packages = islice(ranked, 2 * EULER_COUNT)
    results = []
    captured = 0
    with ThreadPoolExecutor(max_workers=WORKERS) as pool:
        while captured < EULER_COUNT:
            batch = list(islice(packages, WORKERS))
            if not batch:
                break
            rows = list(pool.map(partial(collect, partial(euler_package, out)), batch))
            captured += sum(status == "captured" for _, status, _ in rows)
            results.extend(rows)
    captured = report(out, results)
    if captured < EULER_COUNT:
        print(f"{out}: expected at least {EULER_COUNT} successful captures", file=sys.stderr)
        return True
    return False


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_mutually_exclusive_group(required=True)
    modes.add_argument("--verify", action="store_true", help="replay the pinned fixture indices")
    modes.add_argument("--full", nargs=2, metavar=("OBS_PROJECT", "DIR"),
                       help="capture all visible manifests for a public OBS project")
    modes.add_argument("--full-openeuler", type=Path, metavar="DIR",
                       help=f"capture {EULER_COUNT} manifests from the openEuler LTS watch")
    args = parser.parse_args()
    try:
        if args.verify:
            return verify()
        if args.full:
            return full_obs(args.full[0], Path(args.full[1]))
        return full_euler(args.full_openeuler)
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        print(f"source-corpus: {error}", file=sys.stderr)
        return True


if __name__ == "__main__":
    sys.exit(main())
