# Temporary UBS model projection

The `recipe` column transports the serialized UBS model, never `obs-build`
profiles. This document pins provisional field names for the first parsers.
When a parser's serde model changes, update its projection and fixtures in the
same PR; do not put compatibility-only fields into production data types.

All byte strings are arrays of unsigned bytes, including strings that happen
to be UTF-8. Maps with byte keys use `[key, value]` pairs (projected in
bytewise key order). Lists retain order. Optional fields can be omitted or
`null`; an **empty but present** architecture restriction is not absent.

| Kind | Per-architecture model |
| --- | --- |
| `spec` | `{info, diagnostics, suppressed_diagnostics}`; diagnostic fields default to empty and zero |
| `recipe` | `{format, info}` or `{format, error}`; `format` is `debian`, `arch`, or `apk`; errors include `Malformed` and `ResourceLimit` |
| `prjconf` | `{config, warnings, macro_probes}`; optional `macro_probes` use the diagnostic outcomes in `CANONICAL.md` |
| `version`, `rich`, `macros` | Ordered comparisons, trees, and line outcomes in the format in `CANONICAL.md` (no field aliases or profiles) |
| `expand` | Legacy only |

## Recipe info

- Byte scalars: `name`, `epoch`, `version`, `release`, `disttag`, `url`,
  `summary`, `description`, `build_target`, `build_count_sync_tag`.
- Ordered byte lists: `dependencies`, `prerequisites`, `subpackages`,
  `exclusive_arch`, `excluded_arch`, `only_native`, `also_native`,
  `build_constraints`, `move_assets`, `dir_assets`. Alpine may use a `null`
  entry for an undefined main package. The backend representation of spec
  conflicts uses `!dep`, while ignored dependencies use `-dep`.
- Booleans: `config_dependent`, `multiversion`, `native_build`, `no_use_for_build`.
- Byte-keyed pair lists: `sources`, `patches`, `source_lists` (the last of
  these has list values). `urls` and `icons` use numeric tag indexes as JSON
  object keys. `remote_assets` contains `{url, digest, file, final_file}`.

The driver projects a spec's backend model first. To derive a filtered
profile, it reads `file_provides` from the same column's evaluated config for
the same architecture, not from the oracle or a different candidate. It
rewrites conflict prefixes only for profiles that use `-dep`, and adds the
description only when requested. Selecting a different profile does not
reparse the recipe or count as another timing sample.

## Project config

Use snake_case names. Scalars include `architecture`, `recipe_type`,
`binary_type`, `build_engine`, `release`, `release_templates`, `checkin_start`,
`release_program`, `release_suffix`, `target`, `host_arch`, `single_export`
and `raw_macros`. Ordered lists include `preinstall`, `vm_install`, `required`,
`support`, `keep`, `prefer`, `ignore`, `conflict`, `run_scripts`,
`ignore_rebuild`, `also_native`, `only_native`, `repo_type`, `pattern_type`,
`constraints`, `expand_flags`, `build_flags`, `publish_flags`, `repo_urls`,
`registry_urls`, `asset_urls`, `publish_filter`, `macros`, and `modules`.

Map fields include `substitute`, `substitute_versions`, `file_provides`
(emit an empty pair list when no files are provided), `export_filter`,
`opt_flags`, `order`, `conflict_lookup`, and
`{expand,build,publish}_flag_values`. Flag values are bytes or `null` for a
bare flag. `prefer_lookup` and `ignore_lookup` are sets represented by lists
of keys. Scalar fields absent from the model remain absent in canonical JSON.

## Registering a deviation

Existing `[[difference]]` and `[[generated]]` entries describe the **legacy**
baseline and cannot waive a new regression. Use `[[pattern]]` for a repeated
legacy deviation in a dataset: `id`, `family`, `field` (JSON Pointer, `*`
matches one segment), exact `obs_json`/`legacy_json` outcomes encoded as
JSON text, `status` (`intended` or `tracked`), `issue`, and `reason`.
An optional `case` confines the rule to one full case ID. An omitted
outcome means the field must be absent.

`[[recipe]]` describes a new, intentional budget deviation only: `id`,
`family`, full `case` ID, exact `field` pointer, exact
`legacy_json`/`recipe_json` outcomes, and nonempty `reason`. A reviewer must
approve the rationale. No entry can waive a timeout or a real-corpus limit.
