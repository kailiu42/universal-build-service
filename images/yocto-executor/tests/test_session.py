# SPDX-License-Identifier: GPL-2.0-only

import os
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "runner"))
from main import unique_object
from session import Session, check_workspace, layer_subdir


def request(**fields):
    return {"schema_version": 1, "targets": ["ubs-leaf"], "machine": "qemux86-64",
            "bitbake_commit": "a" * 40, **fields}


CHECK_POLICY = {"project_enabled": True, "overrides": []}


class RequestTests(unittest.TestCase):
    def test_podman_workspace_must_be_a_writable_mount_but_need_not_be_ext4_or_xfs(self):
        work = Path("/ubs/work")
        with patch("session.mount_type", return_value="btrfs"), \
                patch("session.os.statvfs", return_value=SimpleNamespace(f_flag=0)):
            check_workspace(work, podman=True)
            with self.assertRaisesRegex(RuntimeError, "xfs or ext4"):
                check_workspace(work, podman=False)
        for filesystem, flags in ((None, 0), ("btrfs", os.ST_RDONLY)):
            with self.subTest(filesystem=filesystem, flags=flags), \
                    patch("session.mount_type", return_value=filesystem), \
                    patch("session.os.statvfs", return_value=SimpleNamespace(f_flag=flags)), \
                    self.assertRaisesRegex(RuntimeError, "private writable workspace"):
                check_workspace(work, podman=True)

    def test_invalid_versions_and_duplicate_json(self):
        for mode in ("plan", "build"):
            for version in [0, 2, True, "1", None]:
                with self.subTest(mode=mode, version=version), \
                        self.assertRaisesRegex(ValueError, "schema"):
                    Session("scarthgap", mode, request(schema_version=version))
        with self.assertRaisesRegex(ValueError, "duplicate"):
            unique_object([("targets", []), ("targets", ["different"])])

    def test_only_build_requires_check_policy(self):
        with self.assertRaisesRegex(ValueError, "check_policy"):
            Session("scarthgap", "build", request())
        for mode in ("resolve", "plan", "fetch"):
            with self.subTest(mode=mode), self.assertRaisesRegex(ValueError, "unknown.*check_policy"):
                Session("scarthgap", mode, request(check_policy=CHECK_POLICY))
        with self.assertRaisesRegex(ValueError, "unknown.*check_disabled_units"):
            Session("scarthgap", "build", request(check_policy=CHECK_POLICY,
                                                  check_disabled_units=["ubs-leaf"]))

    def test_check_policy_rejects_ambiguous_or_invalid_values(self):
        override = {"layer": "Test:Layer", "recipe_path": "recipes-test/ubs-leaf.bb", "enabled": False}
        for policy in (
            {"overrides": []},
            CHECK_POLICY | {"project_enabled": 0},
            CHECK_POLICY | {"overrides": [override, override | {"enabled": True}]},
            CHECK_POLICY | {"overrides": [override | {"recipe_path": "../ubs-leaf.bb"}]},
            CHECK_POLICY | {"overrides": [override | {"enabled": "false"}]},
        ):
            with self.subTest(policy=policy), self.assertRaisesRegex(ValueError, "check_policy"):
                Session("scarthgap", "build", request(check_policy=policy))

    def test_kubernetes_rejects_memory_backed_or_xattr_incapable_workspace(self):
        with tempfile.TemporaryDirectory() as directory:
            with patch("session.mount_type", return_value="tmpfs"), \
                    self.assertRaisesRegex(RuntimeError, "disk-backed"):
                check_workspace(Path(directory), podman=False, kubernetes=True)
            with patch("session.mount_type", return_value="virtiofs"), \
                    patch("session.os.setxattr", side_effect=OSError), \
                    self.assertRaisesRegex(RuntimeError, "does not preserve user xattrs"):
                check_workspace(Path(directory), podman=False, kubernetes=True)

    def test_rejects_option_injection_and_escaping_paths(self):
        for target in ["-c", "/some/recipe", "some/../file", "--"]:
            with self.subTest(target=target), self.assertRaisesRegex(ValueError, "target"):
                Session("scarthgap", "plan", request(targets=[target]))
        for path in ["../layer", "meta/../layer", "/meta", "meta//subdir", "meta/${LAYERDIR}"]:
            with self.subTest(path=path), self.assertRaisesRegex(ValueError, "subdir"):
                layer_subdir(path)

    def test_rejects_external_service_settings_in_every_mode(self):
        for mode in ("resolve", "plan", "fetch", "build"):
            with self.subTest(mode=mode):
                with self.assertRaisesRegex(ValueError, "unknown request field: proxy"):
                    Session("scarthgap", mode, request(proxy="http://proxy.example:8080"))
                with self.assertRaisesRegex(ValueError, "invalid cache configuration"):
                    fields = {"check_policy": CHECK_POLICY} if mode == "build" else {}
                    Session("scarthgap", mode, request(cache={"hashserv": {"vsock": 1234}}, **fields))

    def test_rejects_user_assignment_to_managed_override(self):
        for variable in ["BB_NO_NETWORK", "BB_CHECK_SSL_CERTS", "TMPDIR:append", "SRCREV:pn-ubs-leaf",
                         "PRSERV_HOST_ubs-leaf", "SSTATE_MIRROR_ALLOW_NETWORK"]:
            with self.subTest(variable=variable), self.assertRaisesRegex(ValueError, variable):
                Session("scarthgap", "plan", request(local_conf=f'{variable} = "bad"'))

    def test_http_premirror_is_only_configured_online_and_keeps_user_mirrors(self):
        fallback = 'PREMIRRORS:append = " http://.*/.* https://mirror.example/PATH "'
        for mode in ("plan", "build", "resolve", "fetch"):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as temp:
                online = mode in ("resolve", "fetch")
                fields = {"check_policy": CHECK_POLICY} if mode == "build" else {}
                session = Session("scarthgap", mode, request(local_conf=fallback, **fields))
                session.conf = Path(temp) / "conf/ubs-managed.conf"
                session.write_configuration()
                managed = session.conf.read_text(encoding="utf-8")
                self.assertEqual('PREMIRRORS:prepend = "http://.*/.* https://HOST/PATH "' in managed,
                                 online)
                self.assertEqual(session.expected["BB_NO_NETWORK"], "0" if online else "1")
                self.assertEqual("FETCHCMD_wget" in session.expected, online)
                self.assertEqual(session.expected["SSTATE_MIRRORS"], "" if online else
                                 "file://.* file:///ubs/sstate-mirror/PATH;downloadfilename=PATH")
                self.assertIn(fallback, session.conf.with_name("local.conf").read_text(encoding="utf-8"))
        with self.assertRaisesRegex(ValueError, "FETCHCMD_wget"):
            Session("scarthgap", "fetch", request(local_conf='FETCHCMD_wget = "wget"'))

    def test_checks_every_effective_managed_setting(self):
        session = Session("scarthgap", "plan", request())
        data = dict(session.expected)
        data["UNINATIVE_VERSION"] = "5.1"
        data["UNINATIVE_URL"] = data["UNINATIVE_URL"].replace("${UNINATIVE_VERSION}", "5.1")
        data["BB_HASHSERVE"] = f"unix://{session.top}/hashserve.sock"
        data["INHERIT"] = "own-mirrors uninative create-spdx"

        class Datastore:
            getVar = staticmethod(data.get)

        session.validate(Datastore())
        for key in ("BB_NUMBER_THREADS", "DL_DIR", "BB_HASHSERVE", "BB_NO_NETWORK"):
            with self.subTest(key=key), self.assertRaisesRegex(ValueError, key):
                previous = data[key]
                data[key] = "override"
                try:
                    session.validate(Datastore())
                finally:
                    data[key] = previous
