# `recipe-dump` subprocess protocol

`recipe-dump` is a Cargo example, not a production interface. The driver builds
each example in its own workspace and communicates using files and JSON on
standard input/output. It never imports a parser crate. The legacy example
emits canonical values described in [CANONICAL.md](CANONICAL.md). The new
example emits its serialized UBS model; canonical mapping belongs to the driver.

## Directory requests (`--batch`)

Read one JSON object per LF-terminated line from stdin:

```json
{"id":"sample","kind":"recipe","directory":"/absolute/path/to/case"}
```

Emit exactly one response with the same opaque string `id` per request. Use
stdout for protocol records only and stderr for process diagnostics. These kinds
use the existing case manifests:

| `kind` | Input |
| --- | --- |
| `prjconf` | `input.conf`; optional `configs` layers precede that file |
| `macros` | `input.macros` |
| `rich` | `input.txt` (one dependency expression per line) |
| `version` | `input.versions` (binary type plus two versions) or `input.txt` (two versions), tab-separated |
| `recipe` | `input` or `recipes` in `case.toml`; filenames select `.dsc`, `debian/control`, `PKGBUILD`, or `APKBUILD` |
| `expand` | `input.repo` and `requests` in `case.toml`; legacy only |

`case.toml` contains a nonempty `arches` array. Optional `configs` lists paths
to configuration layers in the order they should be combined. Paths are
case-relative, use `/` separators, and must not traverse out of the case
directory, including via symlinks. Read input files as bytes, not UTF-8.

For `recipe` with a `recipes` array, output one `{ "recipes": [...] }` under
each requested architecture. Its entries correspond positionally to `recipes`
and take the form of a single-recipe result for that architecture. The driver
splits these outputs into individual comparison cases. An optional
`recipe-ids.json` array of strings in the case directory gives those cases
stable IDs; it is not consumed by `recipe-dump`.

The legacy example also supports `recipe-dump KIND DIR` for existing fixture
tools, and `recipe-dump recipe DIR --measure` for the measured envelope
without a request ID. The parity driver uses the batch interface.

## Spec requests (`--spec-batch`)

Both examples receive the same NDJSON input as the spec oracle. A batch can
register configuration stacks before referring to them:

```json
{"config_set":"example-config","configs":[""]}
{"id":"sample","config_set":"example-config","arches":["x86_64"],"profiles":["backend","default"],"input":"TmFtZTogc2FtcGxlCg==","recipe_name":"sample.spec"}
```

A declaration has no `id` and produces no response. A request must specify
exactly one of inline `configs` or a previously declared `config_set`. The
configuration layers are ordered; `input`, each configuration layer, and
values of `includes` use standard padded base64. `includes` maps package
filenames to their bytes. `include_sizes` optionally describes the complete
package file manifest (name to size in bytes), even for files not sent.
Optional `obspackage`, `buildflavor`, and `recipe_name` provide the package
context. Optional `timeout_seconds` supplies the spec oracle's internal case
deadline. `profiles` defaults to `["default"]` and selects upstream views.
The new example parses once per architecture and returns its model regardless
of the requested profiles; the driver derives the views after parsing.

For spec directories, `case.toml` lists architectures with `arches`, and
`input` defaults to `input.spec`. `configs` and each value of an `includes`
table are case-relative paths. The driver encodes these into the spec wire
format; the parser example does not need to access the directory for specs.

## Responses and measurements

```json
{"id":"sample","result":{"x86_64":{}},"usage":{"input_bytes":13},"elapsed_ns":4000}
{"id":"over-limit","error":{"kind":"ResourceLimit","message":"input too large"},"usage":{"input_bytes":4194305}}
```

- A response contains exactly one of `result` or `error`. A new implementation
  should use structured errors with a stable `kind` (notably `ResourceLimit`
  and `Malformed`) and a human-readable `message`. Legacy errors may be
  strings. For a batch of recipes, architecture-specific parse errors may
  appear within the corresponding `recipes` entry instead.
- `usage` is an optional object from metric names to unsigned 64-bit values.
  Report the per-case peak across architecture runs for resource budgets.
  Use consistent names and units across runs. `resource_limits` optionally
  counts architecture runs that hit limits, including per-architecture recipe
  errors. Measure observed work, not the configured ceiling.
- Spec `elapsed_ns` totals `backend` parse time across architectures; omit it
  when `backend` was not requested. Time is monotonic nanoseconds excluding
  I/O, configuration computation, model serialization, and other profiles.
  Optional non-spec timing measures parsing only, summed across architectures.
- With the `recipes` array, each supplied measurement field (`usage`,
  `elapsed_ns`, `resource_limits`) is an array in recipe order instead of a
  scalar or object. No timing is inferred from subprocess wall time.
- Timeout, missing response, malformed NDJSON, unknown/duplicate IDs, and
  nonzero subprocess exit are distinct from successful results. The driver's
  separate wall-clock deadline covers the entire subprocess including its
  transport. Complete responses received before a wall-clock timeout are kept;
  incomplete cases are recorded as timed out.

The container oracle's wire format is also described in
[CANONICAL.md](CANONICAL.md). Its general batch uses byte-encoded requests and a
startup record, rather than accepting native filesystem paths; no host recipe
directory is mounted into the container.

## Provisional model JSON (new example)

Model byte strings are JSON arrays of integers (`0..255`); maps with byte
keys are arrays of `[key,value]` pairs. Use `snake_case` for named fields.
Serialization should not apply oracle field names or introduce upstream
profile-specific values. Update this contract and the affected driver mapping
and tests together whenever a slice changes the model.

| Kind | Value under each architecture |
| --- | --- |
| `spec` | `{"info": ModelInfo, "diagnostics": [bytes, ...], "suppressed_diagnostics": 0}` |
| `recipe` | `{"format": "debian"\|"arch"\|"apk", "info": ModelInfo}` or `{"format": ..., "error": ...}` |
| `prjconf` | `{"config": ProjectConfig, "warnings": [bytes, ...], "macro_probes": {...}}`; the probe values retain their canonical representation |
| `version`, `rich`, `macros` | Typed results as in [CANONICAL.md](CANONICAL.md) |

`ModelInfo` holds recipe metadata such as `name`, `version` and `release`,
ordered `dependencies` and `prerequisites`, `subpackages`, `exclusive_arch`,
`excluded_arch`, `build_target`, `build_count_sync_tag` and remote assets.
Preserve distinctions between absent and empty architecture restrictions.
Spec dependency bytes encode conflicts with `!` and ignores with `-`, as
documented by the provisional mapping. `ProjectConfig` uses semantic field
names; `file_provides` supplies the file-provider map used to derive spec
profiles. See [MODEL.md](MODEL.md) for the field-level mapping contract.
