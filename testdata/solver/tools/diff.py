#!/usr/bin/env python3
"""Project oracle results and compare solver protocol results."""

import argparse
from collections import Counter
import json
from pathlib import Path
import sys
import tomllib


LEGACY_KINDS = {
    "whatprovides": "providers",
    "prepare_hashes": "scheduling_maps",
    "depsort": "sort",
    "depsort2": "sort",
    "diffdepth": "depth_of_difference",
    "pkg2data": "record",
}
KINDS = set(LEGACY_KINDS.values()) | {"expand", "gen_meta", "add_meta", "build_graph"}
PROBLEM_KINDS = {
    "no_provider", "conflicting_providers", "choice", "invalid_dependency",
    "always_conflicts", "conflict",
}
MAP_FIELDS = {
    "dep2pkg": "binary_to_package",
    "dep2src": "binary_to_source",
    "depislocal": "local_binaries",
    "notready": "not_ready_sources",
    "subpacks": "subpackages",
}
DEPENDENCIES = {
    "provides", "requires", "conflicts", "obsoletes",
    "recommends", "suggests", "supplements", "enhances",
}
RECORD_RENAMES = {"path": "location", "hdrmd5": "header_md5", "id": "storage_id"}
RECORD_METADATA = {"source", "annotation", "multiarch"}
RECORD_FIELDS = RECORD_METADATA | set(RECORD_RENAMES.values())
DISTROS = {"opensuse", "openeuler", "debian", "arch", "alpine"}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        require(key not in result, f"duplicate JSON key {key!r}")
        result[key] = value
    return result


def reject_constant(value):
    raise ValueError(f"invalid JSON constant {value}")


def decode_json(text):
    return json.loads(text, object_pairs_hook=unique_object, parse_constant=reject_constant)


def read_json(path):
    try:
        return decode_json(sys.stdin.read() if path == "-" else Path(path).read_text(encoding="utf-8"))
    except ValueError as error:
        raise ValueError(f"{path}: {error}") from error


def write_json(path, value):
    text = json.dumps(value, ensure_ascii=False, indent=2, sort_keys=True) + "\n"
    if path == "-":
        sys.stdout.write(text)
    else:
        Path(path).write_text(text, encoding="utf-8")


def obj(value, label, required=(), optional=None):
    require(isinstance(value, dict), f"{label}: expected an object")
    missing = set(required) - value.keys()
    require(not missing, f"{label}: missing fields {sorted(missing)}")
    if optional is not None:
        extra = value.keys() - set(required) - set(optional)
        require(not extra, f"{label}: unexpected fields {sorted(extra)}")
    return value


def array(value, label):
    require(isinstance(value, list), f"{label}: expected an array")
    return value


def strings(value, label):
    require(all(isinstance(item, str) for item in array(value, label)), f"{label}: expected strings")
    return value


def sort_mode(case):
    mode = case.get("mode", "cycles")
    require(mode in ("cycles", "sccs", "both"), f"{case['name']}: unknown sort mode {mode!r}")
    return mode


def index_cases(cases, legacy=False):
    result = {}
    for case in array(cases, "cases"):
        obj(case, "case", ("name", "kind"))
        name, kind = case["name"], case["kind"]
        require(isinstance(name, str) and name, "case: expected a nonempty name")
        require(isinstance(kind, str), f"{name}: expected a kind")
        if legacy:
            kind = LEGACY_KINDS.get(kind, kind)
        require(kind in KINDS or (legacy and kind == "load_solv"), f"{name}: unknown kind {kind!r}")
        require(name not in result, f"duplicate case {name!r}")
        if kind == "sort":
            sort_mode(case)
        result[name] = case if kind == case["kind"] else {**case, "kind": kind}
    return result


def omitted_cases(cases, exclude):
    omitted = set(exclude)
    require(not (omitted - cases.keys()), f"unknown case exclusions {sorted(omitted - cases.keys())}")
    return omitted | {name for name, case in cases.items() if case["kind"] == "load_solv"}


def project_cases(cases, exclude=()):
    cases = index_cases(cases, legacy=True)
    omitted = omitted_cases(cases, exclude)
    return [
        {key: value for key, value in case.items() if key != "oracle_write"}
        for name, case in cases.items() if name not in omitted
    ]


def identity(value, label):
    array(value, label)
    require(
        len(value) == 6 and all(
            isinstance(item, str) or (item is None and index in (3, 5))
            for index, item in enumerate(value)
        ),
        f"{label}: expected [repo, name, arch, epoch, version, release]",
    )
    return tuple(value)


def providers(value, label):
    identities = {identity(item, label) for item in array(value, label)}
    return [
        list(item) for item in sorted(
            identities, key=lambda item: tuple((part is not None, part or "") for part in item)
        )
    ]


def expansion(value, label, extract_native=False):
    obj(value, label, ("ok",))
    require(type(value["ok"]) is bool, f"{label}.ok: expected a boolean")
    if value["ok"]:
        fields = ("ok", "packages", "native") if extract_native else ("ok", "packages")
        obj(value, label, fields, ())
        normalized = {**value, "packages": sorted(strings(value["packages"], f"{label}.packages"))}
        if extract_native:
            native = obj(value["native"], f"{label}.native", ("direct", "indirect"), ())
            normalized["native"] = {
                part: sorted(strings(items, f"{label}.native.{part}")) for part, items in native.items()
            }
        return normalized
    obj(value, label, ("ok",), ("problem_kinds",))
    if "problem_kinds" in value:
        for kind in strings(value["problem_kinds"], f"{label}.problem_kinds"):
            require(kind in PROBLEM_KINDS, f"{label}: unknown problem kind {kind!r}")
    return {"ok": False}


def sorting(value, label, mode, extra=()):
    required = ["order", *extra]
    if mode in ("cycles", "both"):
        required.append("cycles")
    if mode in ("sccs", "both"):
        required.append("sccs")
    obj(value, label, required, ())
    strings(value["order"], f"{label}.order")
    normalized = value
    if "cycles" in value:
        for cycle in array(value["cycles"], f"{label}.cycles"):
            strings(cycle, f"{label}.cycles[]")
    if "sccs" in value:
        groups = {
            tuple(sorted(set(strings(group, f"{label}.sccs[]"))))
            for group in array(value["sccs"], f"{label}.sccs")
        }
        normalized = {**value, "sccs": [list(group) for group in sorted(groups)]}
    return normalized


def record(value, label):
    obj(value, label, ("name", "arch", "evr", "deps"), RECORD_FIELDS)
    evr = obj(value["evr"], f"{label}.evr", ("version",), ("epoch", "release"))
    deps = obj(value["deps"], f"{label}.deps", optional=DEPENDENCIES)
    for field, text in value.items():
        if field not in ("evr", "deps"):
            require(isinstance(text, str), f"{label}.{field}: expected a string")
    for field, text in evr.items():
        require(isinstance(text, str), f"{label}.evr.{field}: expected a string")
    for field, terms in deps.items():
        strings(terms, f"{label}.deps.{field}")
    return value


def graph(value, name, requests=None):
    normalized = sorting(value, name, "both", ("packages",))
    answers = obj(normalized["packages"], f"{name}.packages")
    if requests is not None:
        require(answers.keys() == requests.keys(), f"{name}: graph expansion sources differ from the case")
    normalized["packages"] = {
        source: expansion(
            answer, f"{name}.packages[{source!r}]",
            requests is not None and "--extractnative--" in requests[source],
        )
        for source, answer in answers.items()
    }
    return normalized


def normalize(value, case):
    name, kind = case["name"], case["kind"]
    if kind == "expand":
        requests = array(case.get("requests"), f"{name}.requests")
        array(value, name)
        require(len(value) == len(requests), f"{name}: expansion answer count differs from request count")
        return [
            expansion(answer, f"{name}[{index}]", "--extractnative--" in strings(args, f"{name}.requests"))
            for index, (answer, args) in enumerate(zip(value, requests))
        ]
    if kind == "providers":
        queries = strings(case.get("queries"), f"{name}.queries")
        array(value, name)
        require(len(value) == len(queries), f"{name}: provider answer count differs from query count")
        return [providers(answer, f"{name}[{index}]") for index, answer in enumerate(value)]
    if kind == "scheduling_maps":
        obj(value, name, MAP_FIELDS.values(), ())
        for item in obj(value["binary_to_package"], f"{name}.binary_to_package").values():
            identity(item, f"{name}.binary_to_package")
        sources = obj(value["binary_to_source"], f"{name}.binary_to_source")
        require(all(isinstance(source, str) for source in sources.values()), f"{name}: expected source names")
        for key in ("local_binaries", "not_ready_sources"):
            strings(value[key], f"{name}.{key}")
        for items in obj(value["subpackages"], f"{name}.subpackages").values():
            strings(items, f"{name}.subpackages[]")
        return value
    if kind == "sort":
        return sorting(value, name, sort_mode(case))
    if kind in ("gen_meta", "add_meta"):
        return strings(value, name)
    if kind == "depth_of_difference":
        require(type(value) is int and value >= 0, f"{name}: expected a nonnegative integer depth")
        return value
    if kind == "record":
        for item in array(value, name):
            record(item, name)
        return value
    if kind == "build_graph":
        requests = {}
        seen = set()
        for package in array(case.get("packages"), f"{name}.packages"):
            obj(package, f"{name}.packages[]", ("name",))
            source = package["name"]
            require(isinstance(source, str) and source not in seen, f"{name}: invalid or duplicate graph source")
            seen.add(source)
            if "args" in package:
                requests[source] = strings(package["args"], f"{name}.packages[{source!r}].args")
        return graph(value, name, requests)
    raise ValueError(f"{name}: unknown result kind {kind!r}")


def project_expansion(value, label, package_key):
    obj(value, label)
    if "errors" in value:
        obj(value, label, ("errors",), ())
        strings(value["errors"], f"{label}.errors")
        return {"ok": False}
    obj(value, label, (package_key,), ("native",))
    return {"ok": True, "packages": value[package_key], **(
        {"native": value["native"]} if "native" in value else {}
    )}


def legacy_graph(value, name):
    obj(value, name, ("packages", "order", "cycles", "sccs"), ())
    return {
        **value,
        "packages": {
            source: project_expansion(answer, f"{name}.packages[{source!r}]", "deps")
            for source, answer in obj(value["packages"], f"{name}.packages").items()
        },
    }


def project_record(value, name):
    obj(value, name, ("name", "arch", "version"),
        RECORD_METADATA | RECORD_RENAMES.keys() | {"epoch", "release"} | DEPENDENCIES)
    result = {"evr": {}, "deps": {}}
    for key, item in value.items():
        if key in ("version", "epoch", "release"):
            result["evr"][key] = item
        elif key in DEPENDENCIES:
            result["deps"][key] = item
        else:
            result[RECORD_RENAMES.get(key, key)] = item
    return result


def project_result(value, case):
    name, kind = case["name"], case["kind"]
    if kind == "expand":
        value = [project_expansion(answer, name, "packages") for answer in array(value, name)]
    elif kind == "scheduling_maps":
        obj(value, name, MAP_FIELDS, ())
        value = {new: value[old] for old, new in MAP_FIELDS.items()}
    elif kind == "sort":
        mode = sort_mode(case)
        obj(value, name, ("order", "cycles"), ())
        groups = array(value["cycles"], f"{name}.cycles")
        if mode == "sccs":
            value = {"order": value["order"], "sccs": groups}
        elif mode == "both":
            if groups:
                require(groups.count([]) == 1, f"{name}: expected one SCC/cycle separator")
                split = groups.index([])
                sccs, cycles = groups[:split], groups[split + 1:]
            else:
                sccs, cycles = [], []
            value = {"order": value["order"], "sccs": sccs, "cycles": cycles}
    elif kind == "record":
        value = [project_record(item, name) for item in array(value, name)]
    elif kind == "build_graph":
        value = legacy_graph(value, name)
    return normalize(value, case)


def project_results(raw, cases, exclude=()):
    cases = index_cases(cases, legacy=True)
    omitted = omitted_cases(cases, exclude)
    obj(raw, "oracle results")
    missing = cases.keys() - raw.keys() - omitted
    extra = raw.keys() - cases.keys()
    require(not missing and not extra, f"oracle results: missing cases {sorted(missing)}, extra cases {sorted(extra)}")
    return {
        name: project_result(value, cases[name])
        for name, value in raw.items() if name not in omitted
    }


def normalize_results(results, cases, label):
    obj(results, label)
    normalized = {}
    for name, value in results.items():
        require(name in cases, f"{label}: unknown result case {name!r}")
        try:
            normalized[name] = normalize(value, cases[name])
        except ValueError as error:
            raise ValueError(f"{label}: {error}") from error
    return normalized


def read_exceptions(path, cases):
    if path is None:
        return {}
    with Path(path).open("rb") as stream:
        registry = tomllib.load(stream)
    obj(registry, "exception registry", optional=("difference",))
    result = {}
    for entry in array(registry.get("difference", []), "difference"):
        obj(entry, "difference", ("case", "oracle", "rust", "reason"), ())
        require(all(isinstance(field, str) for field in entry.values()), "difference: expected string fields")
        name = entry["case"]
        require(name not in result, f"duplicate exception for {name!r}")
        require(entry["reason"].strip(), f"{name}: exception must have a reason")
        pair = {side: decode_json(entry[side]) for side in ("oracle", "rust")}
        if name in cases:
            # The registry names exact canonical values, not partially matching filters.
            for side, value in pair.items():
                require(value == normalize(value, cases[name]), f"{name}: noncanonical exception {side}")
        result[name] = {"case": name, "reason": entry["reason"], **pair}
    return result


def differences(expected, actual, exceptions=None, required=()):
    exceptions = {} if exceptions is None else exceptions
    unregistered, registered = [], []
    used = set()
    for name in sorted(expected.keys() | actual.keys() | set(required)):
        if name in expected and name in actual and expected[name] == actual[name]:
            continue
        diff = {"case": name, "oracle": expected.get(name), "rust": actual.get(name)}
        if name not in expected and name not in actual:
            diff["error"] = "missing expected and actual results"
        entry = exceptions.get(name)
        if (entry is not None and name in expected and name in actual
                and all(diff[side] == entry[side] for side in ("oracle", "rust"))):
            registered.append(entry)
            used.add(name)
        else:
            unregistered.append(diff)
    for name in sorted(exceptions.keys() - used):
        unregistered.append({"case": name, "error": "stale or mismatched known difference"})
    return registered, unregistered


def golden_drift(recorded, live):
    return differences(recorded, {name: live[name] for name in recorded if name in live})[1]


def trimmed_absence_drift(recorded, full):
    obj(recorded, "raw trimmed results")
    obj(full, "raw full results")
    drift = []
    for name, trimmed in sorted(recorded.items()):
        # Alpine's full rolling index is deliberately not the pinned PR snapshot.
        if name.startswith("alpine/"):
            continue
        if name not in full:
            drift.append({"case": name, "reason": "missing full-index comparison"})
            continue
        answers = array(full[name], name)
        array(trimmed, name)
        if len(trimmed) != len(answers):
            drift.append({"case": name, "reason": "full-index answer count differs",
                          "trimmed_count": len(trimmed), "full_count": len(answers)})
            continue
        for index, (expected, actual) in enumerate(zip(trimmed, answers)):
            if isinstance(expected, list):
                changed = not expected and actual != []
            else:
                old_errors = strings(obj(expected, name).get("errors", []), f"{name}.errors")
                new_errors = strings(obj(actual, name).get("errors", []), f"{name}.errors")
                changed = any(
                    item.startswith("nothing provides ") and item not in new_errors
                    for item in old_errors
                )
            if changed:
                drift.append({"case": name, "request": index, "trimmed": expected, "full": actual})
    return drift


def compare(args):
    report = {"compared_cases": 0, "registered": [], "unregistered": [],
              "oracle_golden_drift": [], "trimmed_absence_drift": []}
    status = 0
    try:
        require(args.full or not (args.raw_expected or args.raw_recorded),
                "--raw-expected and --raw-recorded apply only to --full")
        require(not args.full or (args.recorded and args.raw_expected and args.raw_recorded),
                "--full requires --recorded, --raw-expected and --raw-recorded")
        cases = index_cases(read_json(args.cases))
        expected = normalize_results(read_json(args.expected), cases, "expected")
        actual = normalize_results(read_json(args.actual), cases, "actual")
        report["compared_cases"] = len(expected)
        counts = Counter(name.split("/", 1)[0] for name in expected if "/" in name)
        if counts.keys() & DISTROS:
            report["distros"] = {name: counts[name] for name in sorted(DISTROS)}
        report["registered"], report["unregistered"] = differences(
            expected, actual, read_exceptions(args.exceptions, cases), cases
        )
        if args.recorded:
            raw = read_json(args.recorded)
            if args.full:
                raw_trimmed = obj(read_json(args.raw_recorded), "raw trimmed results")
                raw_full = obj(read_json(args.raw_expected), "raw full results")
                obj(raw, "recorded results")
                require(raw_trimmed.keys() == raw.keys(), "raw trimmed and recorded case names differ")
                nongraph = {name for name in expected if cases[name]["kind"] != "build_graph"}
                require(raw_full.keys() == nongraph, "raw full and expected non-graph case names differ")
                report["trimmed_absence_drift"] = trimmed_absence_drift(raw_trimmed, raw_full)
            else:
                recorded = normalize_results(raw, cases, "recorded")
                report["oracle_golden_drift"] = golden_drift(recorded, expected)
        if report["unregistered"] or report["oracle_golden_drift"] or report["trimmed_absence_drift"]:
            status = 1
    except (OSError, ValueError) as error:
        report["error"] = str(error)
        status = 2
    write_json(args.report, report)
    if status:
        print(f"solver comparison failed; see {args.report}", file=sys.stderr)
    return status


def project(args):
    value = read_json(args.input)
    if args.graph:
        require(not args.exclude, "--exclude requires case input")
        value = graph(legacy_graph(value, args.graph), args.graph)
    elif args.cases:
        value = project_results(value, read_json(args.cases), args.exclude)
    else:
        value = project_cases(value, args.exclude)
    write_json(args.output, value)
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    compare_parser = commands.add_parser("compare", help="compare protocol results")
    for option in ("cases", "expected", "actual", "report"):
        compare_parser.add_argument(f"--{option}", required=True)
    for option in ("exceptions", "recorded", "raw-expected", "raw-recorded"):
        compare_parser.add_argument(f"--{option}")
    compare_parser.add_argument("--full", action="store_true", help="check full indexes for trimming drift")
    compare_parser.set_defaults(run=compare)
    project_parser = commands.add_parser("project", help="convert legacy cases or raw oracle output")
    project_parser.add_argument("--input", required=True, help="input JSON, or - for stdin")
    project_parser.add_argument("--output", default="-", help="projected JSON, or - for stdout (default)")
    input_type = project_parser.add_mutually_exclusive_group()
    input_type.add_argument("--cases", help="case array describing case-keyed results")
    input_type.add_argument("--graph", metavar="NAME", help="project one standalone raw graph result")
    project_parser.add_argument("--exclude", action="append", default=[], metavar="CASE")
    project_parser.set_defaults(run=project)
    args = parser.parse_args(argv)
    try:
        return args.run(args)
    except (OSError, ValueError) as error:
        parser.exit(2, f"{parser.prog}: {error}\n")


if __name__ == "__main__":
    sys.exit(main())
