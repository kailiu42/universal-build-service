# Solver case protocol

A runner reads a JSON array from stdin and writes one JSON object to stdout,
keyed by unique case `name`. Each case has a `kind` and the fields below.
`--workdir DIR` supplies the base directory for repository fixture paths.
Diagnostics go to stderr. The protocol describes observable results only;
see RFC-0012 §6 for resolver semantics and [PROVENANCE.md](PROVENANCE.md)
for the audit of the recorded cases.

| `kind` | Input in addition to `name` and `kind` | Result |
| --- | --- | --- |
| `expand` | `pool`, `requests` (arrays of argument strings), optional `config` | One result per request, in input order. Success is `{ "ok": true, "packages": [...] }`, with `native` when requested. Failure is `{ "ok": false }`. |
| `providers` | `pool`, `queries` (record-syntax dependency strings) | One provider set per query, in input order. A provider is `[repo,name,arch,epoch,version,release]`; absent epoch/release is `null`. Do not include the system solvable. |
| `scheduling_maps` | `pool`, `local` repo, optional `notready` (repo to source-name list) | `binary_to_package` (same identity tuple as above), `binary_to_source`, `local_binaries`, `not_ready_sources`, and `subpackages`. The two sets are serialized as sorted arrays. Map contents are compared exactly. |
| `sort` | `dependencies` (package to list), `packages` (ordered candidates), optional `map` (dependency to producer), `sources` (candidate to source), `mode` | `order`, plus `cycles` for `cycles` (default), `sccs` for `sccs`, both for `both`. A candidate with a distinct source uses that source’s dependencies. |
| `gen_meta` | `subpackages`, `lines`, optional `algo` (`legacy` by default or `cycle_aware`) | Array of metadata lines. |
| `add_meta` | `base` lines, `input` text, `bin`, optional `packid` | Updated array of metadata lines. For compatibility `input` may also be an array whose first element is the text. |
| `depth_of_difference` | `left` lines and `right` text (or the same text-array encoding as `add_meta`) | Integer depth; zero means no difference. |
| `record` | `pool` | Ordered package records: `name`, `arch`, `evr` (`epoch`, `version`, `release`), `source`, `location`, `storage_id`, `header_md5`, `multiarch`, `annotation`, and `deps` (ordered `provides`, `requires`, `conflicts`, `obsoletes`, `recommends`, `suggests`, `supplements`, `enhances`). Missing optional fields and empty dependency lists are omitted. Epoch and header MD5 retain the recorded string values. Fields unavailable from the oracle, including whole-file checksum and header ID, are not compared. |
| `build_graph` | See below. | `packages` (source key to expansion result), `order`, `cycles`, `sccs`. |

Package arrays are sorted and retain repeated names; provider and SCC sets
ignore order and duplicate set members. `order` and `cycles` compare exactly,
as do scheduling maps, package records (including dependency string order),
and metadata lines (including spaces and line breaks). JSON object key order
is irrelevant. Expand failure can include `problem_kinds` for reporting:
`no_provider`, `conflicting_providers`, `choice`, `invalid_dependency`,
`always_conflicts`, and `conflict`. Neither those diagnostics nor error text,
problem order, or traces are checked into the golden or compared.

## Pools and expansion

A `pool` has `dist` (`rpm` by default, `deb`, `arch`, or `apk`), `repositories`
in precedence order, and optional `unordered` (boolean, default `false`; if
true, use repository priority rather than ordered shadowing). Each repo has
a `name` and either inline `packages` or a relative `solv` snapshot path. Inline
packages have `name`, `arch`, `version`, optional `epoch`, `release`, `source`,
`path`, `id`, `hdrmd5`, `multiarch`, `annotation`, and optional dependency lists
with the same names as the output `deps` fields. The input snapshots are corpus
material, not a cache interoperability contract.

Each request argument is one complete dependency or option. List direct
requirements first; `--directdepsend--` starts the ordinary requirement section.
Direct requirements favor an exact-name provider when the choice is unique.
`-name` ignores a dependency/provider for this request, `!dep` forbids
providers of the capability in this job, and `!!dep` obsoletes packages
matching the dependency by their own name and version. `--ignoreignore--`
skips the project `ignore` list, not request ignores. Unknown `--` options are
ignored. `--extractnative--` enables native extraction; a successful result
then includes `native: {"direct":[...],"indirect":[...]}` with each list sorted.
If there is no eligible multiarch metadata or no native dependency, both lists
are empty. A `foreign` provider may satisfy a dependency natively; an `allowed`
provider does so for `:any` dependencies. Substitution and prjconf parsing
happen before building the request, not in the runner.

The optional `config` controls project-wide selection:

- `prefer`: ordered package preferences. `-name` disfavors a provider;
  `consumer:name` scopes a rule to that consumer. Global rules take precedence
  over scoped matches. Positive rules use list order to break remaining ties.
- `ignore`: dependency/provider names, or `consumer:name,other` for rules
  scoped to the named consumer; ignores apply to package requirements, not
  explicit required packages in a job.
- `conflict`: `name` forbids a package; `name:other,third` declares symmetric
  exclusions between `name` and each listed package.
- `fileprovides`: map from file path to additional exact provider package names.
- `ignoreconflicts` skips installed package conflicts/obsoletes, not explicit
  request conflicts/obsoletes or project exclusions. `dorecommends` considers
  recommendations after requirements. `dosupplements` enables supplements and
  their use in provider choice. `keepfilerequires` retains RPM file requirements
  even if unprovided; non-RPM pools retain them by default. All four booleans
  default to false and can also be enabled for a single request by passing
  `--ignoreconflicts--`, `--dorecommends--`, `--dosupplements--`, or
  `--keepfilerequires--` respectively.

## Build graphs

`build_graph` uses a `pool`, optional `config`, a `binary_to_source` ownership
map, a `known_binaries` list, and a `packages` array of source inputs. Each
source has its scheduler `name`, underlying `source`, `subpacks`, and:

- `args`: the expansion arguments after project base packages, exclusions and
  substitutions have been resolved. If absent, the source remains a sort
  candidate but is not expanded or entered in the result map.
- `exclude`: implicit base package names not counted in the successful
  dependency result.
- `fallback`: original dependencies used for ordering if expansion fails.

Build the ordering edges from the successful dependencies after `exclude`, or
from `fallback` on failure. Keep only edges whose binary has a source owner or
is not in `known_binaries`. Order the candidates by name before source-aware
sorting in `both` mode. Each `*.graph-case.json` is generated by the pinned
oracle from the corresponding `*.graph.json`, repository snapshots, and
prjconf; the runner does not parse prjconf, DSC, or APKBUILD sources.

## Running and refreshing the corpus

From the repository root (Python 3.11+, `jq`, and the usual Rust build tools):

```sh
bash testdata/solver/tools/run-golden.sh cargo run --locked -q -p ubs-solv --example case-runner --
python3 -m unittest discover -s testdata/solver/tools -p test_diff.py
```

This matches the `solver-corpus` PR gate. It validates and materializes the
pinned real-index snapshots locally, runs the named runner, and writes
`target/solv-difftest/golden/report.json`. No Docker, network, or live input is
needed. For a custom comparison, run `diff.py compare --cases CASES --expected
EXPECTED --actual ACTUAL --report REPORT`. An unregistered difference or
unused exception fails the comparison. For a reviewed G2 exception, first
verify the new runner matches the oracle. Then compare with the verified
result as `expected` and the old runner as `actual`, supplying
`--exceptions known-differences.toml`. Each entry covers only the exact pair
of normalized results for the named case.

The [isolated oracle](../../tools/solver-oracle/) needs Docker or
`CONTAINER_ENGINE=podman`; `UBS_SOLV_IMAGE` sets its local image tag and
`UBS_SOLV_WORKDIR` overrides the workspace. Oracle containers run without a
network and mount only the input/output directory.

```sh
bash testdata/solver/tools/nightly.sh --compare
bash testdata/solver/tools/nightly.sh --full
bash testdata/solver/tools/nightly.sh --bless-real
bash testdata/solver/tools/nightly.sh --bless
bash testdata/solver/tools/nightly.sh --regenerate-corpus /path/to/optional-package-cache
```

`--compare` checks the pinned package and real-index corpora against the live
oracle and checks for recorded golden drift. `--full` also downloads full
indexes, checks whether trimmed-corpus absences still hold (excluding rolling
Alpine inputs), and produces the source graph artifacts for the scheduler
checks. Alpine source dependencies come from the scheduler-side APKBUILD
parser before either resolver is run. `--bless` and `--bless-real` write
**candidate** files only. Review them before replacing tracked expectations;
never bless an implementation runner’s output. Snapshot regeneration verifies
package hashes from [corpus.toml](corpus.toml) before conversion. Omit the cache
argument to download those inputs.
