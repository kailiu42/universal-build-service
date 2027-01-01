#!/usr/bin/env python3
"""Capture or replay independent SCC policy checks for an enrolled lab."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
from tempfile import NamedTemporaryFile, TemporaryDirectory
from threading import Barrier, BrokenBarrierError
from urllib.error import HTTPError
from urllib.parse import quote, urlsplit
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener
from xml.etree import ElementTree


DEFAULTS = {
    "mode": "legacy",
    "max_waves": 2,
    "on_limit": "held",
    "required_local_producers": [],
}
EVIDENCE_SCHEMA = 2
WIRE_KEYS = {"status", "etags", "content_type", "cache_control", "document"}
DOCUMENT_KEYS = {"revision", "effective_revision", "explicit", "effective"}
VALIDATOR = re.compile(r'"[\x21\x23-\x7e]+"')
SHA256 = re.compile(r"[a-f0-9]{64}")


class CheckError(Exception):
    pass


def require(condition, label):
    if not condition:
        raise CheckError(label)


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), allow_nan=False)


def equal(observed, expected, label):
    require(canonical(observed) == canonical(expected), label)


def matches(pattern, value):
    return isinstance(value, str) and pattern.fullmatch(value) is not None


def keys(value, expected, label):
    require(isinstance(value, dict) and value.keys() == expected, label)


def valid_project(project):
    keys(project, {"name", "repository", "arch"}, "project fields")
    require(
        all(isinstance(part, str) and re.fullmatch(r"[A-Za-z0-9_.:+-]+", part)
            and part not in {".", ".."} for part in project.values()),
        "invalid project target",
    )


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


class Live:
    def __init__(self, directory, cli_home, config):
        self.directory = directory
        self.cli_home = cli_home
        required = {
            "base_url", "storage_state", "ubsc", "ubsc_config", "owner_token_file",
            "viewer_token_file", "projects", "capability_hook",
        }
        require(isinstance(config, dict) and required <= config.keys(), "policy.json fields")
        origin = config["base_url"]
        require(isinstance(origin, str), "lab origin")
        url = urlsplit(origin)
        require(
            url.hostname and url.username is None and url.password is None
            and not url.query and not url.fragment and url.path in {"", "/"}
            and (url.scheme == "https" or
                 (url.scheme == "http" and url.hostname in {"127.0.0.1", "::1", "localhost"})),
            "require an HTTPS or loopback HTTP lab origin",
        )
        self.origin = origin.rstrip("/")
        self.projects = config["projects"]
        self.state = self.lab_file(config["storage_state"])
        self.ubsc = self.lab_file(config["ubsc"])
        self.config = self.lab_file(config["ubsc_config"])
        self.hook = self.lab_file(config["capability_hook"])
        self.tokens = {
            actor: self.lab_file(config[f"{actor}_token_file"]).read_text().strip()
            for actor in ("owner", "viewer")
        }
        require(
            all(re.fullmatch(r"[A-Za-z0-9._~+/-]+=*", token) for token in self.tokens.values())
            and self.tokens["owner"] != self.tokens["viewer"],
            "require distinct valid Bearer credentials",
        )
        self.must_restore = False

    def lab_file(self, name):
        require(isinstance(name, str) and name, "lab file path")
        path = self.directory / name
        require(path.is_file(), "missing lab input file")
        return path

    def request(self, actor, path, method="GET", explicit=None, if_match=None):
        headers = {"Authorization": f"Bearer {self.tokens[actor]}", "Cache-Control": "no-cache"}
        data = None
        if method == "PUT":
            headers["Content-Type"] = "application/json"
            data = canonical(explicit).encode()
        if if_match is not None:
            headers["If-Match"] = if_match
        request = Request(self.origin + path, data=data, method=method, headers=headers)
        opener = build_opener(ProxyHandler({}), NoRedirect())
        try:
            response = opener.open(request, timeout=15)
        except HTTPError as error:
            response = error
        with response:
            return response.code, response.headers, response.read()

    def api(self, name, method="GET", actor="owner", explicit=None, if_match=None):
        path = f"/ubs/v1/projects/{quote(name, safe='')}/scc-policy"
        status, headers, body = self.request(actor, path, method, explicit, if_match)
        response = {"status": status, "etags": headers.get_all("etag", [])}
        if status == 200:
            response.update(
                content_type=headers.get("content-type"),
                cache_control=headers.get("cache-control"),
                document=json.loads(body),
            )
        else:
            xml = ElementTree.fromstring(body)
            require(xml.tag == "status", "expected OBS status response")
            response["code"] = xml.get("code")
        return {
            "project": name, "method": method, "actor": actor, "explicit": explicit,
            "if_match": if_match, "response": response,
        }

    def metadata(self, name):
        status, _, body = self.request("owner", f"/source/{quote(name, safe='')}/_meta")
        require(status == 200, "project _meta read failed")
        root = ElementTree.fromstring(body)
        require(root.tag == "project" and root.get("name") == name, "unexpected _meta project")
        return {"status": status, "sha256": hashlib.sha256(body).hexdigest()}

    def cli(self, name, operation, options):
        env = {key: os.environ[key] for key in ("PATH", "SSL_CERT_FILE", "SSL_CERT_DIR")
               if key in os.environ}
        env.update(
            HOME=self.cli_home,
            XDG_STATE_HOME=str(Path(self.cli_home) / "state"),
            OSC_ACCESS_TOKEN=self.tokens["owner"],
        )
        result = subprocess.run(
            [self.ubsc, "--config", self.config, "--apiurl", self.origin, "scc-policy",
             operation, name, "--json", *options],
            cwd=self.cli_home, env=env, stdin=subprocess.DEVNULL,
            capture_output=True, timeout=30,
        )
        require(result.returncode == 0, "ubsc command failed")
        return {"operation": operation, "exit_code": result.returncode,
                "document": json.loads(result.stdout)}

    def browser(self, name, operation, explicit):
        result = subprocess.run(
            ["node", Path(__file__).with_name("policy-browser.mjs").resolve()],
            input=canonical({
                "base_url": self.origin, "storage_state": str(self.state), "project": name,
                "operation": operation, "explicit": explicit,
            }),
            text=True, cwd=self.directory, capture_output=True, timeout=100,
        )
        require(result.returncode == 0, "real browser settings capture failed")
        return json.loads(result.stdout)

    def capability(self, action):
        if action == "disable":
            self.must_restore = True
        result = subprocess.run(
            [self.hook, action], cwd=self.directory, stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=60,
        )
        require(result.returncode == 0, "reviewed capability hook failed")
        if action == "enable":
            self.must_restore = False
        return {"action": action, "exit_code": result.returncode}

    def restore(self):
        if self.must_restore:
            self.capability("enable")

    def concurrent(self, name, tag, candidates):
        start = Barrier(len(candidates), timeout=5)

        def put(explicit):
            start.wait()
            return self.api(name, "PUT", explicit=explicit, if_match=tag)

        with ThreadPoolExecutor(max_workers=len(candidates)) as pool:
            futures = [pool.submit(put, explicit) for explicit in candidates]
            return [future.result() for future in futures]


def wire(response, extra=frozenset()):
    keys(response, WIRE_KEYS | extra, "successful HTTP response fields")
    equal(response["status"], 200, "expected policy HTTP 200")
    require(response["content_type"] == "application/json", "expected policy JSON")
    require(response["cache_control"] == "private, no-store", "policy cache control")
    tags = response["etags"]
    require(isinstance(tags, list) and len(tags) == 1 and matches(VALIDATOR, tags[0]),
            "expected one strong policy ETag")
    body = response["document"]
    keys(body, DOCUMENT_KEYS, "policy document fields")
    return {**body, "etag": tags[0]}


def evolve(before, after, explicit):
    effective = DEFAULTS | explicit
    revision = before["revision"] + (explicit != before["explicit"]) if before else 0
    effective_revision = (
        revision if effective != before["effective"] else before["effective_revision"]
    ) if before else 0
    require(matches(VALIDATOR, after["etag"]), "invalid policy validator")
    equal(after, {
        "revision": revision, "effective_revision": effective_revision,
        "explicit": explicit, "effective": effective, "etag": after["etag"],
    }, "unexpected policy values or revisions")
    if before:
        require((after["etag"] == before["etag"]) == (revision == before["revision"]),
                "unexpected ETag transition")
    return after


def http_observation(entry, name, method, actor, explicit, tag):
    expected = {"project": name, "method": method, "actor": actor,
                "explicit": explicit, "if_match": tag}
    keys(entry, expected.keys() | {"response"}, "API observation fields")
    equal({key: entry[key] for key in expected}, expected, "unexpected API request")
    return entry["response"]


def rejected(response, status, code):
    equal(response, {"status": status, "etags": [], "code": code}, "unexpected API rejection")


class ProjectRun:
    def __init__(self, live, project, recorded):
        valid_project(project)
        self.live = live
        self.recorded = recorded
        self.result = {**project, "metadata": {}, "cases": []}
        self.name = project["name"]
        self.target = "/".join(project[key] for key in ("name", "repository", "arch"))
        self.current = None
        self.case = None
        self.recorded_observations = None

    def metadata(self, phase):
        if self.live:
            observed = self.live.metadata(self.name)
        else:
            observed = self.recorded["metadata"][phase]
        keys(observed, {"status", "sha256"}, "_meta observation")
        equal(observed["status"], 200, "expected _meta HTTP 200")
        require(matches(SHA256, observed["sha256"]), "expected _meta SHA-256")
        self.result["metadata"][phase] = observed
        if phase == "after":
            equal(observed, self.result["metadata"]["before"], "_meta changed")

    def observe(self, key, collect):
        require(key not in self.case["observed"], "duplicate observation")
        value = collect() if self.live else self.recorded_observations[key]
        self.case["observed"][key] = value
        return value

    def step(self, case_id, run):
        self.case = {"id": case_id, "before": self.current, "observed": {}}
        try:
            if not self.live:
                recorded_case = self.recorded["cases"][len(self.result["cases"])]
                equal(recorded_case["id"], case_id, "unexpected case id")
                self.recorded_observations = recorded_case["observed"]
            self.current = run()
            self.case["after"] = self.current
            self.result["cases"].append(self.case)
        except CheckError as error:
            raise CheckError(f"{case_id}: {error}") from None
        except (OSError, ValueError, KeyError, IndexError, TypeError, AttributeError,
                subprocess.SubprocessError, ElementTree.ParseError, BrokenBarrierError):
            raise CheckError(f"{case_id}: could not read the expected observation") from None

    def api(self, key, method="GET", actor="owner", explicit=None, tag=None, name=None):
        target = self.name if name is None else name
        entry = self.observe(key, lambda: self.live.api(target, method, actor, explicit, tag))
        return http_observation(entry, target, method, actor, explicit, tag)

    def read(self, expected):
        equal(wire(self.api("api_read")), expected, "independent API read disagrees")
        return expected

    def cli(self, operation, explicit=None, tag=None):
        options = []
        if tag is not None:
            options += ["--if-match", tag]
        for field, value in (explicit or {}).items():
            options += [f"--{field.replace('_', '-')}", value if isinstance(value, str) else canonical(value)]
        observed = self.observe(f"ubsc_{operation}", lambda: self.live.cli(self.name, operation, options))
        keys(observed, {"operation", "exit_code", "document"}, "ubsc observation fields")
        equal(observed["operation"], operation, "unexpected ubsc operation")
        equal(observed["exit_code"], 0, "ubsc command exit status")
        keys(observed["document"], DOCUMENT_KEYS | {"etag"}, "ubsc document fields")
        return observed["document"]

    def browser(self, operation, expected, explicit=None):
        observed = self.observe(
            f"browser_{operation}", lambda: self.live.browser(self.name, operation, explicit),
        )
        writing = operation != "read"
        fields = {"path", "read", "write"} if writing else {"path", "read"}
        keys(observed, fields, "settings page observation fields")
        equal(observed["path"], f"/projects/{self.name}/meta", "wrong settings page")
        read = observed["read"]
        equal(wire(read, {"shown"}), expected, "settings page's GET disagrees")
        equal(read["shown"], read["document"], "settings page did not display the GET values")
        if writing:
            write = observed["write"]
            after = wire(write, {"shown", "explicit", "if_match", "confirmed"})
            equal(write["if_match"], expected["etag"], "browser did not use the loaded ETag")
            equal(write["explicit"], explicit, "browser sent the wrong policy")
            equal(write["confirmed"], operation == "reset", "browser confirmation")
            equal(write["shown"], write["document"], "settings page did not display saved values")
            return after
        return expected

    def readers(self, expected, skip_browser=False):
        self.read(expected)
        equal(self.cli("show"), expected, "ubsc show disagrees")
        if not skip_browser:
            self.browser("read", expected)
        return expected

    def initial(self):
        def check():
            initial = evolve(None, wire(self.api("api_read")), {})
            equal(self.cli("show"), initial, "ubsc initial defaults disagree")
            return self.browser("read", initial)

        self.step("initial_defaults", check)

    def api_replace(self, explicit, all_readers=False):
        result = wire(self.api("api_write", "PUT", explicit=explicit, tag=self.current["etag"]))
        after = evolve(self.current, result, explicit)
        return self.readers(after) if all_readers else self.read(after)

    def cli_replace(self, operation, edit):
        result = self.cli(operation, edit, tag=self.current["etag"])
        explicit = self.current["explicit"] | edit if operation == "set" else {}
        return self.readers(evolve(self.current, result, explicit))

    def browser_replace(self, operation, explicit):
        result = self.browser(operation, self.current, explicit)
        return self.readers(evolve(self.current, result, explicit), skip_browser=True)

    def deny(self, status, code, explicit=None, tag=None, actor="owner", method="PUT"):
        rejected(self.api("rejected", method, actor, explicit, tag), status, code)
        return self.read(self.current)

    def permission(self, visible):
        if visible:
            observed = wire(self.api("viewer_read", actor="viewer"))
            equal(observed, self.current, "viewer cannot read the visible policy")
            return self.deny(403, "update_project_not_authorized", {"max_waves": 3},
                             self.current["etag"], "viewer")
        rejected(self.api("viewer_read", actor="viewer"), 404, "unknown_project")
        return self.deny(404, "unknown_project", {"max_waves": 3}, self.current["etag"], "viewer")

    def concurrent(self):
        options = [{"max_waves": 5}, {"max_waves": 6}]
        tag = self.current["etag"]
        entries = self.observe("competing_puts", lambda: self.live.concurrent(self.name, tag, options))
        require(isinstance(entries, list) and len(entries) == len(options), "two competing PUTs required")
        responses = [http_observation(entry, self.name, "PUT", "owner", explicit, tag)
                     for entry, explicit in zip(entries, options)]
        winners = [index for index, response in enumerate(responses) if response["status"] == 200]
        require(len(winners) == 1, "exactly one same-revision writer must win")
        winner = winners[0]
        rejected(responses[1 - winner], 412, "scc_policy_conflict")
        return self.readers(evolve(self.current, wire(responses[winner]), options[winner]))

    def hook(self, action):
        outcome = self.observe(f"hook_{action}", lambda: self.live.capability(action))
        equal(outcome, {"action": action, "exit_code": 0}, "capability hook did not succeed")

    def unavailable(self):
        self.hook("disable")
        for mode in ("observe", "bounded"):
            proposal = {"mode": mode, "max_waves": 11}
            response = self.api(f"denied_{mode}", "PUT", explicit=proposal, tag=self.current["etag"])
            rejected(response, 409, "scc_capability_unavailable")
        return self.readers(self.current)

    def recover(self):
        self.hook("enable")
        return self.api_replace({"mode": "observe"}, all_readers=True)

    def exercise(self, visible):
        self.step("access", lambda: self.permission(visible))
        self.step("wave_0", lambda: self.deny(400, "invalid_scc_policy", {"max_waves": 0}, self.current["etag"]))
        self.step("wave_17", lambda: self.deny(400, "invalid_scc_policy", {"max_waves": 17}, self.current["etag"]))
        self.step("missing_if_match", lambda: self.deny(428, "precondition_required", {"max_waves": 1}))
        stale = self.current["etag"]
        pinned = {**DEFAULTS}
        self.step("api_explicit_defaults", lambda: self.api_replace(pinned, all_readers=True))
        self.step("api_idempotent", lambda: self.api_replace(pinned))
        self.step("stale_if_match", lambda: self.deny(412, "scc_policy_conflict", {}, stale))

        configured = {
            "mode": "observe", "max_waves": 1, "on_limit": "discard",
            "required_local_producers": [{"target": self.target, "producer": "scc-producer"}],
        }
        self.step("api_set", lambda: self.api_replace(configured, all_readers=True))
        self.step("api_reset", lambda: self.api_replace({}, all_readers=True))
        self.step("ubsc_set", lambda: self.cli_replace("set", configured))
        self.step("ubsc_partial_set", lambda: self.cli_replace("set", {"max_waves": 16}))
        self.step("ubsc_clear_producers", lambda: self.cli_replace("set", {"required_local_producers": []}))
        self.step("ubsc_reset", lambda: self.cli_replace("reset", {}))
        browser_config = configured | {"mode": "bounded", "max_waves": 16}
        self.step("browser_set", lambda: self.browser_replace("set", browser_config))
        browser_clear = browser_config | {"required_local_producers": []}
        self.step("browser_clear_producers", lambda: self.browser_replace("set", browser_clear))
        self.step("browser_reset", lambda: self.browser_replace("reset", {}))
        self.step("concurrent_if_match", self.concurrent)
        self.step("concurrent_reset", lambda: self.api_replace({}, all_readers=True))
        if visible:
            self.step("capability_active", lambda: self.api_replace({"mode": "bounded"}))
            self.step("capability_disabled", self.unavailable)
            self.step("capability_disabled_noop", lambda: self.api_replace({"mode": "bounded"}))
            self.step("capability_disabled_reset", lambda: self.api_replace({}, all_readers=True))
            self.step("capability_recovered_observe", self.recover)
            self.step("capability_recovered_bounded", lambda: self.api_replace({"mode": "bounded"}, all_readers=True))
            self.step("capability_reset", lambda: self.api_replace({}, all_readers=True))

    def isolation(self, other):
        def check():
            equal(wire(self.api("other_project_read", name=other.name)), other.current,
                  "other project changed")
            return self.read(self.current)

        self.step("project_isolation", check)


def suite(projects, live=None, evidence=None):
    require(isinstance(projects, list) and len(projects) == 2, "require two projects")
    visible, hidden = [
        ProjectRun(live, project, None if live else evidence["projects"][index])
        for index, project in enumerate(projects)
    ]
    require(visible.name != hidden.name, "require distinct project names")
    for project in (visible, hidden):
        project.metadata("before")
        project.initial()
    for project, other, is_visible in ((visible, hidden, True), (hidden, visible, False)):
        project.exercise(is_visible)
        project.isolation(other)
    used = set()
    for project in (visible, hidden):
        project.metadata("after")
        validators = {case["after"]["revision"]: case["after"]["etag"] for case in project.result["cases"]}
        distinct = set(validators.values())
        require(len(distinct) == len(validators) and distinct.isdisjoint(used),
                "reused validator across policy revisions or projects")
        used.update(distinct)
    result = {"schema": EVIDENCE_SCHEMA, "projects": [visible.result, hidden.result]}
    if not live:
        equal(evidence, result, "unexpected or missing policy evidence")
    return result


def write_private(path, evidence):
    temp = None
    try:
        with NamedTemporaryFile(mode="w", encoding="utf-8", dir=path.parent, delete=False) as output:
            temp = Path(output.name)
            output.write(canonical(evidence) + "\n")
        temp.replace(path)
    finally:
        if temp is not None:
            temp.unlink(missing_ok=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("lab_dir", type=Path, nargs="?")
    parser.add_argument("output", type=Path, nargs="?")
    parser.add_argument("--replay", type=Path, metavar="OUTPUT")
    args = parser.parse_args()
    if args.replay is not None:
        if args.lab_dir is not None or args.output is not None:
            parser.error("use --replay OUTPUT without capture arguments")
        evidence = json.loads(args.replay.read_bytes())
        keys(evidence, {"schema", "projects"}, "policy evidence fields")
        equal(evidence["schema"], EVIDENCE_SCHEMA, "unsupported policy evidence schema")
        observed = evidence["projects"]
        require(isinstance(observed, list) and len(observed) == 2, "require two recorded projects")
        projects = [{key: project[key] for key in ("name", "repository", "arch")} for project in observed]
        suite(projects, evidence=evidence)
    else:
        if args.lab_dir is None or args.output is None:
            parser.error("capture requires LAB_DIR OUTPUT")
        directory = args.lab_dir.resolve()
        with TemporaryDirectory(prefix="scc-policy-ubsc-") as cli_home:
            live = Live(directory, cli_home, json.loads((directory / "policy.json").read_bytes()))
            try:
                evidence = suite(live.projects, live=live)
            finally:
                live.restore()
        write_private(args.output, evidence)


if __name__ == "__main__":
    try:
        main()
    except CheckError as error:
        sys.exit(f"SCC policy: {error}")
    except (OSError, ValueError, KeyError, IndexError, TypeError, AttributeError,
            subprocess.SubprocessError, ElementTree.ParseError):
        sys.exit("SCC policy: invalid lab input, observation, or evidence")
