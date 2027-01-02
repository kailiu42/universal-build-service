import argparse
import gzip
import hashlib
import json
import os
from pathlib import Path
import shutil
import stat
import struct
import subprocess
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, quote, unquote, urlsplit
from xml.etree import ElementTree as ET

import yaml


SEED = Path(__file__).resolve().parents[3] / "staging" / "seed"
RECIPE = SEED.parents[1] / "worker" / "kernel-ubs" / "rpm"
OPENAPI = SEED.parents[2] / "webui" / "openapi" / "ui-api-v1.json"
SLFO_NAME = "SUSE:SLFO:1.2"
BACKPORTS_NAME = "openSUSE:Backports:SLE-16.0"
BOOTSTRAP_NAME = "UBS:Bootstrap"
BOOT_PACKAGE = "kernel-ubs"
UPSTREAM_BOOT_PACKAGE = "kernel-obs-build"
LEAP_NAME = "openSUSE:Leap:16.0"
VERIFY_NAME = "openSUSE:Leap:16.0:Verify"
HOME_NAME = "home:admin"
SLFO = f"/source/{SLFO_NAME}"
BACKPORTS = f"/source/{BACKPORTS_NAME}"
BOOTSTRAP = f"/source/{BOOTSTRAP_NAME}"
BOOT_SOURCE = f"{BOOTSTRAP}/{BOOT_PACKAGE}"
LEAP = f"/source/{LEAP_NAME}"
HOME = f"/source/{HOME_NAME}"
PROJECTS = {
    SLFO: (SLFO_NAME, "disable", (), {}),
    BACKPORTS: (BACKPORTS_NAME, "disable", (SLFO_NAME,), {"rebuild": "local"}),
    BOOTSTRAP: (BOOTSTRAP_NAME, "enable", (SLFO_NAME,), {"rebuild": "local"}),
    LEAP: (LEAP_NAME, "enable", (BOOTSTRAP_NAME, BACKPORTS_NAME, SLFO_NAME), {"rebuild": "local"}),
    HOME: (HOME_NAME, None, (LEAP_NAME,), {}),
}
PROJECT_FILES = {
    SLFO: "slfo.xml",
    BACKPORTS: "backports.xml",
    BOOTSTRAP: "bootstrap.xml",
    LEAP: "leap.xml",
    HOME: "home.xml",
}
CONFIG_FILES = {
    SLFO: "slfo.prjconf",
    BACKPORTS: "backports.prjconf",
    BOOTSTRAP: "bootstrap.prjconf",
    LEAP: "prjconf",
}
PROJECT_CONFIGS = {project: (SEED / path).read_bytes() for project, path in CONFIG_FILES.items()}
FINGERPRINT = "0123456789ABCDEF0123456789ABCDEF01234567"
DIGEST = "ab" * 32
MISSING_KEY = {"status": "missing-own-key"}
MISSING_CERT = {"status": "missing-certificate", "fingerprint": FINGERPRINT}
READY = {"status": "ready", "fingerprint": FINGERPRINT, "certificate_sha256": DIGEST}
REPOS = {name: f"/build/{name}/standard/x86_64/_repository" for name in (SLFO_NAME, BACKPORTS_NAME)}
PACKAGES = ("glibc", "kernel", "zlib", "gawk", "hello")
PACKAGE_ROUTES = {BOOT_SOURCE: BOOT_PACKAGE} | {f"{LEAP}/{pkg}": pkg for pkg in PACKAGES}
BOOTSTRAP_POOL = "staging-podman-fixture"
LEAP_POOL = "staging-kvm"
BOOTSTRAP_POLICY = f"/ui-api/v1/projects/{BOOTSTRAP_NAME}/resource-policy"
LEAP_POLICY = f"/ui-api/v1/projects/{LEAP_NAME}/resource-policy"
PROJECT_POLICIES = {
    BOOTSTRAP_POLICY: {"execution_provider": "podman", "worker_pool": BOOTSTRAP_POOL},
    LEAP_POLICY: {"execution_provider": "kvm", "worker_pool": LEAP_POOL},
}
POLICIES = {
    f"/ubs/v1/projects/{project}/packages/{pkg}/build-isolation": (project_route, provider)
    for project, packages, project_route, provider in (
        (BOOTSTRAP_NAME, (BOOT_PACKAGE,), BOOTSTRAP_POLICY, "podman"),
        (LEAP_NAME, PACKAGES, LEAP_POLICY, "kvm"),
    )
    for pkg in packages
}
POLICY_DEFAULTS = {
    "execution_provider": None, "worker_pool": None, "capabilities": [],
    "max_jobs": None, "cap_cpu": None, "cap_memory": None, "cap_disk": None,
}
UNKNOWN_POOL = {"code": "invalid_resource_policy", "detail": "Select an existing worker_pool"}
BOOT_FILES = (f"{BOOT_PACKAGE}.spec", "build-images.sh", "dracut.conf")
BOOT_RESULT = f"/build/{BOOTSTRAP_NAME}/_result"
BOOT_BINARIES = f"/build/{BOOTSTRAP_NAME}/standard/x86_64/{BOOT_PACKAGE}"
BOOT_RPM = f"{BOOT_PACKAGE}-1-0.x86_64.rpm"
BOOT_BUILDINFO = f"/build/{LEAP_NAME}/standard/x86_64/_repository/_buildinfo"
BOOT_DEPENDENCY = {
    "name": BOOT_PACKAGE, "project": BOOTSTRAP_NAME, "repository": "standard",
    "arch": "x86_64", "vminstall": "1",
}
INITIAL_WRITES = [
    ("PUT", SLFO + "/_meta"),
    ("PUT", SLFO + "/_config"),
    ("PUT", BACKPORTS + "/_meta"),
    ("PUT", BACKPORTS + "/_config"),
    ("PUT", BOOTSTRAP + "/_meta"),
    ("PUT", BOOTSTRAP + "/_config"),
    ("PUT", LEAP + "/_meta"),
    ("PUT", LEAP + "/_config"),
    ("PUT", HOME + "/_meta"),
    ("PUT", REPOS[SLFO_NAME] + "/base.cpio"),
    ("PUT", REPOS[BACKPORTS_NAME] + "/base.cpio"),
    ("POST", LEAP),
    ("POST", HOME),
]
PACKAGE_WRITES = [("PUT", f"{target}/_meta") for target in PACKAGE_ROUTES]
BOOT_WRITES = [("PUT", f"{BOOT_SOURCE}/{name}") for name in BOOT_FILES] + [("POST", BOOT_SOURCE)]
TOKEN_ENDPOINT = "/protocol/openid-connect/token"
STAGING_ISSUER = "http://keycloak-ubs-staging.ubs-staging.svc:8080/realms/ubs-staging"
CLIENT_SECRET = "fixture-client-secret+a&b=c"
STAGING_API = "http://ubs-api.ubs-staging.svc:8080"
TOKEN_PREFIX = "fixture.oidc.access-token"
CREDENTIALS = (CLIENT_SECRET, quote(CLIENT_SECRET, safe=""), TOKEN_PREFIX)
PROXY_ENV = ("http_proxy", "https_proxy", "no_proxy", "all_proxy")
PROXIED_UPSTREAM = "http://seed-upstream.invalid"
OBS_ORIGIN = "https://api.opensuse.org"
# Equal aliases across owners intentionally have different contents.
RPM_ROWS = (
    (SLFO_NAME, "gcc"),
    (SLFO_NAME, "libgcc"),
    (BACKPORTS_NAME, "gcc"),
    (BACKPORTS_NAME, "libgcc-compat"),
)


def rpm_route(owner, name):
    return f"/obs/public{REPOS[owner]}/{name}.rpm"


RPM_ROUTES = [rpm_route(*row) for row in RPM_ROWS]
IMAGE = None


def cpio(files):
    archive = bytearray()
    for index, (name, body) in enumerate([*files.items(), ("TRAILER!!!", b"")], 1):
        name = name.encode() + b"\0"
        fields = (index, stat.S_IFREG | 0o644, 0, 0, 1, 0, len(body), 0, 0, 0, 0, len(name), 0)
        archive.extend(b"070701" + "".join(f"{n:08x}" for n in fields).encode())
        archive.extend(name)
        archive.extend(b"\0" * (-len(archive) % 4))
        archive.extend(body)
        archive.extend(b"\0" * (-len(archive) % 4))
    return bytes(archive)


def read_cpio(archive):
    files = {}
    offset = 0
    while True:
        assert archive[offset:offset + 6] == b"070701", "invalid newc archive"
        size = int(archive[offset + 54:offset + 62], 16)
        name_len = int(archive[offset + 94:offset + 102], 16)
        start = offset + 110
        name = archive[start:start + name_len - 1].decode()
        assert archive[start + name_len - 1] == 0
        if name == "TRAILER!!!":
            return files
        assert name not in files
        start = (start + name_len + 3) & ~3
        files[name] = archive[start:start + size]
        offset = (start + size + 3) & ~3


def rpm(files):
    # An RPM lead, padded signature header and unpadded main header. Two
    # nontrivial index/data lengths ensure the reader uses both header sizes.
    def header(data):
        index = struct.pack(">IIII", 1000, 6, 0, 1)
        return b"\x8e\xad\xe8\x01\0\0\0\0" + struct.pack(">II", 1, len(data)) + index + data

    lead = b"\xed\xab\xee\xdb\x03\x00" + bytes(90)
    signature = header(b"signed\0")
    return lead + signature + bytes(-len(signature) % 8) + header(b"fixture\0") + gzip.compress(cpio(files), mtime=0)


def stored_policy(fields):
    policy = POLICY_DEFAULTS | fields
    policy["capabilities"] = sorted(set(policy["capabilities"]))
    return policy


def policy_document(policy, effective_override=None):
    effective = dict(POLICY_DEFAULTS if policy is None else policy)
    if effective["execution_provider"] is None:
        effective["execution_provider"] = "auto"
    effective.update(effective_override or {})
    return {
        "policy": policy,
        "project_policy": None,
        "effective": effective,
        "updated_by": None if policy is None else "admin",
        "updated_at": None if policy is None else "2026-01-01T00:00:00Z",
        "permissions": {
            "edit": True, "admin_fields": True,
            "allowed_execution_providers": [None, "auto", "kvm", "podman", "k8s-userns", "k8s-kata"],
        },
    }


class State:
    def __init__(self):
        self.objects = {}
        self.configs = {}  # b"" is a deliberate, versioned deletion.
        self.repos = {}
        self.repo_probes = []
        self.keys = {}
        self.missing_key_probes = set()
        self.fallback_owner = None
        self.fallback_key = None
        self.leap_owner = LEAP_NAME
        self.leap_fingerprint = FINGERPRINT
        self.drop_create_response = False
        self.leap_create_attempts = 0
        self.keyinfo_reads = 0
        self.committed = {}
        self.staged = {}
        self.writes = []
        self.package_provider_overrides = {}
        self.project_policies = {route: stored_policy(policy) for route, policy in PROJECT_POLICIES.items()}
        self.policy_etags = {route: f'"opaque:{i}=+_"' for i, route in enumerate(PROJECT_POLICIES)}
        self.effective_policies = {}
        self.pool_delays = {}
        self.pool_problem = UNKNOWN_POOL
        self.pool_status = 400
        self.policy_response_overrides = {}
        self.policy_changes_after_put = {}
        self.conflicting_policy = None
        self.boot_result = ("published", "succeeded")
        self.boot_results = []
        self.boot_binaries = {BOOT_RPM: 42}
        self.boot_dependencies = [BOOT_DEPENDENCY]
        self.boot_solver_error = None
        self.begin_run()
        self.downloads = []
        self.tokens = 0
        self.last_download_token = 0
        self.upstream = {}
        self.expected_rpms = {}
        self.expected_sources = {}
        self.fail = {}
        self.errors = []
        self.missing_blobs_for = None
        self.drop_commit_response_for = None
        self.invalid_token = False

    def begin_run(self):
        self.gate_probes = []
        self.policies_verified = set()
        self.policy_calls = []
        self.boot_resolved = False

    def fixtures(self, root):
        def lock_source(name, path, data, spec):
            self.upstream["/cdn/" + path] = data
            return f"{name} {path} {hashlib.sha256(data).hexdigest()} {spec}"

        base_rows = []
        for owner, name in RPM_ROWS:
            route = rpm_route(owner, name)
            binary = rpm({"binary": f"{owner}/{name}".encode()})
            self.upstream[route] = binary
            self.expected_rpms.setdefault(owner, {})[f"{name}.rpm"] = binary
            base_rows.append(f"{owner} {name} {route.removeprefix('/obs/')} {hashlib.sha256(binary).hexdigest()}")
        source_rows = []
        for pkg in PACKAGES:
            spec = f"{pkg}.spec" if pkg != "kernel" else "kernel-default.spec"
            recipe = f"Name: {pkg}\nVersion: 1\n".encode()
            files = {spec: recipe, "patch & fix+.patch": b"patch\n"}
            self.expected_sources[pkg] = files
            if pkg == "kernel":
                source_rows.append(lock_source(
                    pkg, "src/kernel-source.src.rpm",
                    rpm({"kernel-source.spec": b"wrong recipe\n", "patch & fix+.patch": b"patch\n"}), "-"
                ))
                data = rpm({spec: recipe})
                filename = "kernel-default.nosrc.rpm"
            else:
                data = rpm(files)
                filename = f"{pkg}.src.rpm"
            source_rows.append(lock_source(pkg, f"src/{filename}", data, spec))

        for name, rows in (("base.lock", base_rows), ("sources.lock", source_rows)):
            (root / name).write_text("# pinned fixtures\n\n" + "\n".join(rows) + "\n")
        for name in ("seed.sh", "pesign-preflight.sh", *PROJECT_FILES.values(), *CONFIG_FILES.values()):
            shutil.copyfile(SEED / name, root / name)
        recipe = root / "recipe"
        recipe.mkdir(exist_ok=True)
        self.expected_sources[BOOT_PACKAGE] = {name: (RECIPE / name).read_bytes() for name in BOOT_FILES}
        for name, data in self.expected_sources[BOOT_PACKAGE].items():
            (recipe / name).write_bytes(data)
        (recipe / "extra-source").write_bytes(b"not referenced by this spec")
        (root / "client-secret").write_text(CLIENT_SECRET + "\n")
        (root / "client-secret").chmod(0o600)
        # Following redirects or enabling curl diagnostics via a user's
        # curlrc would defeat the script's transfer and credential contract.
        (root / ".curlrc").write_text("location\nverbose\n")

    def reply(self, method, path, headers, body):
        url = urlsplit(path)
        route = unquote(url.path)
        query = parse_qs(url.query)
        auth = headers.get("Authorization")
        artifact = route.startswith(("/cdn/", "/obs/"))
        if route == TOKEN_ENDPOINT or artifact:
            assert auth is None, "bearer token outside API"
        else:
            assert self.tokens and auth == f"Bearer {TOKEN_PREFIX}.{self.tokens}", "stale or missing bearer"

        if route == TOKEN_ENDPOINT:
            assert method == "POST"
            assert parse_qs(body.decode()) == {
                "grant_type": ["client_credentials"],
                "client_id": ["ubs-staging-seed"],
                "client_secret": [CLIENT_SECRET],
            }
        if artifact:
            assert method == "GET" and not body, "non-GET or request body sent to artifact origin"
            if route.startswith("/cdn/"):
                assert self.boot_resolved, "Leap source download before bootstrap resolution"
            self.downloads.append(route)
            self.last_download_token = self.tokens
        if method == "POST" and route == LEAP:
            self.leap_create_attempts += 1
        if route in PROJECT_POLICIES:
            return self.project_policy(method, route, query, headers, body)
        if code := self.fail.pop((method, route), None):
            # Error response bodies must not be echoed, even if they contain credentials.
            return code, f"{CLIENT_SECRET} {TOKEN_PREFIX}".encode()

        if route == TOKEN_ENDPOINT:
            self.tokens += 1
            token = "invalid\nheader" if self.invalid_token else f"{TOKEN_PREFIX}.{self.tokens}"
            return 200, json.dumps({"token_type": "Bearer", "access_token": token, "expires_in": 300}).encode()
        if artifact:
            return 200, self.upstream[route]
        if method == "GET":
            return self.read(route, query)
        if method == "POST" and route == BOOT_BUILDINFO:
            return self.read_buildinfo(query, body)
        self.writes.append((method, route))
        return self.write(method, route, query, body)

    def project_policy(self, method, route, query, headers, body):
        project = route.split("/")[4]
        assert not query and f"/source/{project}/_meta" in self.objects
        etag = self.policy_etags[route]
        policy = self.project_policies[route]
        if method == "GET":
            assert not body and "If-Match" not in headers
            self.policy_calls.append((method, route, etag))
            if route in self.policy_response_overrides:
                document = self.policy_response_overrides[route]
            else:
                document = policy_document(policy, self.effective_policies.get(route))
            return 200, json.dumps(document).encode(), {"eTaG": f"\t{etag} "}
        assert method == "PUT" and headers.get("Content-Type") == "application/json"
        submitted = json.loads(body)
        token = headers.get("If-Match")
        self.policy_calls.append((method, route, token))
        if token != etag:
            return 412, b"policy changed"
        assert submitted == ((policy or {}) | PROJECT_POLICIES[route]), "PUT lost stored policy fields"
        if code := self.fail.pop((method, route), None):
            return code, b"not a retryable pool error"
        pool = submitted["worker_pool"]
        if self.pool_delays.get(pool, 0) > 0:
            self.pool_delays[pool] -= 1
            if self.conflicting_policy == route:
                self.project_policies[route] = stored_policy({"max_jobs": 7})
                self.policy_etags[route] = '"changed-by-admin"'
            return self.pool_status, json.dumps(self.pool_problem).encode()
        accepted = stored_policy(submitted)
        self.project_policies[route] = accepted
        if route in self.policy_changes_after_put:
            self.project_policies[route] = stored_policy(accepted | self.policy_changes_after_put[route])
        new_etag = self.policy_etags[route] = etag.removesuffix('"') + '-changed"'
        self.writes.append((method, route))
        # Report the accepted write separately from any subsequent read-back changes.
        return 200, json.dumps(policy_document(accepted)).encode(), {"eTaG": f"\t{new_etag} "}

    def read(self, route, query):
        if route in POLICIES:
            assert not query and all(f"{target}/_meta" in self.objects for target in PACKAGE_ROUTES)
            for project_route in PROJECT_POLICIES:
                calls = [method for method, policy_route, _ in self.policy_calls if policy_route == project_route]
                assert calls and calls[-1] == "GET", "execution provider check before policy verification"
            self.gate_probes.append(route)
            project_route, expected = POLICIES[route]
            project_policy = self.project_policies[project_route] or {}
            provider = self.package_provider_overrides.get(route, project_policy.get("execution_provider") or "auto")
            if provider == expected:
                self.policies_verified.add(route)
            return 200, json.dumps({} if provider is None else {"execution_provider": provider}).encode()
        if route == BOOT_RESULT:
            assert self.policies_verified == POLICIES.keys()
            assert BOOT_PACKAGE in self.committed
            assert query == {"repository": ["standard"], "arch": ["x86_64"], "package": [BOOT_PACKAGE]}
            self.gate_probes.append(route)
            repo, package, *details = self.boot_results.pop(0) if self.boot_results else self.boot_result
            root = ET.Element("resultlist", {"state": "fixture"})
            result = ET.SubElement(root, "result", project=BOOTSTRAP_NAME, repository="standard",
                                   arch="x86_64", code=repo)
            entry = ET.SubElement(result, "status", package=BOOT_PACKAGE, code=package)
            for detail in details:
                ET.SubElement(entry, "details").text = detail
            return 200, ET.tostring(root)
        if route == BOOT_BINARIES:
            assert not query and self.gate_probes[-1:] == [BOOT_RESULT]
            assert self.boot_result == ("published", "succeeded")
            self.gate_probes.append(route)
            root = ET.Element("binarylist")
            for name, size in self.boot_binaries.items():
                ET.SubElement(root, "binary", filename=name, size=str(size), mtime="42")
            return 200, ET.tostring(root)
        if route.endswith("/_meta"):
            target = route.removesuffix("/_meta")
            assert target in PROJECTS or target in PACKAGE_ROUTES
            return (200, self.objects[route]) if route in self.objects else (404, b"")
        if route.endswith("/_history"):
            assert query == {"limit": ["1"]}, query
            target = route.removesuffix("/_history")
            if target.endswith("/_project"):
                project = target.removesuffix("/_project")
                assert project in PROJECT_CONFIGS and project + "/_meta" in self.objects
                configured = project in self.configs
            else:
                assert target + "/_meta" in self.objects
                configured = PACKAGE_ROUTES[target] in self.committed
            rev = '<revision rev="1"><comment>present</comment></revision>' if configured else ""
            return 200, f"<revisionlist>\n{rev}\n</revisionlist>".encode()
        if route in (SLFO + "/_config", BOOTSTRAP + "/_config"):
            assert not query
            return 200, self.configs[route.removesuffix("/_config")]
        if route in REPOS.values():
            owner = route.split("/")[2]
            assert not query and f"/source/{owner}" in self.configs
            self.repo_probes.append(owner)
            root = ET.Element("binarylist")
            for name in self.repos.get(owner, {}):
                ET.SubElement(root, "binary", {"filename": name, "size": "1", "mtime": "42"})
            return 200, ET.tostring(root)
        if route.endswith("/_pubkey"):
            project = route.removesuffix("/_pubkey")
            assert project == HOME and project + "/_meta" in self.objects
            assert not query
            if project in self.keys:
                return 200, self.keys[project]
            self.missing_key_probes.add(project)
            return 404, b""
        if route == LEAP + "/_keyinfo":
            assert LEAP + "/_meta" in self.objects and not query
            self.keyinfo_reads += 1
            own = LEAP in self.keys
            owner = self.leap_owner if own else self.fallback_owner
            fingerprint = self.leap_fingerprint if own else self.fallback_key
            keyinfo = ET.Element("keyinfo", {"project": owner} if owner else {})
            if fingerprint is not None:
                pubkey = ET.SubElement(keyinfo, "pubkey", {"fingerprint": fingerprint.lower()})
                pubkey.text = "public key armor"
            return 200, ET.tostring(keyinfo, short_empty_elements=not fingerprint)
        raise AssertionError(f"unexpected GET {route}")

    def read_buildinfo(self, query, body):
        assert not query and self.gate_probes[-2:] == [BOOT_RESULT, BOOT_BINARIES]
        assert self.boot_binaries.get(BOOT_RPM, 0) > 0, "solver queried without a published boot RPM"
        assert b"Name:" in body and b"%description" in body, "missing buildinfo probe spec"
        self.gate_probes.append(BOOT_BUILDINFO)
        root = ET.Element("buildinfo")
        if self.boot_solver_error:
            ET.SubElement(root, "error").text = self.boot_solver_error
        for dep in self.boot_dependencies:
            ET.SubElement(root, "bdep", dep)
        self.boot_resolved = self.boot_dependencies == [BOOT_DEPENDENCY] and not self.boot_solver_error
        return 200, ET.tostring(root)

    @staticmethod
    def check_project(project, tree):
        name, flag, parents, attributes = PROJECTS[project]
        assert tree.tag == "project" and tree.attrib == {"name": name}
        tags = ["title", "description", "person", "repository"]
        if flag:
            tags += ["build", "publish"]
        assert sorted(child.tag for child in tree) == sorted(tags)
        person = tree.find("person")
        assert person.attrib == {"userid": "admin", "role": "maintainer"} and not len(person)
        if flag:
            for tag in ("build", "publish"):
                setting = tree.find(tag)
                assert not setting.attrib and [child.tag for child in setting] == [flag]
                assert not setting[0].attrib and not len(setting[0])
        repo = tree.find("repository")
        assert repo.attrib == {"name": "standard", **attributes}
        assert [child.tag for child in repo] == ["path"] * len(parents) + ["arch"]
        arch = repo.find("arch")
        assert arch.text == "x86_64" and not arch.attrib and not len(arch)
        for path, parent in zip(repo.findall("path"), parents, strict=True):
            assert path.attrib == {"project": parent, "repository": "standard"} and not len(path)

    def require_signing_keys(self):
        assert HOME in self.keys, "source write before home signing key"
        assert LEAP in self.keys, "source write before Leap signing key"

    def write(self, method, route, query, body):
        if method == "PUT" and route.endswith("/_meta"):
            assert not query and route not in self.objects, f"invalid metadata write to {route}"
            target = route.removesuffix("/_meta")
            tree = ET.fromstring(body)
            if target in PROJECTS:
                self.check_project(target, tree)
            else:
                self.require_signing_keys()
                assert tree.tag == "package" and tree.attrib == {
                    "name": PACKAGE_ROUTES[target], "project": target.split("/")[2]
                }
            self.objects[route] = body
            return 201, b'<status code="ok"/>'
        if method == "PUT" and route.endswith("/_config"):
            project = route.removesuffix("/_config")
            assert not query and project + "/_meta" in self.objects and project not in self.configs
            assert body == PROJECT_CONFIGS[project]
            self.configs[project] = body
            return 204, b""
        if method == "PUT" and route.endswith("/base.cpio"):
            owner = route.split("/")[2]
            assert route == REPOS[owner] + "/base.cpio"
            assert not query, "batch must not wipe existing RPMs"
            assert f"/source/{owner}" in self.configs
            assert self.tokens > self.last_download_token, "stale token after RPM downloads"
            files = read_cpio(body)
            assert files, "empty repository archive"
            repo = self.repos.setdefault(owner, {})
            expected = self.expected_rpms[owner]
            for filename, contents in files.items():
                assert filename not in repo, "overwriting repository RPM"
                assert contents == expected[filename]
            repo.update(files)
            return 200, b'<status code="ok"/>'
        if method == "POST" and route in (HOME, LEAP):
            assert query == {"cmd": ["createkey"]} and route not in self.keys
            assert route + "/_meta" in self.objects
            if route == HOME:
                self.missing_key_probes.remove(route)
            else:
                assert self.keyinfo_reads == 1, "createkey without checking Leap lineage"
            self.keys[route] = f"public key for {route}".encode()
            if route == LEAP and self.drop_create_response:
                return None, b""
            return 200, b'<status code="ok"/>'
        if route.startswith((LEAP + "/", BOOTSTRAP + "/")):
            target = "/".join(route.split("/")[:4])
            name = route[len(target) + 1:]
            package = PACKAGE_ROUTES[target]
            self.require_signing_keys()
            assert target + "/_meta" in self.objects
            if target == BOOT_SOURCE:
                assert self.policies_verified == POLICIES.keys(), "bootstrap source write before policy checks"
            else:
                assert self.boot_resolved, "Leap source write before bootstrap resolution"
            assert package not in self.committed, "overwriting source revision"
            if method == "PUT":
                assert query == {"rev": ["repository"]} and name, "PUT must stage without committing"
                assert self.tokens > self.last_download_token, "stale token after SRPM downloads"
                self.staged.setdefault(package, {})[name] = body
                return 200, b'<revision rev="repository"/>'
            if method == "POST":
                assert query == {"cmd": ["commitfilelist"]} and not name
                directory = ET.fromstring(body)
                assert directory.tag == "directory"
                files = {}
                for entry in directory:
                    assert entry.tag == "entry"
                    filename = entry.attrib["name"]
                    data = self.staged.get(package, {}).get(filename)
                    if data is None or package == self.missing_blobs_for:
                        return 200, b'<directory error="missing"><entry name="missing"/></directory>'
                    assert filename not in files and entry.attrib["md5"] == hashlib.md5(data).hexdigest()
                    files[filename] = data
                assert files == self.expected_sources[package], f"incorrect files for {package}"
                self.committed[package] = files
                if package == self.drop_commit_response_for:
                    return None, b""
                return 200, b'<directory rev="1" srcmd5="d41d8cd98f00b204e9800998ecf8427e"/>'
        raise AssertionError(f"unexpected write {method} {route}")


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, body):
        prefixes = self.server.allowed_prefixes
        assert not prefixes or self.path.startswith(prefixes), "request reached the wrong direct endpoint"
        return self.server.state.reply(self.command, self.path, self.headers, body)

    def describe_request(self):
        return f"{self.command} {self.path}"

    def do_GET(self):
        state = self.server.state
        try:
            body = self.rfile.read(int(self.headers.get("Content-Length", "0")))
            status, data, *response_headers = self.reply(body)
        except (AssertionError, KeyError, ValueError, ET.ParseError) as error:
            state.errors.append(f"{self.describe_request()}: {error}")
            status, data = 500, b"fixture assertion failed"
            response_headers = []
        if status is None:
            self.close_connection = True
            return
        self.send_response(status)
        if status == 302:
            self.send_header("Location", "/redirect-must-not-be-followed")
        if response_headers:
            for name, value in response_headers[0].items():
                self.send_header(name, value)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    do_PUT = do_POST = do_GET


class ProxyHandler(Handler):
    def describe_request(self):
        return "proxy request"  # A rejected request target may contain credentials.

    def reply(self, body):
        assert self.command == "GET" and not body, "non-download request reached proxy"
        assert "Authorization" not in self.headers, "authorization reached proxy"
        assert "Proxy-Authorization" not in self.headers, "proxy authorization reached proxy"
        assert not any(value in header for name, content in self.headers.items()
                       for header in (name, content) for value in CREDENTIALS), "seed credentials reached proxy"
        assert self.path.startswith(PROXIED_UPSTREAM), "unexpected proxy origin"
        state = self.server.state
        path = self.path.removeprefix(PROXIED_UPSTREAM)
        assert path in state.upstream, "unexpected proxy target"
        self.server.requests.append(self.path)
        return state.reply(self.command, path, self.headers, body)

    do_CONNECT = Handler.do_GET


class SeedPolicyContract(unittest.TestCase):
    def assert_policy_schema(self, value, schema, schemas, path):
        """Check the OpenAPI constructs used by the project policy response."""
        if "$ref" in schema:
            name = schema["$ref"].removeprefix("#/components/schemas/")
            self.assert_policy_schema(value, schemas[name], schemas, path)
            return
        if "oneOf" in schema:
            errors = []
            for choice in schema["oneOf"]:
                try:
                    self.assert_policy_schema(value, choice, schemas, path)
                except AssertionError as error:
                    errors.append(str(error))
            self.assertEqual(len(schema["oneOf"]) - len(errors), 1, (path, errors))
            return
        json_types = {"object": dict, "array": list, "string": str, "boolean": bool,
                      "integer": int, "null": type(None)}
        allowed = schema["type"]
        if isinstance(allowed, str):
            allowed = [allowed]
        self.assertIn(type(value), [json_types[name] for name in allowed], path)
        if "enum" in schema:
            self.assertIn(value, schema["enum"], path)
        if isinstance(value, dict):
            properties = schema["properties"]
            self.assertLessEqual(set(schema.get("required", [])), value.keys(), path)
            # Stored policy fields are optional on input but all seven appear in a response.
            self.assertEqual(value.keys(), properties.keys(), path)
            for name, child in value.items():
                self.assert_policy_schema(child, properties[name], schemas, f"{path}.{name}")
        elif isinstance(value, list):
            for index, item in enumerate(value):
                self.assert_policy_schema(item, schema["items"], schemas, f"{path}[{index}]")

    def test_mock_resource_policy_documents_match_openapi(self):
        openapi = json.loads(OPENAPI.read_text(encoding="utf-8"))
        schemas = openapi["components"]["schemas"]
        route = openapi["paths"]["/ui-api/v1/projects/{project}/resource-policy"]
        inherited = stored_policy({"worker_pool": "prior-pool"})
        custom = stored_policy({"execution_provider": "k8s-kata", "capabilities": ["z", "a", "z"],
                                "max_jobs": 5, "cap_cpu": 2500, "cap_memory": 64000, "cap_disk": 128000})
        for method, policies in (("get", (None, inherited, custom)), ("put", (inherited, custom))):
            schema = route[method]["responses"]["200"]["content"]["application/json"]["schema"]
            for policy in policies:
                with self.subTest(method=method, policy=policy):
                    document = policy_document(policy)
                    self.assert_policy_schema(document, schema, schemas, "ResourcePolicyDocument")
                    self.assertIsNone(document["project_policy"])
                    self.assertEqual(document["effective"], {
                        **(POLICY_DEFAULTS if policy is None else policy),
                        "execution_provider": "k8s-kata" if policy is custom else "auto",
                        "capabilities": ["a", "z"] if policy is custom else [],
                    })
                    if policy is None:
                        self.assertIsNone(document["policy"])
                        self.assertIsNone(document["updated_by"])
                        self.assertIsNone(document["updated_at"])
                    else:
                        self.assertIsInstance(document["updated_by"], str)
                        self.assertIsInstance(document["updated_at"], str)
                        if policy is inherited:
                            self.assertIsNone(document["policy"]["execution_provider"])
                        else:
                            self.assertEqual(document["policy"]["capabilities"], ["a", "z"])


class SeedLockContract(unittest.TestCase):
    @staticmethod
    def rows(lock):
        for line in (SEED / lock).read_text().splitlines():
            if line.strip() and not line.lstrip().startswith("#"):
                yield line.split()

    @staticmethod
    def vm_install(config):
        return [
            name for line in config.decode().splitlines()
            for directive, _, names in [line.partition("#")[0].partition(":")]
            if directive.strip().lower() == "vminstall"
            for name in names.split()
        ]

    def test_binary_lock_pins_the_exact_obs_alias_for_each_owner(self):
        owners = set()
        seen = set()
        for owner, name, path, sha in self.rows("base.lock"):
            self.assertIn(owner, REPOS)
            self.assertRegex(name, r"^[A-Za-z0-9._+-]+$")
            self.assertNotIn((owner, name), seen)
            self.assertRegex(sha, r"^[a-f0-9]{64}$")
            self.assertEqual(path, f"public{REPOS[owner]}/{name}.rpm")
            owners.add(owner)
            seen.add((owner, name))
        self.assertEqual(owners, REPOS.keys(), "missing binary seed layer")

    def test_source_lock_uses_only_leap_cdn(self):
        packages = set()
        for name, path, sha, _ in self.rows("sources.lock"):
            self.assertTrue(path.startswith("source/distribution/leap/16.0/repo/oss/"), path)
            self.assertTrue(path.endswith((".src.rpm", ".nosrc.rpm")), path)
            self.assertRegex(sha, r"^[a-f0-9]{64}$")
            packages.add(name)
        self.assertEqual(packages, set(PACKAGES))

    def test_no_lock_can_supply_the_boot_rpm_or_recipe(self):
        for lock in ("base.lock", "sources.lock"):
            for row in self.rows(lock):
                self.assertNotIn(BOOT_PACKAGE, " ".join(row))
                self.assertNotIn(UPSTREAM_BOOT_PACKAGE, " ".join(row))

    def test_only_leap_config_installs_the_project_boot_rpm_in_its_vm(self):
        for project, config in PROJECT_CONFIGS.items():
            with self.subTest(project=project):
                vm_install = self.vm_install(config)
                if project == LEAP:
                    self.assertEqual(vm_install.count(BOOT_PACKAGE), 1)
                    self.assertFalse(
                        {f"!{BOOT_PACKAGE}", UPSTREAM_BOOT_PACKAGE, f"!{UPSTREAM_BOOT_PACKAGE}"} & set(vm_install)
                    )
                else:
                    self.assertEqual(vm_install, [])

    def test_refresh_removes_only_boot_tokens_from_vminstall(self):
        def strip(config):
            return subprocess.run(
                ["perl", "-p", str(SEED / "strip-boot-vminstall.pl")],
                input=config, check=True, capture_output=True,
            ).stdout

        raw = (
            b" \tvMinstall :kernel-obs-build\t!kernel-ubs util-linux !hostname kernel-ubs # keep this\n"
            b"VMinstall: kernel-obs-build !kernel-obs-build kernel-ubs !kernel-ubs\n"
            b"VMinstall: !kernel-obs-build kernel-ubs-tools\n"
            b"VMinstall: libmount1\n"
            b"ExportFilter: ^kernel-obs-build.*\\.x86_64.rpm$ . i586\n"
            b"VMinstall: !kernel-ubs"
        )
        expected = (
            b" \tvMinstall : util-linux !hostname # keep this\n"
            b"VMinstall: kernel-ubs-tools\n"
            b"VMinstall: libmount1\n"
            b"ExportFilter: ^kernel-obs-build.*\\.x86_64.rpm$ . i586\n"
        )
        stripped = strip(raw)
        self.assertEqual(stripped, expected)
        consumer = (RECIPE / "consumer.prjconf").read_bytes()
        configured = stripped + b"\n" + consumer
        self.assertEqual(self.vm_install(strip(configured)), self.vm_install(expected))
        self.assertEqual(self.vm_install(strip(configured) + b"\n" + consumer),
                         self.vm_install(expected) + [BOOT_PACKAGE])


class SeedContract(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="ubs-seed-contract-")
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.state = State()
        self.state.fixtures(self.root)
        self.server = self.serve()

    def reset_state(self):
        self.state = self.server.state = State()
        self.state.fixtures(self.root)

    def serve(self, handler=Handler, *, allowed_prefixes=()):
        server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
        server.state = self.state
        server.allowed_prefixes = allowed_prefixes
        threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        return server

    def preflight_fixtures(self, reports):
        (self.root / "reports").write_text("".join(
            (report if isinstance(report, str) else json.dumps(report)) + "\n"
            for report in reports
        ))
        (self.root / "probe-count").write_text("0\n")
        (self.root / "probe-objects").write_text("")
        volumes = [
            {"name": "config", "configMap": {"name": "ubs-dispatcher-config"}},
            {"name": "database", "secret": {"secretName": "ubs-database"}},
            *({"name": name, "secret": {"secretName": name}} for name in
              ("capability-signing", "redis", "signer-kek", "ubs-staging-seed-oidc")),
        ]
        mounts = [{"name": volume["name"], "mountPath": f"/etc/ubs/secrets/{volume['name']}",
                   "readOnly": True} for volume in volumes]
        mounts[0].update(mountPath="/etc/ubs/dispatcher.yaml", subPath="dispatcher.yaml")
        deployment = {
            "kind": "Deployment",
            "metadata": {"name": "ubs-dispatcher", "namespace": "ubs-staging"},
            "spec": {"template": {
                "metadata": {"labels": {"app.kubernetes.io/component": "dispatcher"}},
                "spec": {
                    "automountServiceAccountToken": True,
                    "securityContext": {"runAsNonRoot": True},
                    "containers": [{
                        "name": "dispatcher", "image": "registry.example/ubs-backend:fixture",
                        "imagePullPolicy": "IfNotPresent", "command": ["ubs-backend"],
                        "args": ["dispatcher", "--config", "/etc/ubs/dispatcher.yaml"],
                        "volumeMounts": mounts,
                        "securityContext": {"allowPrivilegeEscalation": False},
                    }],
                    "volumes": volumes,
                },
            }},
        }
        (self.root / "dispatcher.json").write_text(json.dumps(deployment))
        (self.root / "dispatcher-config.json").write_text(json.dumps({
            "kind": "ConfigMap",
            "metadata": {"name": "ubs-dispatcher-config", "namespace": "ubs-staging"},
            "data": {"dispatcher.yaml": "database:\n  url: postgresql://fixture\n"},
        }))
        (self.root / "kubectl-fixture.sh").write_text("""\
kubectl() {
    [[ $1 == -n && $2 == ubs-staging ]] || return 91
    shift 2
    case "$1 $2" in
        'get deployment') cat "$HOME/dispatcher.json" ;;
        'auth can-i') [[ "$*" != *"${DENIED_PERMISSION:-not-a-permission}"* ]] ;;
        'create -f')
            local object name
            object=$(jq -c .) || return 92
            printf '%s\\n' "$object" >> "$HOME/probe-objects"
            name=$(jq -r '.metadata.name // "ubs-pesign-preflight-fixture"' <<< "$object")
            jq -nc --arg name "$name" '{metadata: {name: $name, uid: "job-fixture-uid"}}'
            ;;
        'wait --for=condition=complete') [[ -z ${FAIL_JOB:-} ]] ;;
        logs\\ job/*)
            local count
            count=$(<"$HOME/probe-count")
            printf '%s\\n' "$((++count))" > "$HOME/probe-count"
            sed -n "${count}p" "$HOME/reports"
            ;;
        *) return 93 ;;
    esac
}
sleep() {
    [[ $# == 1 && $1 =~ ^[1-5]$ ]] || return 1
    SECONDS=$((SECONDS + $1))
}
if [[ -n ${FIXTURE_API:-} ]]; then
    source "$HOME/curl-fixture.sh"
fi
if [[ -n ${FIXTURE_PROXY_SETUP:-} ]]; then
    source "$FIXTURE_PROXY_SETUP"
fi
""")

    def probe_objects(self):
        return [json.loads(line) for line in (self.root / "probe-objects").read_text().splitlines()]

    def run_preflight(self, *options, **env):
        return subprocess.run(["bash", str(self.root / "pesign-preflight.sh"), *options],
                              env=os.environ | {"HOME": str(self.root),
                                                "BASH_ENV": str(self.root / "kubectl-fixture.sh")} | env,
                              text=True, capture_output=True, timeout=10, check=False)

    def seed(self, expected=None, *, forbidden_output=(), api=STAGING_API, ui_api=None, issuer="fixture",
             expected_token_url=None,
             token_origin=None, proxy=None, default_obs=False, options=(), reports=None,
             publish_wait=0, pool=BOOTSTRAP_POOL):
        self.state.begin_run()
        url = f"http://127.0.0.1:{self.server.server_port}"
        root = Path("/fixture") if IMAGE else self.root
        if reports is None:
            reports = [READY] if LEAP in self.state.keys else [MISSING_KEY, MISSING_KEY, READY]
        self.preflight_fixtures(reports)
        env = {
            "HOME": str(root),
            "CURL_HOME": str(root),
            "TMPDIR": str(root),
            "BASH_ENV": str(root / "kubectl-fixture.sh"),
            "UBS_SEED_API": api,
            "UBS_SEED_UPSTREAM": f"{url}/cdn",
            "UBS_SEED_SECRET_FILE": str(root / "client-secret"),
            "UBS_SEED_DATA_DIR": str(root),
            "UBS_SEED_RECIPE_DIR": str(root / "recipe"),
            "UBS_SEED_PUBLISH_WAIT_SECONDS": str(publish_wait),
            "FIXTURE_API": url,
            "EXPECTED_TOKEN_URL": expected_token_url or (url if issuer == "fixture" else issuer) + TOKEN_ENDPOINT,
            "FIXTURE_TOKEN_URL": (token_origin or url) + TOKEN_ENDPOINT,
            "EXPECTED_OBS_ORIGIN": OBS_ORIGIN if default_obs else "",
            "FIXTURE_OBS_ORIGIN": url + "/obs",
        }
        if pool is not None:
            env["UBS_SEED_BOOTSTRAP_POOL"] = pool
        if ui_api is not None:
            env["UBS_SEED_UI_API"] = ui_api
        if proxy is not None:
            # Clean deploy sources this before starting seed; curl ignores uppercase HTTP_PROXY.
            config_map, _ = yaml.safe_load_all((SEED.parent / "deployer-cronjob.yaml").read_text())
            (self.root / "common.sh").write_text(config_map["data"]["common.sh"], encoding="utf-8")
            env.update(HTTP_PROXY=proxy, UBS_SEED_UPSTREAM=PROXIED_UPSTREAM + "/cdn",
                       FIXTURE_PROXY_SETUP=str(root / "common.sh"))
        if issuer is not None:
            env["UBS_SEED_ISSUER"] = url if issuer == "fixture" else issuer
        if not default_obs:
            obs_upstream = url if proxy is None else PROXIED_UPSTREAM
            env["UBS_SEED_OBS_UPSTREAM"] = f"{obs_upstream}/obs"
        # Check complete API and issuer URLs, including the HTTPS option,
        # before forwarding to loopback with curl's original request options.
        (self.root / "curl-fixture.sh").write_text("""\
curl() {
    local target=${!#} ui_api=${UBS_SEED_UI_API:-$UBS_SEED_API}
    case "$target" in
        "$EXPECTED_TOKEN_URL")
            command curl "${@:1:$#-1}" "$FIXTURE_TOKEN_URL" ;;
        "$EXPECTED_OBS_ORIGIN"/public/build/*)
            command curl "${@:1:$#-1}" "$FIXTURE_OBS_ORIGIN${target#"$EXPECTED_OBS_ORIGIN"}" ;;
        "${UBS_SEED_API%/}"/source/* | "${UBS_SEED_API%/}"/build/* | "${UBS_SEED_API%/}"/ubs/v1/*)
            command curl "${@:1:$#-1}" "$FIXTURE_API${target#"${UBS_SEED_API%/}"}" ;;
        "${ui_api%/}"/ui-api/v1/projects/*/resource-policy)
            command curl "${@:1:$#-1}" "$FIXTURE_API${target#"${ui_api%/}"}" ;;
        "$UBS_SEED_UPSTREAM"/* | "${UBS_SEED_OBS_UPSTREAM:-}"/*)
            command curl "$@" ;;
        *)
            printf 'unexpected seed request URL: %s\\n' "$target" >&2
            return 1 ;;
    esac
}
""", encoding="utf-8")
        args = ["-x", str(root / "seed.sh"), *options]
        if IMAGE:
            # Exercise the pinned image as the fixture owner with no writable
            # mount other than the same private work directory used by the host test.
            command = [
                "docker", "run", "--rm", "--network", "host", "--read-only",
                "--cap-drop", "ALL", "--security-opt", "no-new-privileges",
                "--user", f"{os.getuid()}:{os.getgid()}",
                "--mount", f"type=bind,source={self.root},target={root}",
                "--entrypoint", "/bin/bash",
            ]
            for key, value in env.items():
                command += ["--env", f"{key}={value}"]
            # Unset omitted variables even if the image or Docker proxy config sets them.
            for name in PROXY_ENV:
                for key in (name, name.upper()):
                    if key not in env:
                        command += ["--env", key]
            command += [IMAGE, *args]
        else:
            command = ["bash", *args]
        host_env = {key: value for key, value in os.environ.items() if key.lower() not in PROXY_ENV}
        host_env.pop("UBS_SEED_ISSUER", None)
        host_env.pop("UBS_SEED_OBS_UPSTREAM", None)
        host_env.pop("UBS_SEED_BOOTSTRAP_POOL", None)
        host_env.pop("UBS_SEED_UI_API", None)
        host_env.pop("BASH_ENV", None)
        run = subprocess.run(command, env=host_env | env if not IMAGE else host_env,
                             capture_output=True, text=True, timeout=25, check=False)
        output = run.stdout + run.stderr
        self.assertFalse(any(value in output for value in CREDENTIALS), "seed logs contain credentials")
        self.assertFalse(self.state.errors, self.state.errors)
        if expected is None:
            self.assertEqual(run.returncode, 0, output)
        else:
            self.assertNotEqual(run.returncode, 0, output)
            self.assertIn(expected, output)
        for message in forbidden_output:
            self.assertNotIn(message, output)
        return run.stdout

    def test_token_endpoint_defaults_and_override(self):
        custom = "https://oidc.example.invalid/realms/custom"
        for issuer, target in ((None, STAGING_ISSUER), ("", STAGING_ISSUER), (custom + "/", custom)):
            with self.subTest(issuer=issuer):
                self.seed(issuer=issuer, expected_token_url=target + TOKEN_ENDPOINT)

    def test_routes_only_upstream_downloads_through_proxy(self):
        self.server.allowed_prefixes = ("/source/", "/build/", "/ubs/v1/", "/ui-api/v1/")
        issuer = self.serve(allowed_prefixes=(TOKEN_ENDPOINT,))
        proxy = self.serve(ProxyHandler)
        proxy.requests = []

        self.seed(issuer=STAGING_ISSUER, token_origin=f"http://127.0.0.1:{issuer.server_port}",
                  proxy=f"http://127.0.0.1:{proxy.server_port}")

        self.assertEqual(proxy.requests, [PROXIED_UPSTREAM + path for path in self.state.upstream])
        self.assertEqual(self.state.repos, self.state.expected_rpms)
        self.assertEqual(self.state.committed, self.state.expected_sources)

    def test_obs_download_defaults_to_the_public_api_origin(self):
        self.seed(default_obs=True)
        self.assertEqual([route for route in self.state.downloads if route.startswith("/obs/")], RPM_ROUTES)

    def test_full_seed_sets_project_policies_and_does_not_rotate_on_rerun(self):
        custom = {
            BOOTSTRAP_POLICY: stored_policy({
                "execution_provider": "kvm", "worker_pool": "prior-pool",
                "capabilities": ['literal "worker_pool": 42', "large-2026"],
                "max_jobs": 5, "cap_disk": 9223372036854775807,
            }),
            LEAP_POLICY: stored_policy({"worker_pool": "prior-kvm", "cap_cpu": 2, "cap_memory": 64000}),
        }
        target = {route: custom[route] | policy for route, policy in PROJECT_POLICIES.items()}
        for scenario, old_policies, puts in (
            ("cold", dict.fromkeys(PROJECT_POLICIES), 1),
            ("full defaults", {route: stored_policy({}) for route in PROJECT_POLICIES}, 1),
            ("custom quotas and capabilities", custom, 1),
            ("already target", target, 0),
        ):
            with self.subTest(scenario=scenario):
                self.reset_state()
                self.state.project_policies = old_policies.copy()
                if old_policies is custom:
                    self.state.effective_policies[LEAP_POLICY] = {"max_jobs": 10}
                etags = self.state.policy_etags.copy()
                output = self.seed(api="https://api.ubs-stag.jcsmt.com/", ui_api="https://ubs-stag.jcsmt.com/")
                for project in (SLFO_NAME, BACKPORTS_NAME, BOOTSTRAP_NAME, LEAP_NAME, HOME_NAME):
                    self.assertIn(f"seed: created project {project}\n", output)
                for project in (HOME_NAME, LEAP_NAME):
                    self.assertIn(f"seed: created signing key for {project}\n", output)
                policy_puts = [("PUT", route) for route in PROJECT_POLICIES if puts]
                self.assertEqual(output.count("seed: set resource policy for "), puts * len(PROJECT_POLICIES))
                self.assertIn(f"fingerprint={FINGERPRINT} certificate_sha256={DIGEST}", output)
                self.assertIn(f"seed: imported sources for {LEAP_NAME}/kernel", output)
                self.assertNotIn(f"{HOME_NAME}/", output)
                self.assertNotIn("no changes", output)
                bootstrap = INITIAL_WRITES + PACKAGE_WRITES + policy_puts + BOOT_WRITES
                self.assertEqual(self.state.writes[:len(bootstrap)], bootstrap)
                self.assertEqual(set(self.state.keys), {HOME, LEAP})
                self.assertEqual(self.state.leap_create_attempts, 1)
                self.assertEqual(self.state.keyinfo_reads, 2)
                self.assertEqual(len(self.probe_objects()), 3)
                expected_policies = {
                    route: POLICY_DEFAULTS | (old_policies[route] or {}) | policy
                    for route, policy in PROJECT_POLICIES.items()
                }
                self.assertEqual(self.state.project_policies, expected_policies)
                expected_calls = []
                for route, etag in etags.items():
                    expected_calls.append(("GET", route, etag))
                    if puts:
                        expected_calls += [("PUT", route, etag), ("GET", route, self.state.policy_etags[route])]
                self.assertEqual(self.state.policy_calls, expected_calls)
                self.assertEqual(self.state.configs, PROJECT_CONFIGS)
                self.assertEqual(self.state.repos, self.state.expected_rpms)
                self.assertEqual(self.state.repo_probes, list(REPOS))
                self.assertEqual(self.state.downloads[:len(RPM_ROUTES)], RPM_ROUTES)
                self.assertEqual(self.state.committed, self.state.expected_sources)
                self.assertEqual([route for method, route in self.state.writes[len(bootstrap):] if method == "POST"],
                                 [f"{LEAP}/{pkg}" for pkg in PACKAGES])
                self.assertGreater(self.state.tokens, 1, "token is only obtained once")

                self.state.writes.clear()
                self.state.downloads.clear()
                keys = self.state.keys.copy()
                etags = self.state.policy_etags.copy()
                output = self.seed(forbidden_output=(
                    "set resource policy", "resource policy disagrees", "stored resource policy changed after PUT",
                ))
                self.assertEqual(self.state.writes, [])
                self.assertEqual(self.state.downloads, [])
                self.assertEqual(self.state.keys, keys)
                self.assertEqual(self.state.leap_create_attempts, 1)
                self.assertEqual(self.state.keyinfo_reads, 2)
                self.assertEqual(len(self.probe_objects()), 1)
                self.assertEqual(self.state.policy_calls, [("GET", route, etag) for route, etag in etags.items()])
                self.assertEqual(self.state.policy_etags, etags)
                self.assertEqual(self.state.project_policies, expected_policies)
                self.assertEqual(self.state.gate_probes, [*POLICIES, BOOT_RESULT, BOOT_BINARIES, BOOT_BUILDINFO])
                self.assertIn("seed: no changes; all seed data already present", output)

    def test_missing_pool_and_arguments_fail_without_contacting_staging(self):
        for pool in (None, "", " \t", LEAP_POOL):
            with self.subTest(pool=pool):
                self.seed("UBS_SEED_BOOTSTRAP_POOL", pool=pool)
        self.seed("usage: seed.sh", options=("--unexpected",))
        self.assertEqual(self.state.tokens, 0)
        self.assertEqual(self.state.writes, [])
        self.assertEqual(self.probe_objects(), [])

    def test_retries_policy_rejection_without_relying_on_detail(self):
        for status, problem in (
            (400, UNKNOWN_POOL | {"detail": "请选择已有的 worker pool"}),
            (422, {"code": UNKNOWN_POOL["code"]}),
        ):
            with self.subTest(status=status, problem=problem):
                self.reset_state()
                self.state.project_policies[BOOTSTRAP_POLICY] = None
                self.state.pool_delays[BOOTSTRAP_POOL] = 2
                self.state.pool_status = status
                self.state.pool_problem = problem
                etag = self.state.policy_etags[BOOTSTRAP_POLICY]
                self.seed()
                self.assertEqual(self.state.policy_calls[:5], [
                    ("GET", BOOTSTRAP_POLICY, etag),
                    *[("PUT", BOOTSTRAP_POLICY, etag)] * 3,
                    ("GET", BOOTSTRAP_POLICY, self.state.policy_etags[BOOTSTRAP_POLICY]),
                ])
                self.assertEqual(self.state.project_policies[BOOTSTRAP_POLICY],
                                 POLICY_DEFAULTS | PROJECT_POLICIES[BOOTSTRAP_POLICY])
                self.assertEqual(self.state.committed, self.state.expected_sources)

    def test_pool_registration_timeout_does_not_relax_policy_or_upload_sources(self):
        self.state.project_policies[BOOTSTRAP_POLICY] = None
        self.state.pool_delays[BOOTSTRAP_POOL] = 100
        etag = self.state.policy_etags[BOOTSTRAP_POLICY]
        self.seed(f"resource policy for pool {BOOTSTRAP_POOL} still rejected after 300s")
        self.assertEqual(self.state.policy_calls[0], ("GET", BOOTSTRAP_POLICY, etag))
        attempts = self.state.policy_calls[1:]
        self.assertGreater(len(attempts), 1)
        self.assertLessEqual(len(attempts), 60)
        self.assertEqual(set(attempts), {("PUT", BOOTSTRAP_POLICY, etag)})
        self.assertIsNone(self.state.project_policies[BOOTSTRAP_POLICY])
        self.assertEqual(self.state.writes, INITIAL_WRITES + PACKAGE_WRITES)
        self.assertEqual(self.state.downloads, RPM_ROUTES)
        self.assertEqual(self.state.committed, {})

    def test_concurrent_edit_during_registration_conflicts_without_overwriting(self):
        self.state.project_policies[BOOTSTRAP_POLICY] = None
        self.state.pool_delays[BOOTSTRAP_POOL] = 1
        self.state.conflicting_policy = BOOTSTRAP_POLICY
        etag = self.state.policy_etags[BOOTSTRAP_POLICY]
        self.seed("HTTP 412")
        self.assertEqual(self.state.policy_calls, [
            ("GET", BOOTSTRAP_POLICY, etag), ("PUT", BOOTSTRAP_POLICY, etag), ("PUT", BOOTSTRAP_POLICY, etag),
        ])
        self.assertEqual(self.state.project_policies[BOOTSTRAP_POLICY], POLICY_DEFAULTS | {"max_jobs": 7})
        self.assertEqual(self.state.writes, INITIAL_WRITES + PACKAGE_WRITES)
        self.assertEqual(self.state.committed, {})

    def test_only_policy_error_code_on_http_400_or_422_is_retried(self):
        for status, problem in (
            (400, UNKNOWN_POOL | {"code": "other"}),
            (422, {"detail": UNKNOWN_POOL["detail"]}),
            (401, UNKNOWN_POOL),
            (403, UNKNOWN_POOL),
        ):
            with self.subTest(status=status, problem=problem):
                self.reset_state()
                self.state.project_policies[BOOTSTRAP_POLICY] = None
                self.state.pool_delays[BOOTSTRAP_POOL] = 1
                self.state.pool_status = status
                self.state.pool_problem = problem
                self.seed(f"HTTP {status}")
                self.assertEqual([method for method, _, _ in self.state.policy_calls], ["GET", "PUT"])
                self.assertIsNone(self.state.project_policies[BOOTSTRAP_POLICY])
                self.assertEqual(self.state.writes, INITIAL_WRITES + PACKAGE_WRITES)
                self.assertEqual(self.state.downloads, RPM_ROUTES)
                self.assertEqual(self.state.committed, {})

    def test_missing_or_non_object_stored_policy_stops_without_put(self):
        for document in ({}, {"policy": False}, {"policy": []}):
            with self.subTest(document=document):
                self.reset_state()
                self.state.policy_response_overrides[BOOTSTRAP_POLICY] = document
                self.seed("invalid stored resource policy")
                self.assertEqual([method for method, _, _ in self.state.policy_calls], ["GET"])
                self.assertEqual(self.state.writes, INITIAL_WRITES + PACKAGE_WRITES)
                self.assertEqual(self.state.downloads, RPM_ROUTES)
                self.assertEqual(self.state.committed, {})

    def test_project_policy_must_be_verified_effective_after_write(self):
        self.state.project_policies[BOOTSTRAP_POLICY] = None
        self.state.effective_policies[BOOTSTRAP_POLICY] = {"worker_pool": "other-pool"}
        self.seed("stored or effective resource policy disagrees")
        self.assertEqual([method for method, _, _ in self.state.policy_calls], ["GET", "PUT", "GET"])
        self.assertEqual(self.state.gate_probes, [])
        self.assertEqual(self.state.committed, {})

    def test_project_policy_readback_rejects_non_default_changes(self):
        for changes in ({"max_jobs": None}, {"max_jobs": 7}, {"cap_cpu": 1000}, {"capabilities": []}):
            with self.subTest(changes=changes):
                self.reset_state()
                self.state.project_policies[BOOTSTRAP_POLICY] = stored_policy({
                    "max_jobs": 5, "capabilities": ["large"],
                })
                self.state.policy_changes_after_put[BOOTSTRAP_POLICY] = changes

                self.seed("stored resource policy changed after PUT")

                self.assertEqual(self.state.policy_calls[-1][:2], ("GET", BOOTSTRAP_POLICY))
                self.assertEqual(self.state.committed, {})

    def test_execution_provider_must_be_confirmed_for_bootstrap_and_every_leap_package(self):
        bootstrap_policy, *leap_policies = POLICIES
        for route, provider in ((bootstrap_policy, "kvm"), (leap_policies[-1], "auto"), (leap_policies[-1], None)):
            with self.subTest(route=route, provider=provider):
                self.reset_state()
                self.state.package_provider_overrides[route] = provider
                self.seed(f"effective execution provider is not {POLICIES[route][1]}")
                self.assertEqual(self.state.writes, INITIAL_WRITES + PACKAGE_WRITES)
                self.assertEqual(self.state.downloads, RPM_ROUTES)
                self.assertEqual(self.state.committed, {})
                self.assertNotIn(BOOT_RESULT, self.state.gate_probes)

                del self.state.package_provider_overrides[route]
                self.state.writes.clear()
                self.state.downloads.clear()
                self.seed()
                self.assertEqual(self.state.writes[:len(BOOT_WRITES)], BOOT_WRITES)
                self.assertTrue(all(route.startswith("/cdn/") for route in self.state.downloads))
                self.assertEqual(self.state.committed, self.state.expected_sources)

    def test_initial_seed_waits_through_stale_empty_package_status(self):
        self.state.boot_results = [
            ("finished", "broken", "no recipe file"),
            ("building", "scheduled"),
        ]
        self.seed(publish_wait=15)
        self.assertEqual(self.state.gate_probes, [*POLICIES, BOOT_RESULT, BOOT_RESULT,
                                                 BOOT_RESULT, BOOT_BINARIES, BOOT_BUILDINFO])
        self.assertEqual(self.state.writes.count(("POST", f"{BOOTSTRAP}/{BOOT_PACKAGE}")), 1)
        self.assertEqual(self.state.committed, self.state.expected_sources)

    def test_restart_after_bootstrap_build_and_solver_readiness(self):
        self.state.boot_result = ("unpublished", "succeeded")
        self.seed("bootstrap publication not ready")
        self.assertEqual(self.state.writes, INITIAL_WRITES + PACKAGE_WRITES + BOOT_WRITES)
        self.assertEqual(self.state.gate_probes, [*POLICIES, BOOT_RESULT])
        self.assertEqual(self.state.downloads, RPM_ROUTES)
        bootstrap_sources = {BOOT_PACKAGE: self.state.expected_sources[BOOT_PACKAGE]}
        self.assertEqual(self.state.committed, bootstrap_sources)

        self.state.writes.clear()
        self.state.downloads.clear()
        for result in (("finished", "failed"), ("publishfailed", "succeeded"),
                       ("finished", "broken", "invalid recipe")):
            with self.subTest(result=result):
                self.state.boot_result = result
                self.seed("inspect _result and _log")
                self.assertEqual(self.state.gate_probes, [*POLICIES, BOOT_RESULT])
                self.assertEqual(self.state.writes, [])
                self.assertEqual(self.state.downloads, [])
                self.assertEqual(self.state.committed, bootstrap_sources)

        self.state.boot_result = ("published", "succeeded")
        for binaries in (
            {},
            {BOOT_RPM: 0},
            {BOOT_RPM.replace("x86_64", "aarch64"): 42},
            {BOOT_RPM.replace(BOOT_PACKAGE, UPSTREAM_BOOT_PACKAGE): 42},
            {BOOT_RPM.replace(BOOT_PACKAGE, f"{BOOT_PACKAGE}-tools"): 42},
            {BOOT_RPM: 42, f"{BOOT_PACKAGE}-2-0.x86_64.rpm": 42},
        ):
            with self.subTest(binaries=binaries):
                self.state.boot_binaries = binaries
                self.seed("must publish exactly one nonempty source-built x86_64 RPM")
                self.assertEqual(self.state.gate_probes, [*POLICIES, BOOT_RESULT, BOOT_BINARIES])
                self.assertEqual(self.state.writes, [])
                self.assertEqual(self.state.downloads, [])
                self.assertEqual(self.state.committed, bootstrap_sources)

        self.state.boot_binaries = {BOOT_RPM: 42}
        for deps, solver_error in (
            ([], None),
            ([BOOT_DEPENDENCY, BOOT_DEPENDENCY], None),
            ([BOOT_DEPENDENCY | {"project": SLFO_NAME}], None),
            ([BOOT_DEPENDENCY | {"repository": "other"}], None),
            ([BOOT_DEPENDENCY | {"arch": "aarch64"}], None),
            ([BOOT_DEPENDENCY | {"vminstall": "0"}], None),
            ([BOOT_DEPENDENCY | {"name": UPSTREAM_BOOT_PACKAGE}], None),
            ([BOOT_DEPENDENCY, BOOT_DEPENDENCY | {"name": UPSTREAM_BOOT_PACKAGE}], None),
            ([BOOT_DEPENDENCY], "nothing provides fixtures"),
        ):
            with self.subTest(deps=deps, solver_error=solver_error):
                self.state.boot_dependencies = deps
                self.state.boot_solver_error = solver_error
                self.seed("_buildinfo has not selected the published")
                self.assertEqual(self.state.gate_probes, [*POLICIES, BOOT_RESULT, BOOT_BINARIES, BOOT_BUILDINFO])
                self.assertEqual(self.state.writes, [])
                self.assertEqual(self.state.downloads, [])
                self.assertEqual(self.state.committed, bootstrap_sources)

        self.state.boot_dependencies = [BOOT_DEPENDENCY]
        self.state.boot_solver_error = None
        self.seed()
        self.assertEqual([route for method, route in self.state.writes if method == "POST"],
                         [f"{LEAP}/{pkg}" for pkg in PACKAGES])
        self.assertTrue(all(route.startswith(LEAP + "/") for _, route in self.state.writes))
        self.assertEqual(self.state.committed, self.state.expected_sources)

    def test_lost_bootstrap_commit_response_does_not_duplicate_revision(self):
        self.state.drop_commit_response_for = BOOT_PACKAGE
        self.seed("transfer failed")
        self.assertEqual(self.state.writes, INITIAL_WRITES + PACKAGE_WRITES + BOOT_WRITES)
        self.assertEqual(self.state.committed, {BOOT_PACKAGE: self.state.expected_sources[BOOT_PACKAGE]})
        self.assertEqual(self.state.downloads, RPM_ROUTES)

        self.state.writes.clear()
        self.seed()
        self.assertTrue(all(route.startswith(LEAP + "/") for _, route in self.state.writes))
        self.assertEqual(self.state.committed, self.state.expected_sources)

    def test_bootstrap_recipe_requires_the_spec_and_every_declared_source(self):
        spec, *sources = BOOT_FILES
        declarations = {
            key: value.strip() for line in (RECIPE / spec).read_text().splitlines()
            for key, _, value in [line.partition(":")] if key.startswith("Source") and key[6:].isdigit()
        }
        self.assertEqual(declarations, dict(zip(("Source0", "Source1"), sources, strict=True)))
        for name in BOOT_FILES:
            with self.subTest(name=name):
                self.reset_state()
                (self.root / "recipe" / name).unlink()
                self.seed("missing or empty bootstrap source")
                self.assertEqual(self.state.tokens, 0)
                self.assertEqual(self.state.writes, [])
                self.assertEqual(self.state.downloads, [])

    def test_legacy_leap_path_requires_reconciliation_without_rewriting_it(self):
        for project, name in PROJECT_FILES.items():
            self.state.objects[project + "/_meta"] = (SEED / name).read_bytes()
        tree = ET.fromstring(self.state.objects[LEAP + "/_meta"])
        repo = tree.find("repository")
        repo.remove(repo.find("path"))
        legacy = ET.tostring(tree)
        self.state.objects[LEAP + "/_meta"] = legacy
        self.state.configs = PROJECT_CONFIGS.copy()

        self.seed(f"{LEAP_NAME} has an incompatible standard repository path")
        self.assertEqual(self.state.objects[LEAP + "/_meta"], legacy)
        self.assertEqual(self.state.writes, [])
        self.assertEqual(self.state.downloads, [])

    def test_keep_edits_and_other_versions_while_only_filling_gaps(self):
        for retained_rpm in ("gcc-99-1.noarch.rpm", "gcc.rpm"):
            with self.subTest(retained_rpm=retained_rpm):
                self.reset_state()
                self.state.objects.update({
                    p + "/_meta": (SEED / name).read_bytes().replace(b"<title>", b"<title>custom ")
                    for p, name in PROJECT_FILES.items()
                })
                self.state.objects.update({
                    f"{target}/_meta": b"custom package" for target, pkg in PACKAGE_ROUTES.items() if pkg != "hello"
                })
                self.state.configs = {SLFO: b"", BOOTSTRAP: b"custom bootstrap config", LEAP: b"custom Leap config"}
                orig_slfo = {retained_rpm: b"custom RPM", "libgcc.rpm": b"built alias"}
                self.state.repos[SLFO_NAME] = orig_slfo.copy()
                self.state.committed = {pkg: {"custom.spec": b"source edits"} for pkg in (BOOT_PACKAGE, *PACKAGES[:-1])}
                self.state.keys = {LEAP: b"custom Leap key", HOME: b"custom home key"}
                orig_objects = self.state.objects.copy()
                orig_sources = self.state.committed.copy()
                orig_keys = self.state.keys.copy()
                output = self.seed()
                self.assertEqual(self.state.configs, {
                    SLFO: b"", BACKPORTS: PROJECT_CONFIGS[BACKPORTS],
                    BOOTSTRAP: b"custom bootstrap config", LEAP: b"custom Leap config",
                })
                for path, body in orig_objects.items():
                    self.assertEqual(self.state.objects[path], body)
                for pkg, files in orig_sources.items():
                    self.assertEqual(self.state.committed[pkg], files)
                self.assertEqual(self.state.repos, {
                    SLFO_NAME: orig_slfo,
                    BACKPORTS_NAME: self.state.expected_rpms[BACKPORTS_NAME],
                })
                self.assertEqual(self.state.keys, orig_keys)
                self.assertEqual(self.state.committed["hello"], self.state.expected_sources["hello"])
                self.assertIn(f"seed: imported sources for {LEAP_NAME}/hello", output)
                self.assertEqual(self.state.downloads, [
                    rpm_route(BACKPORTS_NAME, "gcc"), rpm_route(BACKPORTS_NAME, "libgcc-compat"),
                    "/cdn/src/hello.src.rpm",
                ])
                self.assertEqual(self.state.writes, [
                    ("PUT", BACKPORTS + "/_config"),
                    ("PUT", REPOS[BACKPORTS_NAME] + "/base.cpio"),
                    ("PUT", LEAP + "/hello/_meta"),
                    ("PUT", LEAP + "/hello/hello.spec"),
                    ("PUT", LEAP + "/hello/patch & fix+.patch"),
                    ("POST", LEAP + "/hello"),
                ])

    def test_only_create_the_missing_home_signing_key(self):
        self.seed()
        self.state.keys = {LEAP: b"custom Leap key"}
        self.state.writes.clear()
        self.state.downloads.clear()
        output = self.seed()
        self.assertEqual(self.state.writes, [("POST", HOME)])
        self.assertEqual(self.state.downloads, [])
        self.assertIn(f"seed: created signing key for {HOME_NAME}\n", output)
        self.assertEqual(self.state.keys[LEAP], b"custom Leap key")

    def test_failed_preflight_stops_before_source_import(self):
        self.seed("pesign preflight failed", reports=["not a valid certificate"])
        self.assertEqual(self.state.writes, INITIAL_WRITES[:-2])
        self.assertEqual(self.state.committed, {})
        self.assertEqual(self.state.gate_probes, [])

    def test_seed_handles_inherited_and_global_keys_and_a_lost_response(self):
        for fallback in ("openSUSE:Leap", None):
            with self.subTest(fallback=fallback):
                self.reset_state()
                self.state.fallback_owner = fallback
                self.state.fallback_key = "B" * 40
                self.state.drop_create_response = True
                output = self.seed(reports=[MISSING_KEY, MISSING_KEY, MISSING_CERT, READY])
                self.assertIn(f"fingerprint={FINGERPRINT} certificate_sha256={DIGEST}", output)
                self.assertEqual(self.state.leap_create_attempts, 1)
                self.assertEqual(self.state.keyinfo_reads, 2)
                self.assertEqual(len(self.probe_objects()), 4)
                self.assertEqual(self.state.committed, self.state.expected_sources)

    def test_seed_stops_on_conflicting_lineage_ownership_or_permissions(self):
        for owner, status, second_report, error in (
            (LEAP_NAME, None, None, "_keyinfo ownership disagrees"),
            ("unrelated", None, None, "_keyinfo ownership disagrees"),
            (None, 403, None, "HTTP 403"),
            (None, None, READY, "key changed before createkey"),
        ):
            with self.subTest(owner=owner, status=status, second_report=second_report):
                self.reset_state()
                self.state.fallback_owner = owner
                if owner:
                    self.state.fallback_key = FINGERPRINT
                if status:
                    self.state.fail["GET", LEAP + "/_keyinfo"] = status
                self.seed(error, reports=[MISSING_KEY] + ([second_report] if second_report else []))
                self.assertEqual(self.state.writes, INITIAL_WRITES[:-2])
                self.assertEqual(self.state.leap_create_attempts, 0)
                self.assertEqual(self.state.committed, {})

    def test_seed_does_not_retry_unconfirmed_create(self):
        self.state.fail["POST", LEAP] = 503
        self.seed("not retrying", reports=[MISSING_KEY] * 3)
        self.assertEqual(len(self.probe_objects()), 3)
        self.assertEqual(self.state.leap_create_attempts, 1)
        self.assertEqual(self.state.writes, INITIAL_WRITES[:-2])
        self.assertNotIn(LEAP, self.state.keys)
        self.assertEqual(self.state.committed, {})

    def test_seed_rechecks_api_fingerprint_after_create(self):
        self.state.leap_fingerprint = "B" * 40
        self.seed("fingerprint disagrees after createkey")
        self.assertEqual(self.state.writes, INITIAL_WRITES[:-1])
        self.assertEqual(self.state.committed, {})

    def test_seed_does_not_rotate_existing_key_while_waiting_for_certificate(self):
        for reports, expected in (
            ([MISSING_CERT, READY], None),
            ([MISSING_CERT] * 7, "certificate backfill did not complete"),
            ([MISSING_CERT, READY | {"fingerprint": "B" * 40}], "key changed during pesign"),
        ):
            with self.subTest(expected=expected):
                self.reset_state()
                self.state.keys[LEAP] = b"existing Leap key"
                self.seed(expected, reports=reports)
                if expected is None:
                    self.assertEqual(self.state.committed, self.state.expected_sources)
                else:
                    self.assertEqual(self.state.writes, INITIAL_WRITES[:-2])
                    self.assertEqual(self.state.committed, {})
                self.assertEqual(len(self.probe_objects()), len(reports))
                self.assertEqual(self.state.leap_create_attempts, 0)
                self.assertEqual(self.state.keyinfo_reads, 0)
                self.assertEqual(self.state.keys[LEAP], b"existing Leap key")

    def test_read_only_candidate_probe_is_isolated_and_uses_rendered_image_and_config(self):
        self.preflight_fixtures([READY])
        probe = self.run_preflight(str(self.root / "dispatcher.json"), str(self.root / "dispatcher-config.json"))
        self.assertEqual(probe.returncode, 0, probe.stderr)
        self.assertEqual(json.loads(probe.stdout), READY)
        job, config = self.probe_objects()
        self.assertEqual(config["metadata"]["name"], job["metadata"]["name"])
        self.assertNotEqual(config["metadata"]["name"], "ubs-dispatcher-config")
        self.assertEqual(config["metadata"]["ownerReferences"][0]["uid"], "job-fixture-uid")
        self.assertEqual(config["data"], {"dispatcher.yaml": "database:\n  url: postgresql://fixture\n"})
        template = job["spec"]["template"]
        self.assertNotEqual(template["metadata"]["labels"]["app.kubernetes.io/component"], "dispatcher")
        pod = template["spec"]
        self.assertFalse(pod["automountServiceAccountToken"])
        self.assertEqual({volume["name"] for volume in pod["volumes"]}, {"config", "database"})
        self.assertEqual(pod["volumes"][0]["configMap"]["name"], config["metadata"]["name"])
        container, = pod["containers"]
        self.assertEqual(container["image"], "registry.example/ubs-backend:fixture")
        self.assertEqual(container["args"][-2:], ["--pesign-preflight", LEAP_NAME])
        self.assertEqual({mount["name"] for mount in container["volumeMounts"]}, {"config", "database"})

    def test_verify_probe_uses_verify_project_in_live_and_candidate_jobs(self):
        candidate = (str(self.root / "dispatcher.json"), str(self.root / "dispatcher-config.json"))
        for paths, kinds in (((), ["Job"]), (candidate, ["Job", "ConfigMap"])):
            with self.subTest(candidate=bool(paths)):
                self.preflight_fixtures([READY])
                probe = self.run_preflight("--verify", *paths)
                self.assertEqual(probe.returncode, 0, probe.stderr)
                self.assertEqual(json.loads(probe.stdout), READY)
                created = self.probe_objects()
                self.assertEqual([obj["kind"] for obj in created], kinds)
                container, = created[0]["spec"]["template"]["spec"]["containers"]
                self.assertEqual(container["command"], ["ubs-backend"])
                self.assertEqual(container["args"], [
                    "dispatcher", "--config", "/etc/ubs/dispatcher.yaml", "--pesign-preflight", VERIFY_NAME,
                ])

    def test_probe_rejects_unsupported_selection_without_creating_a_job(self):
        self.preflight_fixtures([READY])
        deployment = str(self.root / "dispatcher.json")
        config = str(self.root / "dispatcher-config.json")
        for options in (
            ("--unknown", deployment, config),
            (VERIFY_NAME, deployment, config),
            (deployment, "--verify"),
            (deployment, config, "--verify"),
            ("--verify", "--verify"),
            ("--verify", deployment),
            ("--verify", "--check-permissions"),
            ("--check-permissions", deployment),
        ):
            with self.subTest(options=options):
                probe = self.run_preflight(*options)
                self.assertNotEqual(probe.returncode, 0)
                self.assertEqual(probe.stdout, "")
                self.assertIn("usage:", probe.stderr)
                self.assertEqual(self.probe_objects(), [])

    def test_probe_hides_failed_or_malformed_report_and_checks_permissions_read_only(self):
        self.preflight_fixtures([READY, json.dumps(READY) + " " + json.dumps(MISSING_KEY), CLIENT_SECRET])
        unavailable = self.run_preflight(FAIL_JOB="true")
        self.assertNotEqual(unavailable.returncode, 0)
        self.assertEqual(unavailable.stdout, "")
        self.assertEqual(self.run_preflight().returncode, 0)
        for _ in range(2):
            malformed = self.run_preflight()
            self.assertNotEqual(malformed.returncode, 0)
            self.assertEqual(malformed.stdout, "")
            self.assertNotIn(CLIENT_SECRET, malformed.stderr)
        created = self.probe_objects()
        self.assertTrue(all(obj["kind"] == "Job" for obj in created))
        for job in created:
            container, = job["spec"]["template"]["spec"]["containers"]
            self.assertEqual(container["args"][-2:], ["--pesign-preflight", LEAP_NAME])
        allowed = self.run_preflight("--check-permissions")
        self.assertEqual(allowed.returncode, 0, allowed.stderr)
        denied = self.run_preflight("--check-permissions", DENIED_PERMISSION="--subresource=log")
        self.assertNotEqual(denied.returncode, 0)
        self.assertIn("pods --subresource=log", denied.stderr)
        self.assertEqual(self.probe_objects(), created)

    def test_non_404_home_signing_key_probe_errors_stop_before_source_import(self):
        for status in (403, 503):
            with self.subTest(status=status):
                self.reset_state()
                self.state.fail["GET", HOME + "/_pubkey"] = status
                self.seed(f"HTTP {status}")
                self.assertEqual(self.state.writes, INITIAL_WRITES[:-1])
                self.assertEqual(set(self.state.keys), {LEAP})
                self.assertEqual(self.state.committed, {})
                self.assertEqual(self.state.downloads, RPM_ROUTES)

                if status == 503:
                    self.state.writes.clear()
                    self.state.downloads.clear()
                    self.seed()
                    self.assertEqual(self.state.writes[0], ("POST", HOME))
                    self.assertEqual(set(self.state.keys), {HOME, LEAP})
                    self.assertTrue(all(route.startswith("/cdn/src/") for route in self.state.downloads))
                    self.assertEqual(self.state.committed, self.state.expected_sources)

    def test_resume_after_config_and_source_upload_interruptions(self):
        backports_config = ("PUT", BACKPORTS + "/_config")
        before_config = INITIAL_WRITES.index(backports_config)
        self.state.fail[backports_config] = 503
        self.seed("HTTP 503")
        self.assertEqual(self.state.writes, INITIAL_WRITES[:before_config])
        self.assertEqual(self.state.configs, {SLFO: PROJECT_CONFIGS[SLFO]})
        self.assertEqual(self.state.repos, {})

        self.state.fail["PUT", LEAP + "/glibc/patch & fix+.patch"] = 503
        self.state.writes.clear()
        self.seed("HTTP 503")
        self.assertEqual(self.state.writes, INITIAL_WRITES[before_config:] + PACKAGE_WRITES + BOOT_WRITES + [
            ("PUT", LEAP + "/glibc/glibc.spec"),
        ])
        self.assertEqual(self.state.configs, PROJECT_CONFIGS)
        self.assertEqual(set(self.state.staged["glibc"]), {"glibc.spec"})
        self.assertEqual(self.state.committed, {BOOT_PACKAGE: self.state.expected_sources[BOOT_PACKAGE]})

        self.state.writes.clear()
        self.seed()
        self.assertTrue(set(self.state.writes).isdisjoint(INITIAL_WRITES + PACKAGE_WRITES + BOOT_WRITES))
        self.assertEqual(self.state.committed, self.state.expected_sources)

    def test_successful_http_commit_negotiation_without_revision_is_failure(self):
        self.state.missing_blobs_for = "glibc"
        self.seed(f"commitfilelist did not commit {LEAP_NAME}/glibc")
        self.assertEqual(self.state.committed, {BOOT_PACKAGE: self.state.expected_sources[BOOT_PACKAGE]})

    def test_reject_non_success_statuses_and_redirects(self):
        before_slfo_import = INITIAL_WRITES.index(("PUT", REPOS[SLFO_NAME] + "/base.cpio"))
        before_backports_import = INITIAL_WRITES.index(("PUT", REPOS[BACKPORTS_NAME] + "/base.cpio"))
        cases = (
            ("POST", TOKEN_ENDPOINT, 302, 0),
            ("GET", SLFO + "/_meta", 302, 0),
            ("GET", SLFO + "/_meta", 403, 0),
            ("GET", SLFO + "/_meta", 500, 0),
            ("PUT", SLFO + "/_meta", 404, 0),
            ("GET", rpm_route(SLFO_NAME, "gcc"), 302, before_slfo_import),
            ("GET", rpm_route(SLFO_NAME, "gcc"), 404, before_slfo_import),
            ("GET", rpm_route(BACKPORTS_NAME, "libgcc-compat"), 302, before_backports_import),
            ("GET", rpm_route(BACKPORTS_NAME, "libgcc-compat"), 404, before_backports_import),
        )
        for method, path, status, before_failure in cases:
            with self.subTest(method=method, path=path, status=status):
                self.reset_state()
                self.state.fail[method, path] = status
                self.seed(f"HTTP {status}")
                self.assertEqual(self.state.writes, INITIAL_WRITES[:before_failure])

    def test_reject_mismatched_checksum_without_uploading_the_failed_batch(self):
        for owner, package, imported in (
            (SLFO_NAME, "libgcc", ()),
            (BACKPORTS_NAME, "libgcc-compat", (SLFO_NAME,)),
        ):
            with self.subTest(owner=owner):
                self.reset_state()
                route = rpm_route(owner, package)
                self.state.upstream[route] = b"wrong bytes"
                self.seed(f"sha256 mismatch for {route.removeprefix('/obs/')}")
                before_import = INITIAL_WRITES.index(("PUT", REPOS[owner] + "/base.cpio"))
                self.assertEqual(self.state.writes, INITIAL_WRITES[:before_import])
                self.assertEqual(self.state.repos, {prior: self.state.expected_rpms[prior] for prior in imported})
                self.assertEqual(self.state.downloads, RPM_ROUTES[:RPM_ROUTES.index(route) + 1])

    def test_reject_mismatched_source_checksum_before_upload(self):
        self.state.upstream["/cdn/src/glibc.src.rpm"] = b"wrong bytes"
        self.seed("sha256 mismatch for src/glibc.src.rpm")
        self.assertEqual(self.state.downloads, [*RPM_ROUTES, "/cdn/src/glibc.src.rpm"])
        self.assertEqual(self.state.writes, INITIAL_WRITES + PACKAGE_WRITES + BOOT_WRITES)

    def test_retry_after_obs_download_failure(self):
        self.state.fail["GET", rpm_route(BACKPORTS_NAME, "libgcc-compat")] = 503
        self.seed("HTTP 503")
        self.assertEqual(self.state.downloads, RPM_ROUTES)
        before_import = INITIAL_WRITES.index(("PUT", REPOS[BACKPORTS_NAME] + "/base.cpio"))
        self.assertEqual(self.state.writes, INITIAL_WRITES[:before_import])
        self.assertEqual(self.state.repos, {SLFO_NAME: self.state.expected_rpms[SLFO_NAME]})

        self.state.writes.clear()
        self.state.downloads.clear()
        self.seed()
        self.assertEqual([route for route in self.state.downloads if route.startswith("/obs/")], [
            rpm_route(BACKPORTS_NAME, "gcc"), rpm_route(BACKPORTS_NAME, "libgcc-compat"),
        ])
        remaining = INITIAL_WRITES[before_import:]
        self.assertEqual(self.state.writes[:len(remaining)], remaining)
        self.assertEqual(self.state.repos, self.state.expected_rpms)

    def test_reject_wrong_binary_owners_and_aliases_before_seed_writes(self):
        slfo_path = f"public{REPOS[SLFO_NAME]}/gcc.rpm"
        cases = (
            (LEAP_NAME, slfo_path, "invalid base.lock owner"),
            (HOME_NAME, slfo_path, "invalid base.lock owner"),
            (BOOTSTRAP_NAME, slfo_path, "invalid base.lock owner"),
            (BACKPORTS_NAME, slfo_path, "invalid base.lock OBS path"),
            (SLFO_NAME, slfo_path.replace("SUSE:SLFO:1.2", "SUSE:SLFO:1.3"), "invalid base.lock OBS path"),
            (SLFO_NAME, slfo_path.replace("x86_64", "aarch64"), "invalid base.lock OBS path"),
            (SLFO_NAME, slfo_path.replace("/gcc.rpm", "/../gcc.rpm"), "invalid base.lock OBS path"),
            (SLFO_NAME, slfo_path.replace("/gcc.rpm", "/other.rpm"), "invalid base.lock OBS path"),
            (SLFO_NAME, "distribution/leap/16.0/repo/oss/x86_64/gcc.rpm", "invalid base.lock OBS path"),
        )
        for owner, path, error in cases:
            with self.subTest(owner=owner, path=path):
                self.reset_state()
                with (self.root / "base.lock").open("a") as lock:
                    lock.write(f"{owner} gcc {path} {'0' * 64}\n")
                self.seed(error)
                self.assertEqual(self.state.writes, [])
                self.assertEqual(self.state.downloads, [])

    def test_reject_duplicate_binary_lock_for_same_owner_before_seed_writes(self):
        lock = self.root / "base.lock"
        first_entry = lock.read_text().splitlines()[2]
        with lock.open("a") as out:
            out.write(first_entry + "\n")
        self.seed(f"duplicate base.lock entry: {SLFO_NAME}/gcc")
        self.assertEqual(self.state.tokens, 0)
        self.assertEqual(self.state.writes, [])
        self.assertEqual(self.state.downloads, [])

    def test_reject_external_boot_rpm_before_source_seeding(self):
        for alias in (f"{BOOT_PACKAGE}.rpm", BOOT_RPM, f"{UPSTREAM_BOOT_PACKAGE}.rpm",
                      BOOT_RPM.replace(BOOT_PACKAGE, UPSTREAM_BOOT_PACKAGE)):
            with self.subTest(alias=alias):
                with (self.root / "base.lock").open("a") as lock:
                    lock.write(f"{SLFO_NAME} {alias.removesuffix('.rpm')} public{REPOS[SLFO_NAME]}/{alias} {'0' * 64}\n")
                self.seed("is a boot RPM and must not be imported from base.lock")
                self.assertEqual(self.state.writes, [])
                self.assertEqual(self.state.downloads, [])
                self.reset_state()

                self.state.repos[SLFO_NAME] = {alias: b"legacy external RPM"}
                self.seed("already contains an external boot RPM")
                self.assertEqual(self.state.repos, {SLFO_NAME: {alias: b"legacy external RPM"}})
                self.assertEqual(self.state.downloads, [])
                self.assertEqual(self.state.committed, {})
                self.reset_state()

    def test_reject_obs_paths_in_source_lock(self):
        (self.root / "sources.lock").write_text(
            f"glibc public{REPOS[SLFO_NAME]}/glibc.rpm {'0' * 64} glibc.spec\n"
        )
        self.seed("invalid locked CDN RPM path")
        self.assertEqual(self.state.downloads, RPM_ROUTES)
        self.assertEqual(self.state.writes, INITIAL_WRITES + PACKAGE_WRITES + BOOT_WRITES)

    def test_reject_invalid_bearer_header(self):
        self.state.invalid_token = True
        self.seed("invalid OIDC token response")
        self.assertEqual(self.state.writes, [])

    def test_missing_or_empty_secret_does_not_contact_issuer(self):
        secret = self.root / "client-secret"
        secret.unlink()
        for exists in (False, True):
            with self.subTest(secret_exists=exists):
                if exists:
                    secret.touch()
                self.seed("missing OIDC client secret file")
                self.assertEqual(self.state.tokens, 0)
                self.assertEqual(self.state.writes, [])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(add_help=False)
    parser.add_argument("--seed-image", help="run seed.sh inside this clean-deploy image")
    args, unittest_args = parser.parse_known_args()
    IMAGE = args.seed_image
    unittest.main(argv=[__file__, *unittest_args])
