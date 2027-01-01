"""Mutation regressions for the MCP dispatch inventory gate."""

import contextlib
import io
import unittest
from unittest.mock import patch

import verify


class DispatchGateTests(unittest.TestCase):
    def setUp(self):
        self.manifest = verify.HERE / "v1" / "reads.tsv"
        self.registry = verify.API / "mcp/ops.rs"
        self.contract = verify.load(verify.HERE / "v1" / "operations.json")

    def assert_rejected(self, path, content, diagnostic):
        original = verify.read

        def read(source):
            return content if source == path else original(source)

        stderr = io.StringIO()
        with patch.object(verify, "read", side_effect=read), contextlib.redirect_stderr(stderr):
            self.assertFalse(verify.verify_dispatch(self.contract))
        self.assertIn(diagnostic, stderr.getvalue())

    def test_rejects_manifest_adapter_missing_from_registry(self):
        source = verify.read(self.manifest).replace(
            "\t/build/{project}/{repository}/{arch}/{package}/{file}",
            "\t@binaries_download",
            1,
        )
        self.assert_rejected(
            self.manifest, source, "MCP adapters: stale classification: binaries_download"
        )

    def test_rejects_registered_adapter_missing_from_manifest(self):
        source = verify.read(self.registry).replace(
            '("about", Adapter::About),',
            '("about", Adapter::About),\n'
            '    (\n'
            '        "unused",\n'
            '        Adapter::Source(SourceAdapter::Directory),\n'
            '    ),',
            1,
        )
        self.assert_rejected(self.registry, source, "MCP adapters: unclassified: unused")

    def test_live_manifest_matches_dispatch_contract(self):
        self.assertTrue(verify.verify_dispatch(self.contract))

    def test_role_principal_reads_require_openapi_query_keys(self):
        original = verify.read
        lines = original(self.manifest).splitlines()
        for action in ("get_project_role_principals", "get_package_role_principals"):
            with self.subTest(action=action):
                prefix = f"ubs_meta_read\t{action}\t"
                source = "\n".join(
                    line.rsplit("\t", 1)[0] + "\tlimit" if line.startswith(prefix) else line
                    for line in lines
                )
                with (
                    patch.object(verify, "read", side_effect=lambda path: source if path == self.manifest else original(path)),
                    self.assertRaisesRegex(ValueError, rf"{action}.*missing required OpenAPI query keys: kind, q"),
                ):
                    verify.verify_dispatch(self.contract)

    def test_operation_credentials_cannot_become_mcp_writes(self):
        for section, key in (
            ("api", verify.TOKEN_CREATE),
            ("variants", f"{verify.TOKEN_CREATE} cmd=create"),
            ("api", "POST /trigger/rebuild"),
        ):
            with self.subTest(key=key):
                row = self.contract[section][key]
                self.contract[section][key] = self.contract["api"]["DELETE /person/{login}/token/{id}"]
                try:
                    with self.assertRaisesRegex(ValueError, "operation credentials must stay direct API only"):
                        verify.verify_dispatch(self.contract)
                finally:
                    self.contract[section][key] = row

    def test_write_cannot_be_exposed_on_read_only_endpoint(self):
        self.contract["variants"]["POST /build/{project} cmd=wipe"]["endpoints"] = ["ro", "rw"]
        with self.assertRaisesRegex(ValueError, "effect and endpoints disagree"):
            verify.verify_dispatch(self.contract)

    def test_bounded_write_keeps_absence_or_match_precondition(self):
        manifest = self.manifest.with_name("writes.tsv")
        source = verify.read(manifest).replace(
            "\trepository_put\tupload\tif_match_or_absent\tfile\t",
            "\trepository_put\tupload\tnone\tfile\t",
        )
        original = verify.read
        with (
            patch.object(verify, "read", side_effect=lambda path: source if path == manifest else original(path)),
            self.assertRaisesRegex(ValueError, "repository_put.*invalid write manifest entry"),
        ):
            verify.verify_dispatch(self.contract)
