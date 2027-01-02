# SPDX-License-Identifier: GPL-2.0-only
"""Exercise the real pinned BitBake in an isolated OCI executor."""

from contextlib import contextmanager
import hashlib
from graphlib import TopologicalSorter
import json
import os
from pathlib import Path
import re
import shutil
from socketserver import StreamRequestHandler, UnixStreamServer
import subprocess
import sys
from threading import Thread

from source_contract import authenticated_archive_contract, source_contract


HERE = Path(__file__).resolve().parent


class ProgressHandler(StreamRequestHandler):
    def handle(self):
        self.server.frames.extend(self.rfile)


@contextmanager
def unix_server(directory, name, handler):
    # Bind a relative address so a long checkout path cannot exceed sun_path.
    cwd = Path.cwd()
    try:
        os.chdir(directory)
        server = UnixStreamServer(name, handler)
    finally:
        os.chdir(cwd)
    with server:
        server.frames = []
        serve = Thread(target=server.serve_forever, kwargs={"poll_interval": 0.05})
        serve.start()
        try:
            yield server.frames
        finally:
            server.shutdown()
            serve.join()


def assert_build_phases(log, exit_code, artifacts="ok"):
    def record(event, phase, source="yocto-runner"):
        return f"[ubs-phase] event={event} phase={phase} source={source} format=yocto"

    phases = re.findall(r"^\[ubs-phase\].*$", log, re.M)
    assert [re.sub(r" duration_ms=[0-9]+", "", line.partition(" msg=")[0])
            for line in phases] == [
        record("start", "buildroot_init"),
        record("end", "buildroot_init") + " status=ok",
        record("start", "package_build", "bitbake") + ' command="bitbake -k --write-log"',
        record("end", "package_build", "bitbake")
        + f" status={'failed' if exit_code else 'ok'} exit_code={exit_code}",
        record("start", "post_check"),
        record("end", "post_check") + " status=ok",
        record("start", "artifacts_collect"),
        record("end", "artifacts_collect") + f" status={artifacts}",
    ], phases
    build_output = log[log.index(phases[2]):log.index(phases[3])]
    assert "Tasks Summary:" in build_output, build_output


class Contract:
    def __init__(self, image, scratch, mirror, bitbake_commit):
        self.image = image
        self.scratch = scratch
        self.mirror = mirror
        self.cache = scratch / "parse-cache"
        self.cache.mkdir()
        self.request = {
            "schema_version": 1,
            "bitbake_commit": bitbake_commit,
            "machine": "qemux86-64",
            "layers": [{"project": "Test:Layer", "mount": "test", "subdir": "."}],
            "cache": {"parse": True},
            "local_conf": ('require conf/multilib.conf\nMULTILIBS = "multilib:lib32"\n'
                           'DEFAULTTUNE:virtclass-multilib-lib32 = "x86"\n'
                           'INHERIT += "ubs-parse-probe"\n'),
            "targets": ["ubs-parent:ubs_report", "ubs-leaf-native:ubs_report",
                        "lib32-ubs-leaf:ubs_report", "ubs-skip"],
            "jobs": 2,
        }

    def invoke(self, name, layer, mode="plan", error=None, mirror=None, previous_dir=None,
               socket_dir=None, sstate=None, seed=None, mount_bitbake=True, timeout=180,
               https_fixture=None, **overrides):
        work = self.scratch / name
        work.mkdir()
        if seed is not None:
            (work / "cache-seed.json").write_text(json.dumps(seed), encoding="utf-8")
        request = self.request | overrides
        if mode != "plan" and "cache" not in overrides:
            request["cache"] = {}
        if mode == "build":
            request.setdefault("check_policy", {"project_enabled": True, "overrides": []})
        command = [
            "podman", "run", "--rm", "-i", "--pull=never", "--network=none",
            "--read-only", "--cap-drop=ALL",
            "--security-opt=no-new-privileges", "--userns=keep-id:uid=1000,gid=1000",
            "--env=UBS_PODMAN_WORKSPACE=1",
            "--user=1000:1000", "-v", f"{work}:/ubs/work:rw",
            "-v", f"{layer}:/ubs/layers/test:ro",
            "-v", f"{self.cache}:/ubs/parse-cache:rw",
            "-v", f"{mirror if mirror is not None else self.mirror}:/ubs/downloads:ro",
        ]
        if previous_dir is not None:
            command += ["-v", f"{previous_dir}:/ubs/previous:ro"]
        if socket_dir is not None:
            command += ["-v", f"{socket_dir}:/ubs/sockets:ro"]
        if sstate is not None:
            command += ["-v", f"{self.scratch / sstate / 'sstate-cache'}:/ubs/sstate-mirror:ro"]
        if mount_bitbake:
            command += ["-v", f"{self.scratch / 'bitbake'}:/ubs/bitbake:ro"]
        if https_fixture:
            cert, grants = https_fixture
            command += [
                "--entrypoint=/usr/bin/python3",
                "-v", f"{cert}:/ubs/previous:ro",
                "-v", f"{cert / 'cert.pem'}:/etc/ssl/certs/ca-certificates.crt:ro",
                "-v", f"{grants}:/ubs/source-auth:ro",
                self.image, "/ubs/layers/test/https_fixture.py",
            ]
        else:
            command += [self.image, mode]
        log_path = work / "runner.log"
        try:
            with log_path.open("wb") as log:
                result = subprocess.run(command, input=json.dumps(request).encode(),
                                        stdout=subprocess.PIPE, stderr=log, timeout=timeout)
        except subprocess.TimeoutExpired as error:
            raise AssertionError(
                f"{name}: runner exceeded {timeout}s\n{log_path.read_text(errors='replace')}"
            ) from error
        log = log_path.read_text(errors="replace")
        if error is not None:
            if result.returncode == 0 or result.stdout or not re.search(error, log, re.I):
                raise AssertionError(f"{name}: expected clean failure matching {error!r}\n{log}")
            print(f"{name}: expected rejection", flush=True)
            return None, log
        if result.returncode != 0:
            raise AssertionError(f"{name}: runner exited {result.returncode}\n{log}")
        subprocess.run([self.scratch / "validate-wire", mode], input=result.stdout, check=True)
        print(f"{name}: report decoded", flush=True)
        return json.loads(result.stdout), log

    def snapshot(self, src, name):
        return shutil.copytree(src, self.scratch / name, copy_function=os.link)

    def execute(self):
        layer = self.snapshot(HERE / "meta-ubs-test", "layer-original")
        self.request["layers"][0]["commit"] = "a" * 40
        socket_dir = self.scratch / "plan-sockets"
        socket_dir.mkdir()
        with unix_server(socket_dir, "progress", ProgressHandler) as records:
            baseline, _ = self.invoke("cold", layer, socket_dir=socket_dir)
        assert not records, records
        units = keyed(baseline)
        assert units.keys() >= {"ubs-leaf", "ubs-parent", "ubs-leaf:native", "ubs-leaf:lib32"}, units
        assert "ubs-leaf" in units["ubs-parent"]["dependencies"]
        assert baseline["skipped_targets"]["ubs-skip"]["kind"] == "excluded"

        edited = self.snapshot(layer, "layer-edited")
        leaf = edited / "recipes-test/leaf/ubs-leaf.bb"
        old = leaf.read_text()
        leaf.unlink()
        leaf.write_text(old.replace('"hello"', '"changed"', 1))
        changed, log = self.invoke("leaf-changed", edited)
        assert re.search(r"\b[1-9]\d* cached,\s*1 parsed\b", log), log
        # The event is emitted for all finalizations, including any explicit
        # parseRecipeFile calls after the dependency graph was generated.
        parses = (self.scratch / "leaf-changed/recipe-parses").read_text().splitlines()
        assert parses and all(name.endswith("/ubs-leaf.bb") for name in parses), parses
        assert signatures(changed)["ubs-leaf"] != signatures(baseline)["ubs-leaf"]
        assert signatures(changed)["ubs-parent"] != signatures(baseline)["ubs-parent"]

        previous_dir = self.scratch / "cold/tmp/ubs-sigdata"
        sigdata = {item["unit"]: {
            path.stem: str(path.relative_to(previous_dir))
            for path in (previous_dir / item["unit"]).glob("*.sigdata")
        } for item in baseline["units"]}
        previous = {"units": baseline["units"], "layers": self.request["layers"], "sigdata": sigdata}
        layers = [self.request["layers"][0] | {"commit": "b" * 40}]
        attributed, _ = self.invoke("attributed", edited, previous=previous,
                                    previous_dir=previous_dir, layers=layers)
        cause = keyed(attributed)["ubs-leaf"]["reason"]
        assert {"kind": "variable", "name": "UBS_TEST_GREETING"} in cause["direct"], cause
        assert cause["origin"] == {"kind": "layer_commit", "layer": "Test:Layer",
                                   "commit": "b" * 40}, cause

        extra = edited / "recipes-test/leaf/ubs-leaf.bbappend"
        extra.write_text('UBS_TEST_GREETING:append = " appended"\n')
        appended, _ = self.invoke("append-added", edited)
        assert keyed(appended)["ubs-leaf"]["appends"] == [
            {"layer": "Test:Layer", "path": "recipes-test/leaf/ubs-leaf.bbappend"}
        ]
        assert signatures(appended)["ubs-leaf"] != signatures(changed)["ubs-leaf"]
        extra.unlink()
        removed, _ = self.invoke("append-removed", edited)
        assert signatures(removed) == signatures(changed)
        higher, _ = self.invoke("more-jobs", edited, jobs=16)
        assert signatures(changed) == signatures(higher), "changing concurrency changed signatures"
        extra = edited / "recipes-test/leaf/ubs-dangling.bbappend"
        extra.write_text('UBS_TEST_GREETING = "dangling"\n')
        self.invoke("dangling", edited, error=r"no recipes .*ubs-dangling|ubs-dangling\.bbappend")
        extra.unlink()

        self.invoke("managed-override", layer, error=r"UBS-managed.*BB_NO_NETWORK",
                    local_conf=self.request["local_conf"] + 'BB_NO_NETWORK = "0"\n')
        self.invoke("concurrency-in-signature", layer,
                    error=r"ubs-threads.*do_ubs_report.*BB_NUMBER_THREADS",
                    targets=["ubs-threads:ubs_report"])
        self.invoke("parallel-in-signature", layer,
                    error=r"ubs-threads.*do_ubs_parallel.*PARALLEL_MAKE",
                    local_conf=self.request["local_conf"] +
                    'BB_BASEHASH_IGNORE_VARS:remove = "PARALLEL_MAKE"\n',
                    targets=["ubs-threads:ubs_parallel"])
        self.invoke("excluded-immediate-input", layer,
                    targets=["ubs-threads:ubs_immediate_excluded"])
        self.invoke("immediate-parallel-input", layer,
                    error=r"ubs-threads.*do_ubs_immediate:.*PARALLEL_MAKE",
                    targets=["ubs-threads:ubs_immediate"])
        self.invoke("immediate-threads-input", layer,
                    error=r"ubs-threads.*do_ubs_immediate_threads:.*BB_NUMBER_THREADS",
                    targets=["ubs-threads:ubs_immediate_threads"])
        self.invoke("invalid-version", layer, error=r"schema_version", schema_version=2)
        _, log = self.invoke("missing-bitbake", layer, error=r"mount the selected BitBake",
                             mount_bitbake=False)
        assert re.search(r"^\[ubs-phase\] event=end phase=buildroot_init source=yocto-runner "
                         r"format=yocto status=failed duration_ms=[0-9]+$", log, re.M), log
        self.invoke("wrong-bitbake", layer, error=r"does not match bitbake_commit",
                    bitbake_commit="0" * 40)
        self.invoke("invalid-path", layer, error=r"layer subdir",
                    layers=[{"project": "Test:Layer", "mount": "test", "subdir": "../etc"}])
        bad = self.scratch / "empty-mirror"
        bad.mkdir()
        self.invoke("missing-uninative", layer, "build", mirror=bad, error=r"uninative",
                    targets=["ubs-leaf:ubs_report"])
        corrupt = self.scratch / "corrupt-mirror"
        corrupt.mkdir()
        for seed in self.mirror.glob("uninative/*/*.tar.xz"):
            invalid = corrupt / seed.relative_to(self.mirror)
            invalid.parent.mkdir(parents=True, exist_ok=True)
            invalid.write_bytes(b"not a tarball")
        self.invoke("corrupt-uninative", layer, "build", mirror=corrupt,
                    error=r"uninative SHA256 mismatch",
                    targets=["ubs-leaf:ubs_report"])

        socket_dir = self.scratch / "build-sockets"
        socket_dir.mkdir()
        with unix_server(socket_dir, "progress", ProgressHandler) as records:
            built, log = self.invoke(
                "partial", layer, "build", socket_dir=socket_dir,
                targets=[f"ubs-{name}:ubs_report" for name in ("leaf", "leaf-native", "fail", "blocked")],
                units=["ubs-leaf:native", "ubs-fail", "ubs-blocked"],
            )
        # invoke requires a zero runner status and validates JSON from stdout.
        # BitBake's separate, nonzero exit belongs only to the stderr phase.
        assert_build_phases(log, exit_code=1)
        statuses = {unit["unit"]: unit["status"]["code"] for unit in built["units"]}
        assert statuses == {"ubs-leaf:native": "succeeded", "ubs-fail": "failed",
                            "ubs-blocked": "blocked"}, statuses
        progress = [json.loads(line) for line in records]
        assert all(frame["unit"] in statuses for frame in progress), progress
        assert [frame["completed"] for frame in progress if frame["unit"] == "ubs-leaf:native"] == [
            0, 1,
        ], progress
        assert all(frame["total"] == 1 for frame in progress), progress
        assert all(frame["completed"] == 0 for frame in progress
                   if frame["unit"] in {"ubs-fail", "ubs-blocked"}), progress
        logs = self.scratch / "partial/logs"
        assert {path.name for path in logs.iterdir()} == {"ubs-leaf:native.log", "ubs-fail.log"}
        assert b"contract test failure" in (logs / "ubs-fail.log").read_bytes()
        self.image_build(layer)

        self.cache_contract(layer)
        self.private_pr(layer)
        self.native_pair(layer)
        self.check_policy(layer)
        self.check_dependency_receipts(layer)
        _, log = self.invoke("unowned", layer, "build", targets=["ubs-unowned:ubs_report"],
                             error=r"unattributed|unowned|ownership|not-in-a-manifest")
        assert_build_phases(log, exit_code=0, artifacts="failed")

        self.autorev(layer)
        source_contract(self, layer)
        self.spdx_image_and_sdk(layer)

    def cache_contract(self, layer):
        deployed, _ = self.invoke(
            "deploy", layer, "build", targets=["ubs-fail:ubs_report", "ubs-deploy:deploy"],
            units=["ubs-fail", "ubs-deploy"],
        )
        [artifact] = deployed["artifacts"]
        payload = (self.scratch / "deploy/artifacts" / artifact["path"]).read_bytes()
        assert artifact["unit"] == "ubs-deploy" and payload == b"deploy payload\n"
        assert artifact["size"] == len(payload) and artifact["sha256"] == hashlib.sha256(payload).hexdigest()
        self.restore_sstate(layer, deployed)

    def image_build(self, layer):
        partial, _ = self.invoke(
            "image-rootfs-partial", layer, "build", local_conf="",
            targets=["ubs-image:rootfs", "ubs-nostamp:ubs_report",
                     "ubs-fail:ubs_report", "ubs-blocked:ubs_report"],
        )
        units = {item["unit"]: item["status"] for item in partial["units"]}
        assert {unit: status["code"] for unit, status in units.items()} == {
            "ubs-image": "succeeded", "ubs-nostamp": "succeeded",
            "ubs-fail": "failed", "ubs-blocked": "blocked",
        }, units
        assert units["ubs-blocked"]["dependency"] == "ubs-fail"
        hash_file = self.scratch / "image-rootfs-partial/nostamp-unihash"
        task_hash = hash_file.read_text().strip()
        signature = hashlib.sha256(json.dumps([["do_ubs_report", task_hash]],
                                              separators=(",", ":")).encode()).hexdigest()
        assert units["ubs-nostamp"]["actual_signature"] == signature, units["ubs-nostamp"]
        assert {(artifact["unit"], Path(artifact["path"]).name)
                for artifact in partial["artifacts"]} == {
            ("ubs-image", "license.manifest"), ("ubs-image", "package.manifest"),
        }, partial
        complete, log = self.invoke("image-complete", layer, "build", local_conf="",
                                    targets=["ubs-image:populate_lic_deploy"])
        assert_build_phases(log, exit_code=0)
        assert all(unit["status"]["code"] == "succeeded" for unit in complete["units"]), complete
        names = {Path(artifact["path"]).name for artifact in complete["artifacts"]}
        assert names >= {"license.manifest", "package.manifest", "image_license.manifest"}, names
        assert any(name.endswith(".elf") for name in names), names

    def native_pair(self, layer):
        targets = ["ubs-tool-native:deploy"]
        first, _ = self.invoke("native-first", layer, "build", targets=targets)
        second, _ = self.invoke("native-second", layer, "build", targets=targets, jobs=8)
        assert first["artifacts"] == second["artifacts"], (first, second)
        [artifact] = first["artifacts"]
        path = artifact["path"]
        assert Path(path).name == "ubs-native-probe", artifact
        for name in ("native-first", "native-second"):
            binary = self.scratch / name / "artifacts" / path
            dynamic = subprocess.check_output(["readelf", "-d", binary], text=True)
            runpath = re.search(r"\(RUNPATH\).*\[([^]]+)\]", dynamic)
            assert runpath and runpath[1].startswith("/ubs/work/tmp/"), dynamic
            if name == "native-first":
                expected = runpath[1]
            else:
                assert runpath[1] == expected, (runpath[1], expected)
        delta = json.loads((self.scratch / "native-first/cache-delta.json").read_text())
        hashes = [{key: row[key] for key in ("method", "taskhash", "unihash", "outhash")}
                  for row in delta["hashes"] if row["kind"] == "output"]
        assert hashes and not delta["pr"], delta
        warm, _ = self.invoke("native-cache-plan", layer, targets=targets, sstate="native-first",
                              seed={"schema_version": 1, "hashes": hashes})
        unit = keyed(warm)["ubs-tool:native"]
        assert "do_deploy" not in unit.get("missing_sstate", ()), unit
        entry = unit["sstate"]["do_deploy"]
        assert (self.scratch / "native-first/sstate-cache" / entry["path"]).is_file(), entry
        assert any(all(row[k] == entry[k] for k in ("method", "taskhash", "unihash"))
                   for row in hashes), (entry, hashes)

    def restore_sstate(self, layer, cold):
        expected = {"ubs-deploy": "succeeded", "ubs-fail": "failed"}
        assert {unit: item["status"]["code"] for unit, item in keyed(cold).items()} == expected, cold
        delta = json.loads((self.scratch / "deploy/cache-delta.json").read_text())
        hashes = [{k: row[k] for k in ("method", "taskhash", "unihash", "outhash") if k in row}
                  for row in delta["hashes"]]
        assert any("outhash" in row for row in hashes) and not delta["pr"], delta
        socket_dir = self.scratch / "sstate-progress"
        socket_dir.mkdir()
        with unix_server(socket_dir, "progress", ProgressHandler) as records:
            warm, log = self.invoke("sstate-restored", layer, "build", socket_dir=socket_dir,
                                    sstate="deploy", targets=["ubs-fail:ubs_report", "ubs-deploy:deploy"],
                                    units=["ubs-fail", "ubs-deploy"],
                                    seed={"schema_version": 1, "hashes": hashes})
        assert re.search(r"ubs-deploy.*do_deploy_setscene.*Succeeded", log), log
        assert warm["artifacts"] == cold["artifacts"], warm
        assert {unit: item["status"]["code"] for unit, item in keyed(warm).items()} == expected, warm
        refreshed = json.loads((self.scratch / "sstate-restored/cache-delta.json").read_text())
        assert not refreshed["pr"], refreshed
        assert not any(
            {key: value for key, value in row.items() if key not in {"kind", "source"}} in hashes
            for row in refreshed["hashes"]
        ), refreshed
        progress = [frame for line in records if (frame := json.loads(line))["unit"] == "ubs-deploy"]
        assert progress[-1]["unit"] == "ubs-deploy", progress
        assert progress[-1]["completed"] == progress[-1]["total"] > 0, progress
        path = self.scratch / "sstate-restored/logs/ubs-deploy.log"
        assert b"[do_deploy] setscene completed\n" in path.read_bytes()

    def private_pr(self, layer):
        layer = self.snapshot(layer, "private-pr-layer")
        (layer / "recipes-test/leaf/ubs-fail.bbappend").write_text(
            'PACKAGES = ""\n'
            'python () {\n'
            '    for task in tuple(d.getVar("__BBTASKS", False) or []):\n'
            '        if task != "do_ubs_report":\n'
            '            bb.build.deltask(task, d)\n'
            '}\n'
        )
        targets = ["ubs-pr-cache:packagedata", "ubs-fail:ubs_report"]
        conf = 'BBMASK += "/opt/ubs/oe-core/meta/recipes-"\n'
        plan, _ = self.invoke("pr-plan", layer, targets=targets, local_conf=conf)
        [series] = keyed(plan)["ubs-pr-cache"]["pr_series"]
        current = None
        for name, value in (("pr-cold", 0), ("pr-warm", 2)):
            seed = {"schema_version": 1, "hashes": [], "pr": [series | {"current": current}]}
            report, log = self.invoke(name, layer, "build", targets=targets, seed=seed, local_conf=conf)
            assert {unit: item["status"]["code"] for unit, item in keyed(report).items()} == {
                "ubs-pr-cache": "succeeded", "ubs-fail": "failed",
            }, (report, log)
            delta = json.loads((self.scratch / name / "cache-delta.json").read_text())
            first = {"checksum": "a" * 64, "value": value}
            second = {"checksum": "b" * 64, "value": value + 1}
            assert delta["pr"] == [
                series | {"expected": current, "append": first},
                series | {"expected": first, "append": None},
                series | {"expected": first, "append": second},
                series | {"expected": second, "append": None},
            ], delta
            current = delta["pr"][-2]["append"]

    def check_dependency_receipts(self, layer):
        root, dependency = "ubs-check-root", "ubs-check-dependency"
        args = dict(check_policy={"project_enabled": False, "overrides": []},
                    targets=[f"{root}:ubs_report"], units=[root])
        marker = f"UBS check policy: [{dependency}:do_check]"
        cold, log = self.invoke("check-dependency-cold", layer, "build", **args)
        assert f"{marker} skipped_by_policy" in log, log
        warm, log = self.invoke("check-dependency-warm", layer, "build", **args,
                                sstate="check-dependency-cold")
        assert f"{marker} covered by setscene" in log and f"{marker} skipped_by_policy" not in log, log
        for report in (cold, warm):
            assert {unit: item["status"]["code"] for unit, item in keyed(report).items()} == {
                root: "succeeded",
            }, report
        assert cold == warm, (cold, warm)

    def check_policy(self, layer):
        target, native = "ubs-check", "ubs-check:native"
        args = {
            "units": [target, native],
            "local_conf": self.request["local_conf"] + '\nPACKAGE_CLASSES = "package_deb"\n',
            "targets": ["virtual/ubs-check:ubs_report", "ubs-check:package_qa",
                        "ubs-check:ubs_ptest_archive", "ubs-check-native:ubs_report"],
        }
        binding = {"layer": "Test:Layer", "recipe_path": "recipes-test/leaf/ubs-check.bb"}
        excluded = {"project_enabled": True, "overrides": [binding | {"enabled": False}]}
        reenabled = {"project_enabled": False, "overrides": [binding | {"enabled": True}]}
        unrelated = {"project_enabled": True, "overrides": [
            binding | {"layer": "Test:Other", "enabled": False},
            binding | {"recipe_path": "recipes-test/other/ubs-check.bb", "enabled": False},
        ]}
        self.invoke("check-explicit-conflict", layer, "build", check_policy=excluded,
                    targets=["virtual/ubs-check:check"],
                    error=r"conflicts with explicitly requested ubs-check:do_check")

        producer = "ubs-check-artifact"
        artifact_args = {"targets": [f"{producer}:deploy"], "units": [producer]}
        report, _ = self.invoke("check-artifact-enabled", layer, "build", **artifact_args)
        assert keyed(report)[producer]["status"]["code"] == "succeeded", report
        [artifact] = report["artifacts"]
        assert artifact["unit"] == producer, artifact
        path = self.scratch / "check-artifact-enabled/artifacts" / artifact["path"]
        assert path.name == "ubs-check-artifact.txt", artifact
        assert path.read_bytes() == b"check-generated deployment\n", artifact
        # Native noexec alone succeeds while dropping the deployment. The
        # policy must reject it instead of accepting this incomplete report.
        missing, _ = self.invoke(
            "check-artifact-noexec", layer, "build", **artifact_args,
            local_conf=self.request["local_conf"] + 'do_check[noexec] = "1"\n',
        )
        assert keyed(missing)[producer]["status"]["code"] == "succeeded", missing
        assert not missing["artifacts"], missing
        self.invoke("check-artifact-rejected", layer, "build", **artifact_args,
                    check_policy={"project_enabled": False, "overrides": []},
                    error=rf"check policy cannot skip output-producing {producer}:do_check")

        def inspect(name, report, disabled, warm=False):
            assert report["schema_version"] == 1, report
            statuses = {unit: item["status"] for unit, item in keyed(report).items()}
            assert {unit: status["code"] for unit, status in statuses.items()} == {
                target: "succeeded" if disabled else "failed", native: "succeeded",
            }, statuses
            if not disabled:
                assert statuses[target]["details"].startswith("do_check failed"), statuses
            work = self.scratch / name
            for pn in ("ubs-check", "ubs-check-native"):
                for phase in ("pre", "body", "post"):
                    assert (work / f"{pn}.check-{phase}").is_file() == (not disabled), (name, pn, phase)
            runner = work / "ptest-archive/opt/ubs-check/ptest/run-ptest"
            assert runner.read_bytes() == b'#!/bin/sh\necho "PASS: ubs-check"\n', name
            assert runner.stat().st_mode & 0o111, name
            logs = {unit: (work / "logs" / f"{unit}.log").read_text() for unit in statuses}
            assert (work / "ubs-check.package-qa").is_file() or (
                warm and "[do_package_qa] setscene completed\n" in logs[target]
            ), logs[target]
            for unit, log in logs.items():
                assert [line for line in log.splitlines() if "skipped_by_policy" in line] == (
                    ["[do_check] skipped_by_policy"] if disabled else []
                ), (unit, log)
                deploy = "setscene completed" if warm else "completed"
                assert f"[do_deploy] {deploy}\n" in log, (unit, log)
            if not disabled:
                assert "[do_check] completed\n" in logs[native], logs[native]
            outputs = {(item["unit"], Path(item["path"]).name) for item in report["artifacts"]}
            expected_deployments = {(native, "ubs-check-native.txt")}
            if disabled:
                expected_deployments.add((target, "ubs-check.txt"))
                packages = outputs - expected_deployments
                assert all(unit == target and name.endswith(".deb") for unit, name in packages), report
                assert any(re.fullmatch(r"ubs-check-ptest_.+\.deb", name)
                           for _, name in packages), report
                outputs -= packages
            assert outputs == expected_deployments, report
            return {unit: status["actual_signature"] for unit, status in statuses.items()}

        enabled, _ = self.invoke("check-enabled-cold", layer, "build", **args, check_policy=unrelated)
        expected = inspect("check-enabled-cold", enabled, disabled=False)
        disabled, _ = self.invoke("check-excluded-cold", layer, "build", **args, check_policy=excluded)
        assert inspect("check-excluded-cold", disabled, disabled=True) == expected
        # Cross the policy boundary in both directions. do_check is independent
        # of deploy, so restoring deploy cannot cover it with native setscene.
        for producer, name, profile, skip, cold in (
            ("check-enabled-cold", "check-excluded-warm", excluded, True, disabled),
            ("check-excluded-cold", "check-reenabled-warm", reenabled, False, enabled),
        ):
            warm, _ = self.invoke(name, layer, "build", **args, check_policy=profile, sstate=producer)
            assert inspect(name, warm, disabled=skip, warm=True) == expected
            assert warm["artifacts"] == cold["artifacts"], (warm, cold)

    def autorev(self, stock):
        layer = self.snapshot(stock, "layer-git")
        repo = layer / "source"
        repo.mkdir()
        subprocess.run(["git", "init", "--quiet", "--initial-branch=main", repo], check=True)
        (repo / "hello").write_text("source payload\n")
        subprocess.run(["git", "-C", repo, "add", "hello"], check=True)
        subprocess.run(["git", "-C", repo, "-c", "user.name=Contract",
                        "-c", "user.email=contract@invalid", "commit", "-qm", "fixture"], check=True)
        commit = subprocess.check_output(["git", "-C", repo, "rev-parse", "HEAD"], text=True).strip()
        (layer / "recipes-test/leaf/ubs-autorev.bb").write_text(
            'LICENSE = "CLOSED"\nINHIBIT_DEFAULT_DEPS = "1"\n'
            'SRC_URI = "git:///ubs/layers/test/source;protocol=file;branch=main"\n'
            'SRCREV = "${AUTOREV}"\n'
            'do_ubs_report[depends] += "${PN}:do_fetch"\n'
            'do_ubs_report() {\n    :\n}\naddtask ubs_report after do_fetch\n'
        )
        targets = ["ubs-autorev:ubs_report"]
        # A local file-protocol Git source works without any egress.
        resolved, _ = self.invoke("resolve", layer, "resolve", targets=targets)
        assert resolved["revisions"]["ubs-autorev"] == commit, resolved
        self.invoke("unfrozen", layer, error="AUTOREV|SRCREV", targets=targets)
        pinned, _ = self.invoke("pinned", layer, targets=targets, revisions=resolved["revisions"])
        required = keyed(pinned)["ubs-autorev"].get("downloads", [])
        assert len(required) == 1 and required[0]["filename"].startswith("git2_"), required
        fetched, _ = self.invoke("fetch", layer, "fetch", targets=targets,
                                 revisions=resolved["revisions"],
                                 downloads={"ubs-autorev": required})
        assert [record["filename"] for record in fetched["downloads"]] == [
            required[0]["filename"]
        ], fetched

    def spdx_image_and_sdk(self, layer):
        targets = ["core-image-minimal", "core-image-minimal:populate_sdk"]
        small, _ = self.invoke("spdx-image-sdk-2", layer, targets=targets, jobs=2, local_conf="",
                               timeout=300)
        large, _ = self.invoke("spdx-image-sdk-16", layer, targets=targets, jobs=16, local_conf="",
                               timeout=300)
        for report in (small, large):
            assert not report.get("skipped_targets"), report.get("skipped_targets")
            units = keyed(report)
            assert {unit["kind"] for unit in units.values()} >= {"image", "sdk"}
            dependencies = {name: unit.get("dependencies", []) for name, unit in units.items()}
            assert all(dep in units for deps in dependencies.values() for dep in deps)
            tuple(TopologicalSorter(dependencies).static_order())
        assert signatures(small) == signatures(large), "SPDX Image/SDK signatures differ by jobs"


def keyed(report):
    return {unit["unit"]: unit for unit in report["units"]}


def signatures(report):
    return {name: unit["signature"] for name, unit in keyed(report).items()}


if __name__ == "__main__":
    image, scratch, mirror, bitbake_commit, *cases = sys.argv[1:]
    contract = Contract(image, Path(scratch).resolve(), Path(mirror).resolve(), bitbake_commit)
    if cases:
        # Scoped acceptance fixtures cold-parse the stock layer on each build.
        # The full suite separately checks that changing jobs leaves signatures unchanged.
        contract.request["jobs"] = min(16, len(os.sched_getaffinity(0)))
        layer = contract.snapshot(HERE / "meta-ubs-test", "layer-original")
        if cases == ["cache"]:
            contract.cache_contract(layer)
        elif cases == ["check"]:
            contract.check_policy(layer)
            contract.check_dependency_receipts(layer)
        elif cases == ["pr"]:
            contract.private_pr(layer)
        elif cases == ["source"]:
            contract.autorev(layer)
            source_contract(contract, layer)
        elif cases == ["https"]:
            authenticated_archive_contract(contract, layer)
        else:
            raise ValueError("expected cache, check, pr, source, or https fixture")
    else:
        contract.execute()
    print("Offline Yocto executor contract passed")
