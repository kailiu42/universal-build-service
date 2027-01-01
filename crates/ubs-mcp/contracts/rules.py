"""Check RFC-0007 v1 rule data, not adapter behavior.

Fixtures may include API evidence alongside request or response fields (for
example the current page revision). Evidence is not a caller-supplied argument.
"""

import base64
import binascii
import json
import re


SECTIONS = ("api", "openapi", "variants", "mcp_native", "diagnostics")
LIMITS = {
    "tools_per_page": 12, "page_default": 25, "page_max": 100,
    "text_default_bytes": 16 * 1024, "text_max_bytes": 64 * 1024,
    "binary_chunk_max_bytes": 48 * 1024, "write_body_max_bytes": 64 * 1024,
}
BOUNDED_FILES = {
    ("ubs_artifact_write", "repository_put"): "if_match_or_absent",
    ("ubs_source_write", "put_file"): "base_rev",
    ("ubs_source_write", "upload_source_blob"): "none",
}
PROFILES = {
    "structured": {"structured"},
    "page": {"structured", "page"},
    "events": {"structured", "event"},
    "text": {"structured", "text"},
    "log": {"structured", "text", "download"},
    "log_events": {"structured", "log_poll"},
    "download": {"structured", "download"},
    "text_or_download": {"structured", "text", "download"},
    "page_or_download": {"structured", "page", "download"},
    "bounded_file": {"structured", "bounded_file"},
    "discovery": {"tools_list"},
    "error": {"failure"},
}
READ_ONLY = {"page", "events", "text", "log", "log_events", "download",
             "text_or_download", "page_or_download"}
TYPES = {
    "array": list, "boolean": bool, "integer": int, "object": dict, "string": str,
}


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate rule key: {key}")
        result[key] = value
    return result


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def check_schema(schema, value, definitions, path):
    """Evaluate only the keywords used by the rule schemas."""
    if "$ref" in schema:
        check_schema(definitions[schema["$ref"].removeprefix("#/$defs/")],
                     value, definitions, path)
    if "type" in schema:
        require(type(value) is TYPES[schema["type"]], path)
    if "properties" in schema:
        properties = schema["properties"]
        for key in schema.get("required", []):
            require(key in value, f"{path}.{key}")
        for key, field in value.items():
            if key in properties:
                check_schema(properties[key], field, definitions, f"{path}.{key}")
            else:
                require(schema["additionalProperties"], f"{path}.{key}")
    if "items" in schema:
        for i, item in enumerate(value):
            check_schema(schema["items"], item, definitions, f"{path}[{i}]")
    if "minimum" in schema:
        require(value >= schema["minimum"], path)
    if "minLength" in schema:
        require(len(value) >= schema["minLength"], path)
    if "enum" in schema:
        require(value in schema["enum"], path)


def check_definitions(definitions):
    # Validate even optional branches that no single fixture traverses.
    def check(schema, parents):
        require(not schema.keys() - {
            "$ref", "type", "properties", "required", "additionalProperties",
            "items", "minimum", "minLength", "enum",
        }, "unsupported rule schema keyword")
        if "$ref" in schema:
            ref = schema["$ref"]
            name = ref.removeprefix("#/$defs/")
            require(ref != name and name in definitions and name not in parents,
                    f"bad rule schema reference: {ref}")
            require(len(schema) == 1, f"conflicting rule schema reference: {ref}")
            check(definitions[name], parents | {name})
        if "properties" in schema:
            properties = schema["properties"]
            required = schema.get("required", [])
            require(schema.get("type") == "object"
                    and type(schema.get("additionalProperties")) is bool
                    and len(set(required)) == len(required)
                    and set(required) <= properties.keys(),
                    "bad rule schema object")
            for field in properties.values():
                check(field, parents)
        if "items" in schema:
            require(schema.get("type") == "array", "bad rule schema array")
            check(schema["items"], parents)
        if "type" in schema:
            require(schema["type"] in TYPES, "unknown rule schema type")

    for name, schema in definitions.items():
        check(schema, {name})


def tools_list(case, limits):
    names = case["names"]
    require(len(names) <= limits["tools_per_page"], "tools_list.limit")
    require(names == sorted(set(names)), "tools_list.order")
    position = case.get("cursor", "0")
    require(re.fullmatch(r"[0-9]+", position) is not None, "tools_list.cursor")
    if "nextCursor" in case:
        require(len(names) == limits["tools_per_page"]
                and case["nextCursor"] == str(int(position) + len(names)),
                "tools_list.nextCursor")


def structured(case, limits):
    require(len(case["summary"].encode("utf-8")) <= limits["text_default_bytes"],
            "structured.summary")
    content = case["structuredContent"]
    if "next_cursor" in content:
        require(re.fullmatch(r"[0-9]+", content["next_cursor"]) is not None,
                "structured.structuredContent.next_cursor")


def page(case, limits):
    limit = case.get("page_limit", limits["page_default"])
    require(limit <= limits["page_max"], "page.limit")
    require(case["count"] <= limit, "page.count")
    if "cursor" in case:
        require(re.fullmatch(r"[0-9]+", case["cursor"]) is not None, "page.cursor")
        require("revision" in case, "page.revision")
    if "revision" in case:
        require(case["revision"] == case.get("current_revision"), "page.snapshot_changed")


def text(case, limits):
    try:
        original = case["source"].encode("utf-8")
        actual = case["text"].encode("utf-8")
    except UnicodeEncodeError as exc:
        raise ValueError("text.utf8") from exc
    budget = case.get("limit", limits["text_default_bytes"])
    require(budget <= limits["text_max_bytes"], "text.limit")
    offset = case["byte_offset"]
    require(offset <= len(original), "text.byte_offset")
    require(offset == len(original) or original[offset] & 0xc0 != 0x80,
            "text.byte_offset")
    end = min(len(original), offset + budget)
    while end < len(original) and original[end] & 0xc0 == 0x80:
        end -= 1
    require(original[offset:end] == actual, "text.utf8")
    require(case["truncated"] == (end < len(original)), "text.truncated")
    require(case["total_known"] == ("total_bytes" in case), "text.total_known")
    if case["total_known"]:
        require(case["total_bytes"] == len(original), "text.total_bytes")


def event(case, _limits):
    require(case["changed"] == (case.get("since") != case["etag"]), "event.changed")
    if "done" in case:
        require(case["done"] == case["finished"], "event.done")


def log_poll(case, limits):
    require(case["next_offset"] >= case["offset"], "log_poll.next_offset")
    require(len(case["text"].encode("utf-8")) <= limits["text_max_bytes"], "log_poll.text")


def failure(case, _limits):
    status, code = case["upstream_status"], case["code"]
    require(400 <= status <= 599, "failure.upstream_status")
    expected = {
        400: "invalid_arguments", 401: "invalid_token", 403: "forbidden",
        404: "not_found", 406: "encoding_required", 409: "snapshot_changed",
        412: "precondition_failed", 413: "too_large", 416: "range_not_satisfiable",
        422: "invalid_arguments", 428: "precondition_required", 429: "rate_limited",
        504: "timeout",
    }
    require(code == expected.get(status, "unavailable"), "failure.code")


def download(case, limits):
    require(case["authenticated"], "download.authenticated")
    info = case["metadata"]
    if "chunk" not in case:
        return
    chunk = case["chunk"]
    require(case["binary_requested"], "download.binary_requested")
    require(chunk["id"] == info["id"], "download.id")
    encoded = chunk["base64"]
    max_bytes = limits["binary_chunk_max_bytes"]
    require(len(encoded) <= 4 * ((max_bytes + 2) // 3), "download.chunk_bytes")
    try:
        decoded = base64.b64decode(encoded, validate=True)
    except (binascii.Error, ValueError) as exc:
        raise ValueError("download.base64") from exc
    require(0 < len(decoded) <= max_bytes, "download.chunk_bytes")
    offset, size = chunk["offset"], info["size"]
    require(offset + len(decoded) <= size, "download.bounds")
    require(chunk["if_match"] == info["etag"], "download.if_match")
    require(chunk["response_revision"] == chunk["revision"], "download.revision")
    if info["range_supported"]:
        require(chunk["status"] == 206 and not chunk["bounded_stream"], "download.range")
        require(chunk.get("range") == f"bytes={offset}-{offset + len(decoded) - 1}",
                "download.range_request")
        require(chunk.get("content_range") == f"bytes {offset}-{offset + len(decoded) - 1}/{size}",
                "download.content_range")
    else:
        require(chunk["bounded_stream"] and "content_range" not in chunk and "range" not in chunk,
                "download.bounded_stream")


def bounded_file(case, limits):
    args = case["arguments"]
    require(("body" in args) != ("body_base64" in args), "bounded_file.body")
    max_bytes = limits["write_body_max_bytes"]
    if "body" in args:
        raw = args["body"].encode("utf-8")
        require(b"\0" not in raw, "bounded_file.body")
        require(len(raw) <= max_bytes, "bounded_file.body_bytes")
    else:
        encoded = args["body_base64"]
        require(len(encoded) <= max_bytes, "bounded_file.body_bytes")
        try:
            raw = base64.b64decode(encoded, validate=True)
        except (binascii.Error, ValueError) as exc:
            raise ValueError("bounded_file.body_base64") from exc
        require(base64.b64encode(raw).decode("ascii") == encoded, "bounded_file.body_base64")
    condition = BOUNDED_FILES.get((case["tool"], args["action"]))
    require(condition is not None, "bounded_file.action")
    if_match = args.get("if_match")
    if condition == "none":
        require(if_match is None, "bounded_file.if_match")
        return
    require(if_match is not None, "bounded_file.precondition_required")
    require(len(if_match) <= 256 and re.fullmatch(r'"[!#-~]*"', if_match) is not None,
            "bounded_file.if_match")
    if condition == "base_rev":
        require(re.fullmatch(r'"[0-9]+"', if_match) is not None, "bounded_file.if_match")
    require(if_match == case.get("current_revision", '"0"'), "bounded_file.precondition_failed")


CHECKS = {
    check.__name__: check for check in (
        tools_list, structured, page, text, event, log_poll, download, bounded_file, failure,
    )
}


def patch_case(original, changes):
    """Merge fixture edits; null removes a member."""
    patched = dict(original)
    for name, value in changes.items():
        if value is None:
            del patched[name]
        elif isinstance(value, dict) and isinstance(patched.get(name), dict):
            patched[name] = patch_case(patched[name], value)
        else:
            patched[name] = value
    return patched


def run_case(rules, check, case):
    definitions = rules["$defs"]
    check_schema(definitions[check], case, definitions, check)
    CHECKS[check](case, rules["limits"])


def check_fixtures(rules):
    require(rules["fixtures"].keys() == CHECKS.keys(), "missing or unknown rule fixtures")
    for check, fixture in rules["fixtures"].items():
        accepted, rejected = fixture["accept"], fixture["reject"]
        require(accepted and rejected, f"{check}: need positive and negative fixtures")
        for name, case in accepted.items():
            try:
                run_case(rules, check, case)
            except ValueError as exc:
                raise ValueError(f"{check}/{name}: positive fixture rejected: {exc}") from exc
        for name, (source, changes, error) in rejected.items():
            require(changes, f"{check}/{name}: empty negative fixture edit")
            case = patch_case(accepted[source], changes)
            try:
                run_case(rules, check, case)
            except ValueError as exc:
                require(str(exc) == error, f"{check}/{name}: expected {error}, got {exc}")
            else:
                raise ValueError(f"{check}/{name}: negative fixture accepted ({error})")


def check_actions(contract, rules):
    active = {}
    for section in SECTIONS:
        for row in contract[section].values():
            if "exclusion" in row:
                continue
            action = (row["tool"], row["action"])
            effect = row["effect"]
            require(active.setdefault(action, effect) == effect, f"{action}: conflicting effects")

    assignments = {}
    for tool, groups in rules["actions"].items():
        for profile, names in groups.items():
            require(profile in PROFILES.keys() - {"discovery", "error"} and names,
                    f"{tool}: invalid action profile {profile}")
            for name in names:
                action = (tool, name)
                require(action not in assignments, f"{action}: conflicting result profiles")
                require(action in active, f"{action}: unknown action in result profiles")
                require(profile not in READ_ONLY or active[action] == "read",
                        f"{action}: read profile on a non-read action")
                if profile == "bounded_file":
                    require(active[action] == "write", f"{action}: bounded file profile requires write")
                assignments[action] = profile
    require(assignments.keys() == active.keys(),
            f"missing result profile for {sorted(active.keys() - assignments.keys())}")

    require(BOUNDED_FILES.keys() == {action for action, profile in assignments.items()
                                   if profile == "bounded_file"},
            "bounded file actions must exactly match the direct file writes")


def validate(contract, rules):
    require(rules["version"] == 1 and rules["rfc"] == contract["rfc"] == "RFC-0007 v2",
            "wrong rule version")
    require(rules["$schema"] == "https://json-schema.org/draft/2020-12/schema",
            "wrong rule schema dialect")
    require(rules["limits"] == LIMITS, "limits differ from the MCP v1 contract")
    require(rules["profiles"].keys() == PROFILES.keys(), "missing or unknown profiles")
    for name, references in rules["profiles"].items():
        require(len(references) == len(set(references)) and set(references) == PROFILES[name],
                f"{name}: missing or conflicting rule references")
    require(CHECKS.keys() <= rules["$defs"].keys(), "missing rule schemas")
    check_definitions(rules["$defs"])
    check_actions(contract, rules)
    check_fixtures(rules)


def verify(contract, directory):
    """Return True or raise ValueError if the operation/profile/fixture contract drifts."""
    rules = json.loads((directory / "rules.json").read_text(encoding="utf-8"),
                       object_pairs_hook=unique_object)
    validate(contract, rules)
    return True
