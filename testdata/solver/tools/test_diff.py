"""Black-box tests for the solver projection and comparison CLI."""

import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


TOOL = Path(__file__).with_name("diff.py")
PACKAGE = ["repo", "gcc", "x86_64", None, "13", "2"]
OTHER_PACKAGE = ["repo", "clang", "x86_64", None, "18", None]


class DiffTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.directory = Path(directory.name)

    def save(self, name, value):
        path = self.directory / name
        path.write_text(json.dumps(value), encoding="utf-8")
        return path

    def cli(self, *args, status=0):
        result = subprocess.run(
            [sys.executable, TOOL, *args], capture_output=True, text=True, check=False,
        )
        self.assertEqual(result.returncode, status, result.stderr)
        return result

    def compare(self, cases, expected, actual, *options, status=0):
        report = self.directory / "report.json"
        self.cli(
            "compare", "--cases", self.save("cases.json", cases),
            "--expected", self.save("expected.json", expected),
            "--actual", self.save("actual.json", actual),
            "--report", report, *options, status=status,
        )
        return json.loads(report.read_text(encoding="utf-8"))

    def project(self, value, *options):
        result = self.cli("project", "--input", self.save("raw.json", value), *options)
        return json.loads(result.stdout)

    def exception(self, case, oracle, rust):
        registry = self.directory / "known.toml"
        registry.write_text(
            "[[difference]]\n"
            f"case = {json.dumps(case)}\n"
            f"oracle = {json.dumps(json.dumps(oracle))}\n"
            f"rust = {json.dumps(json.dumps(rust))}\n"
            'reason = "Approved boundary difference"\n',
            encoding="utf-8",
        )
        return ("--exceptions", registry)

    def test_waives_only_the_exact_pair_for_one_case(self):
        cases = [{"name": name, "kind": "expand", "requests": [["tool"], ["base"]]}
                 for name in ("compiler", "other")]
        old = [{"ok": True, "packages": ["gcc"]}, {"ok": True, "packages": ["base"]}]
        new = [{"ok": True, "packages": ["clang"]}, {"ok": True, "packages": ["base"]}]
        registry = self.exception("compiler", old, new)
        report = self.compare(cases, {"compiler": old, "other": old},
                              {"compiler": new, "other": new}, *registry, status=1)
        self.assertEqual([entry["case"] for entry in report["registered"]], ["compiler"])
        self.assertEqual([entry["case"] for entry in report["unregistered"]], ["other"])

    def test_registered_change_does_not_hide_same_case_regression(self):
        cases = [{"name": "compiler", "kind": "expand", "requests": [["tool"], ["base"]]}]
        old = [{"ok": True, "packages": ["gcc"]}, {"ok": True, "packages": ["base"]}]
        new = [{"ok": True, "packages": ["clang"]}, {"ok": True, "packages": ["base"]}]
        extra = [new[0], {"ok": True, "packages": ["base", "extra"]}]
        report = self.compare(cases, {"compiler": old}, {"compiler": extra},
                              *self.exception("compiler", old, new), status=1)
        self.assertEqual(report["registered"], [])
        self.assertEqual(report["unregistered"][0]["rust"], extra)
        self.assertIn("stale", report["unregistered"][1]["error"])

    def test_exceptions_for_equal_or_removed_cases_fail_as_stale(self):
        case = {"name": "depth", "kind": "depth_of_difference"}
        for cases, answers in (([case], {"depth": 1}), ([], {})):
            with self.subTest(cases=cases):
                report = self.compare(cases, answers, answers,
                                      *self.exception("depth", 1, 2), status=1)
                self.assertEqual(report["unregistered"], [
                    {"case": "depth", "error": "stale or mismatched known difference"},
                ])

    def test_provider_and_scc_sets_ignore_order_but_not_order_or_cycles(self):
        cases = [
            {"name": "providers", "kind": "providers", "queries": ["compiler"]},
            {"name": "sort", "kind": "sort", "mode": "both"},
        ]
        sort = {"order": ["a", "b", "c", "d"], "cycles": [["b", "a"]], "sccs": [["a", "b"], ["c", "d"]]}
        expected = {"providers": [[PACKAGE, OTHER_PACKAGE]], "sort": sort}
        actual = {
            "providers": [[OTHER_PACKAGE, PACKAGE, PACKAGE]],
            "sort": {**sort, "sccs": [["d", "c"], ["b", "a"]]},
        }
        self.compare(cases, expected, actual)
        for field, replacement in (("order", ["b", "a", "c", "d"]), ("cycles", [["a", "b"]])):
            with self.subTest(field=field):
                report = self.compare(cases, expected, {**actual, "sort": {**actual["sort"], field: replacement}},
                                      status=1)
                self.assertEqual(report["unregistered"][0]["case"], "sort")

    def test_expansion_ignores_problem_kinds_and_preserves_package_multiplicity(self):
        cases = [{"name": "exp", "kind": "expand", "requests": [["tool"], ["missing"]]}]
        expected = {"exp": [{"ok": True, "packages": ["tool", "gcc", "gcc"]}, {"ok": False}]}
        actual = {"exp": [
            {"ok": True, "packages": ["gcc", "tool", "gcc"]},
            {"ok": False, "problem_kinds": ["no_provider"]},
        ]}
        self.compare(cases, expected, actual)
        actual["exp"][0]["packages"].pop()
        report = self.compare(cases, expected, actual, status=1)
        self.assertEqual(report["unregistered"][0]["rust"][0]["packages"], ["gcc", "tool"])

    def test_unconditional_validation_rejects_additional_source_fields(self):
        cases = [{"name": "exp", "kind": "expand", "requests": [["missing"]]}]
        expected = {"exp": [{"ok": False}]}
        actual = {"exp": [{"ok": False, "errors": ["no provider"]}]}
        report = self.compare(cases, expected, actual, status=2)
        self.assertIn("unexpected fields ['errors']", report["error"])

    def test_native_dependencies_compare_within_each_requested_partition(self):
        cases = [{"name": "exp", "kind": "expand", "requests": [["--extractnative--", "tool"]]}]
        expected = {"exp": [{"ok": True, "packages": [], "native": {"direct": ["a", "b"], "indirect": []}}]}
        actual = {"exp": [{"ok": True, "packages": [], "native": {"direct": ["b", "a"], "indirect": []}}]}
        self.compare(cases, expected, actual)
        actual["exp"][0]["native"] = {"direct": ["a"], "indirect": ["b"]}
        report = self.compare(cases, expected, actual, status=1)
        self.assertEqual(report["unregistered"][0]["rust"][0]["native"]["indirect"], ["b"])

    def test_missing_cases_fail_even_when_both_results_omit_them(self):
        cases = [{"name": "missing", "kind": "depth_of_difference"}]
        report = self.compare(cases, {}, {}, status=1)
        self.assertEqual(report["unregistered"][0]["case"], "missing")

    def test_live_golden_checks_tracked_subset_and_reports_drift(self):
        cases = [{"name": name, "kind": "add_meta"} for name in ("curated", "nightly")]
        live = {"curated": ["abc  root"], "nightly": ["def  root"]}
        recorded = self.save("recorded.json", {"curated": ["abc  root"]})
        self.compare(cases, live, live, "--recorded", recorded)
        recorded = self.save("recorded.json", {"curated": ["abc  root\n"]})
        report = self.compare(cases, live, live, "--recorded", recorded, status=1)
        self.assertEqual([item["case"] for item in report["oracle_golden_drift"]], ["curated"])

    def test_full_drift_checks_raw_no_provider_and_ignores_alpine_and_growth(self):
        cases = [
            {"name": "opensuse/providers", "kind": "providers", "queries": ["gone", "found"]},
            {"name": "debian/expand", "kind": "expand", "requests": [["gone"]]},
            {"name": "arch/expand", "kind": "expand", "requests": [["gone"]]},
        ]
        raw_trimmed = {
            "opensuse/providers": [[], [PACKAGE]],
            "debian/expand": [{"errors": ["nothing provides gone"]}],
            "arch/expand": [{"errors": ["unrelated warning"]}],
            "alpine/rolling": [{"errors": ["nothing provides gone"]}],
            "openeuler/removed": [[]],
        }
        raw_full = {
            "opensuse/providers": [[PACKAGE], [PACKAGE, OTHER_PACKAGE]],
            "debian/expand": [{"errors": ["nothing provides another"]}],
            "arch/expand": [{"packages": ["gone"]}],
        }
        # Debian still fails canonically, but the precise absent dependency changed.
        result = self.project(raw_full, "--cases", self.save("full-cases.json", cases))
        cases.append({"name": "debian", "kind": "build_graph", "packages": [{"name": "tool", "args": []}]})
        result["debian"] = {
            "order": ["tool"], "cycles": [], "sccs": [],
            "packages": {"tool": {"ok": True, "packages": ["libc"]}},
        }
        report = self.compare(
            cases, result, result, "--full",
            "--recorded", self.save("recorded.json", {
                "opensuse/providers": [[], [PACKAGE]],
                "debian/expand": [{"ok": False}],
                "arch/expand": [{"ok": False}],
                "alpine/rolling": [{"ok": False}],
                "openeuler/removed": [[]],
            }),
            "--raw-recorded", self.save("raw-trimmed.json", raw_trimmed),
            "--raw-expected", self.save("raw-full.json", raw_full), status=1,
        )
        self.assertEqual([entry["case"] for entry in report["trimmed_absence_drift"]],
                         ["debian/expand", "openeuler/removed", "opensuse/providers"])
        self.assertEqual(report["oracle_golden_drift"], [])
        self.assertEqual(report["unregistered"], [])

    def test_projects_legacy_cases_and_mode_dependent_results(self):
        cases = [
            {"name": "sort", "kind": "depsort2", "mode": "both"},
            {"name": "record", "kind": "pkg2data", "oracle_write": "temporary.solv"},
            {"name": "omit", "kind": "load_solv"},
        ]
        new_cases = self.project(cases)
        self.assertEqual(new_cases, [
            {"name": "sort", "kind": "sort", "mode": "both"},
            {"name": "record", "kind": "record"},
        ])
        projected = self.project({
            "sort": {"order": ["a", "b"], "cycles": [["b", "a"], [], ["b", "a"]]},
            "record": [{"name": "gcc", "arch": "x86_64", "version": "13", "release": "2", "id": "obs:gcc",
                        "path": "compiler.rpm", "hdrmd5": "digest", "requires": ["z", "a"]}],
            "omit": True,
        }, "--cases", self.save("legacy.json", cases))
        self.assertEqual(projected, {
            "sort": {"order": ["a", "b"], "sccs": [["a", "b"]], "cycles": [["b", "a"]]},
            "record": [{"name": "gcc", "arch": "x86_64", "evr": {"version": "13", "release": "2"}, "storage_id": "obs:gcc",
                        "location": "compiler.rpm", "header_md5": "digest", "deps": {"requires": ["z", "a"]}}],
        })

    def test_projects_standalone_and_aggregated_graph_results(self):
        raw = {
            "order": ["tool", "broken", "excluded"],
            "cycles": [], "sccs": [],
            "packages": {"tool": {"deps": ["z", "a", "z"]}, "broken": {"errors": ["broken"]}},
        }
        graph = self.project(raw, "--graph", "debian")
        self.assertEqual(graph["packages"], {
            "tool": {"ok": True, "packages": ["a", "z", "z"]},
            "broken": {"ok": False},
        })
        cases = [{"name": "debian", "kind": "build_graph",
                  "packages": [{"name": "tool", "args": []}, {"name": "broken", "args": ["missing"]},
                               {"name": "excluded"}]}]
        result = self.project({"debian": raw}, "--cases", self.save("graph-cases.json", cases))
        self.assertEqual(result, {"debian": graph})
        self.compare(cases, result, {"debian": {
            **graph, "packages": {**graph["packages"], "broken": {"ok": False, "problem_kinds": ["choice"]}},
        }})


if __name__ == "__main__":
    unittest.main()
