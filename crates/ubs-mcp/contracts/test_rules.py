import base64
import json
import unittest
from pathlib import Path

import rules


DIRECTORY = Path(__file__).resolve().parent / "v1"


class RulesTest(unittest.TestCase):
    def setUp(self):
        self.contract = json.loads((DIRECTORY / "operations.json").read_text(encoding="utf-8"))
        self.data = json.loads((DIRECTORY / "rules.json").read_text(encoding="utf-8"))

    def test_shipped_contract_and_fixtures(self):
        rules.verify(self.contract, DIRECTORY)

    def test_unknown_action_cannot_inherit_generic_output(self):
        self.contract["api"]["GET /unclassified"] = {
            "tool": "ubs_instance_read", "action": "unclassified", "effect": "read",
        }
        with self.assertRaisesRegex(ValueError, "missing result profile.*unclassified"):
            rules.validate(self.contract, self.data)

    def test_missing_or_conflicting_transfer_profile(self):
        group = self.data["actions"]["ubs_artifact_read"]
        group["download"].remove("binaries_download")
        with self.assertRaisesRegex(ValueError, "missing result profile.*binaries_download"):
            rules.validate(self.contract, self.data)
        group["download"].append("binaries_download")
        group["page"].append("binaries_download")
        with self.assertRaisesRegex(ValueError, "conflicting result profiles"):
            rules.validate(self.contract, self.data)

    def test_page_profile_cannot_omit_page_rules(self):
        self.data["profiles"]["page"].remove("page")
        with self.assertRaisesRegex(ValueError, "page: missing or conflicting rule references"):
            rules.validate(self.contract, self.data)

    def test_read_transfers_and_incremental_reads_keep_their_specialized_profiles(self):
        for tool, profile, actions in (
            ("ubs_artifact_read", "structured", {"log_metadata"}),
            ("ubs_artifact_read", "download", {"cpio", "download_build_binary", "download_build_log"}),
            ("ubs_artifact_read", "log_events", {"stream_build_log"}),
            ("ubs_artifact_read", "page_or_download", {"published_descendant"}),
            ("ubs_build_read", "events", {"project_result_events"}),
            ("ubs_build_read", "structured", {"repository_status"}),
            ("ubs_build_read", "page", {"results_get", "get_project_results"}),
            ("ubs_service_read", "events", {"source_service_events"}),
            ("ubs_search_read", "page", {"project", "package"}),
            ("ubs_source_read", "text_or_download", {"get_file", "get_source_file"}),
            ("ubs_yocto_read", "text_or_download", {"get_layer_file"}),
            ("ubs_source_write", "bounded_file", {"put_file", "upload_source_blob"}),
            ("ubs_artifact_write", "bounded_file", {"repository_put"}),
        ):
            with self.subTest(tool=tool, profile=profile):
                self.assertLessEqual(actions, set(self.data["actions"][tool][profile]))

    def test_failure_schema_cannot_expose_upstream_response_details(self):
        self.data["$defs"]["failure"]["additionalProperties"] = True
        with self.assertRaisesRegex(ValueError, "negative fixture accepted.*failure.body"):
            rules.validate(self.contract, self.data)

    def test_schema_cannot_drop_structure_requirement(self):
        self.data["$defs"]["structured_content"]["required"].remove("trace_id")
        with self.assertRaisesRegex(ValueError, "negative fixture accepted.*trace_id"):
            rules.validate(self.contract, self.data)

    def test_resuming_with_wrong_revision_is_not_accepted_as_positive(self):
        accepted = self.data["fixtures"]["page"]["accept"]["resume"]
        accepted["current_revision"] = "different"
        with self.assertRaisesRegex(ValueError, "positive fixture rejected: page.snapshot_changed"):
            rules.validate(self.contract, self.data)

    def test_direct_write_limits_apply_to_text_bytes_and_encoded_base64(self):
        fixtures = self.data["fixtures"]["bounded_file"]["accept"]
        text = fixtures["text"]
        text["arguments"]["body"] = "é" * 32768
        rules.run_case(self.data, "bounded_file", text)
        text["arguments"]["body"] += "x"
        with self.assertRaisesRegex(ValueError, "bounded_file.body_bytes"):
            rules.run_case(self.data, "bounded_file", text)

        blob = fixtures["blob"]
        blob["arguments"]["body_base64"] = base64.b64encode(b"x" * 49152).decode("ascii")
        rules.run_case(self.data, "bounded_file", blob)
        blob["arguments"]["body_base64"] = base64.b64encode(b"x" * 49153).decode("ascii")
        with self.assertRaisesRegex(ValueError, "bounded_file.body_bytes"):
            rules.run_case(self.data, "bounded_file", blob)

    def test_limits_do_not_drift(self):
        for name, limit in self.data["limits"].items():
            with self.subTest(name=name):
                self.data["limits"][name] = limit + 1
                with self.assertRaisesRegex(ValueError, "limits differ"):
                    rules.validate(self.contract, self.data)
                self.data["limits"][name] = limit

    def test_text_default_and_hard_max_are_utf8_byte_not_character_limits(self):
        for budget, request in ((16384, {}), (65536, {"limit": 65536})):
            with self.subTest(budget=budget):
                # Leave only one byte at the boundary for the next three-byte scalar.
                safe = "x" * (budget - 1)
                case = {
                    "source": safe + "文", "text": safe, "byte_offset": 0,
                    "truncated": True, "total_known": True, "total_bytes": budget + 2,
                    **request,
                }
                rules.run_case(self.data, "text", case)
                case["text"] += "文"
                with self.assertRaisesRegex(ValueError, "text.utf8"):
                    rules.run_case(self.data, "text", case)

    def test_binary_limit_applies_before_base64_encoding(self):
        partial = self.data["fixtures"]["download"]["accept"]["partial"]
        partial["metadata"]["size"] = 49153
        chunk = partial["chunk"]
        chunk.update({
            "offset": 0, "base64": base64.b64encode(b"x" * 49152).decode("ascii"),
            "range": "bytes=0-49151", "content_range": "bytes 0-49151/49153",
        })
        rules.run_case(self.data, "download", partial)
        chunk.update({
            "base64": base64.b64encode(b"x" * 49153).decode("ascii"),
            "range": "bytes=0-49152", "content_range": "bytes 0-49152/49153",
        })
        with self.assertRaisesRegex(ValueError, "download.chunk_bytes"):
            rules.run_case(self.data, "download", partial)


if __name__ == "__main__":
    unittest.main()
