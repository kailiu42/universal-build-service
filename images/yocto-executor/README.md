# Yocto executor image and runner

The Scarthgap executor contains a pinned oe-core tree.
`build.sh` exports the matching reference BitBake snapshot separately. Use
the OCI manifest digest from `build.sh`'s output for a container
execution, or the kernel, initramfs and read-only rootfs from the same manifest
for a KVM execution. The runner is a standalone GPL-2.0-only subprocess; neither
BitBake nor the runner is linked into the UBS binaries.

## Job interface

Invoke the image with `resolve`, `plan`, `fetch`, or `build`. Pass one UTF-8 JSON
object on stdin. The image determines the release; a request cannot change it.

```json
{
  "schema_version": 1,
  "bitbake_commit": "6b443060ee96a62efb94723c97f22b51c9b20507",
  "core_project": "Yocto:oe-core",
  "machine": "qemux86-64",
  "distro": "nodistro",
  "layers": [
    {"project": "Test:meta-demo", "mount": "demo", "subdir": "."}
  ],
  "targets": ["core-image-minimal"],
  "local_conf": "",
  "jobs": 8,
  "revisions": {}
}
```

The bundled oe-core `meta` comes first and uses the `core_project` name (default
`ubs:oe-core`) in the report. Extra layers follow in the supplied order. Mount
each source tree read-only at `/ubs/layers/<mount>`; `subdir` is relative to the
source tree root (default `.`). Mount `/ubs/downloads` read-only, even when empty.
Mount a fresh private writable workspace on `/ubs/work` per job. The worker's
rootless Podman launcher bind-mounts a directory from the worker filesystem;
direct invocations require XFS or ext4. `TOPDIR`, `TMPDIR`, `DL_DIR`, the layer
and tool paths are identical between jobs.

Select `bitbake_commit` from the immutable build context. The trusted caller
stages that source snapshot in `/ubs/bitbake/source` with a sibling `commit`
file identifying the verified snapshot and mounts the parent read-only. The
runner fails if the mount or commit does not match; it never falls back to a
bundled BitBake copy. In the guest use `ubs.share=bitbake`.

For KVM, attach the read-only rootfs as the first virtio disk and a fresh ext4
job disk as the second. Start without a NIC, using the matching kernel and
initramfs. Boot with `root=/dev/vda rootfstype=ext4 ro init=/opt/ubs/guest/init
console=ttyS0 ubs.mode=build ubs.output=PORT ubs.progress=PORT` with the
worker's attempt-specific vsock ports. For each input share, set
`ubs.share=NAME` and attach `ubs-NAME` as its virtiofs tag. Enforce read-only
inputs on the host as well as in the guest. Guest init reads `request.json`
from the job disk. The guest streams the runner's report, logs, cache files
and artifacts to the worker over vsock; the worker never mounts the job disk
after launch. The serial console is for diagnostics, not settlement.
For preparation modes, select `ubs.mode=resolve|plan|fetch` and omit
`ubs.progress`; `ubs.output` remains required. The guest has no external
connectivity; only use it for source stages whose inputs are locally available.

- `resolve` produces a map of BitBake `PN` to resolved commit; pass the map as
  `revisions` when planning and executing. The runner validates the effective
  BitBake configuration, including generated revision overrides.
- `plan` produces the `YoctoPlanOutput` JSON. The controller validates the
  untrusted report before storing it as `plan.json.zst`. For change attribution,
  optionally pass `previous` with the previous plan's `units`, `layers` and
  `revisions`, a `sigdata` map (`unit` → `do_task` → input file under
  `/ubs/previous`), and `layer_paths` (`project` → changed relative paths).
  Include the current and previous layer `commit` fields to identify source
  revision changes. Per-task signature inputs and differences are stored under
  `/ubs/work/tmp/ubs-sigdata`. The report's dependency graph orders build
  units, not individual tasks. When several units form a loop solely because
  later packaging or SPDX tasks depend on each other, the plan retains the
  declared build-provider prerequisites inside the loop and all edges outside
  it. BitBake still uses the complete task graph for signatures and execution.
  Each unit's `sstate` maps setscene task names to the native archive `path`
  and the `method`, `taskhash`, and `unihash` used to locate it. `pr_series`
  lists the `version` and `pkgarch` keys needed by its packaging task.
- `fetch` accepts `downloads`, a map from BitBake `PN` to the requested
  `downloads` records from the plan. An empty-string key selects the global
  uninative archive. Its v1 report contains `downloads` (each with `filename`,
  `source_uri`, `sha256`, and `size`) and `failures` (a map from BitBake `PN`
  to an error message, using the empty key for uninative). Files are listed
  once even if multiple recipes share them. A recipe failure does not stop
  other recipes or change the report's exit code. Only the regular files listed
  in the result can be collected from `/ubs/work/downloads`.
  A shared Git archive keeps its BitBake filename and is listed only if its
  final contents satisfy every requested revision and branch. For versioned
  non-Git archives the runner relies on BitBake's native fetch for one set of
  revision constraints; it rejects different sets for the same filename.
  The runner rejects `gitsm://`: its
  implicit submodules are not declared in `SRC_URI` and cannot be enumerated
  from metadata in the offline planner.
  When shallow Git reads are enabled but shallow archive generation is
  disabled, a stale shallow archive does not block a validated full archive.
  The offline build stages the full clone in its private workspace without
  modifying the shared mirror or disabling shallow reads for other sources.
- `build` passes the configured targets to one `bitbake -k`, keeping
  independent targets running if one fails. Optional `units` restricts which UBS units the job
  may report. Artifact paths are relative to `/ubs/work/artifacts`.
  Build requires a `check_policy` object, for example
  `{"project_enabled":true,"overrides":[{"layer":"Test:meta-demo","recipe_path":"recipes-demo/foo/foo.bb","enabled":false}]}`.
  Use an empty `overrides` array to apply the project setting everywhere.
  Each override identifies the selected recipe by layer project and path
  relative to its source mount root (including any layer `subdir`). All variants
  of that recipe share the decision. The policy also applies to dependencies;
  a virtual target uses the recipe BitBake selected to provide it. Unmatched
  overrides have no effect. Preparation requests do not take `check_policy`.
  For excluded recipes the runner uses BitBake's native `noexec` for independent
  `do_check`, `do_test`, and `do_ptest` tasks, skipping both the task body and its
  pre- and post-functions. Package QA and normal ptest build and install tasks
  are unaffected.
  An explicit target for an excluded test task (for example, `foo:check`)
  or an output-producing test task conflicts with the exclusion.
  Native signatures, hash equivalence, and sstate reuse are unchanged.
  Per-unit logs distinguish `skipped_by_policy` from `covered by setscene`.
  For excluded dependencies outside the reported units, those decisions
  appear with the unit and task name in the job log.
  With an explicit `units` list, build may also connect to a job-local Unix
  stream at `/ubs/sockets/progress`. Each UTF-8 JSON line contains a `unit`,
  its `completed` and `total` runqueue task counts (including final skips
  after an sstate restore), and optionally both `sstate_hits` and
  `sstate_queries`, for example:
  `{"unit":"recipe:native","completed":2,"total":5,"sstate_hits":3,"sstate_queries":8}`.
  The optional pair is an unsigned 64-bit cumulative snapshot for the whole
  build attempt, not for the named unit. Each native BitBake `Sstate summary`
  contributes `Local + Mirrors` hits out of `Wanted` queries, excluding
  `Current`. The pair is omitted until measured; an observed summary with no
  queries is distinct from no measurement. A snapshot may be sent without a
  change in the unit's task counts. The runner omits progress if it cannot
  determine the task counts and drops updates instead of waiting for a reader.
  A final update may be missing; use the stdout report for outcomes.
  Build also collects BitBake task lifecycle messages and available task
  output into bounded `/ubs/work/logs/<unit>.log` parts for the listed units.
  A check actually skipped by this policy is marked `skipped_by_policy`;
  a check covered by BitBake's sstate restore is not a policy skip.
  A unit without attributed events has no part. These files are diagnostic,
  including on partial failure; they do not replace stderr or change the
  stdout report. Other modes and builds without `units` do not emit these
  parts or connect to the progress socket.

Exit zero means a complete report is available, not that every recipe or
build unit succeeded. All four modes emit a single v1 JSON report on stdout; diagnostic
output uses stderr. `plan` also writes
`/ubs/work/targets.json` as `{"schema_version":1,"targets":{"virtual/kernel":"linux-yocto"}}`.
It maps resolved configured targets to report units using BitBake's native
provider selection; skipped or aggregate targets are not included.
Do not trust the runner, a recipe, or a produced path when
importing reports or uploading files. Scope cache and source permissions outside
the sandbox, and never expose host-service sockets or credentials to the job.

## Isolation and caches

`plan` and `build` must run without external routes. `resolve` and `fetch`
use native BitBake transports with the image's standard trust roots;
the executor does not accept a proxy URL or CA. The caller must enforce
the network boundary; a BitBake configuration variable is not one.
Fetch uses strict checksums and generates Git mirror tarballs. In both networked
modes, a native BitBake `PREMIRRORS` rule first tries HTTP archive sources on
the same host over HTTPS. If an origin does not support HTTPS, configure a
working HTTPS `PREMIRRORS` entry in the composition's `_yocto` `local_conf`
and ensure the caller allows the relevant source origins.

Stage available native sstate files under the read-only `/ubs/sstate-mirror`.
The runner reads this mirror with `file://`; new archives are written only to
`/ubs/work/sstate-cache`. No cache service is exposed to the job. Native
hash equivalence and PR services use job-private state and have no upstream.
Optional `/ubs/work/cache-seed.json` contains `schema_version: 1` and a
`hashes` array of `{method,taskhash,unihash,outhash?}`. For a feed build it
also has a `pr` array of `{version,pkgarch,current}`; `current` is a
`{checksum,value}` revision or `null` for a staged, absent series. A build
with a complete report writes `cache-delta.json` containing ordered `hashes`
(`kind` is `equivalence` or `output`) and `pr` observations
(`version`, `pkgarch`, `expected` and `append`). A reused revision has
`append: null`. Hash-only builds return no PR observations.

Enable `cache.parse: true` only for serialized plans within a single trust
domain and mount the domain's writable parse cache at `/ubs/parse-cache`.
Replacing the read-only layer tree at the same mount path without changing
unmodified file inodes, timestamps and sizes preserves cache hits.

## Verification

From this directory, run `python3 -m unittest discover -s tests` for
input/config checks. For each release, `./build.sh RELEASE` produces the
manifest, separate reference BitBake snapshot, and OCI/VM files under `out/`.
Distribute the release directory as a unit: its manifest records the OCI
manifest digest and the digest of every file. To stage a published bundle,
verify the bundle checksum before extracting it, then verify the individual
files against `manifest.json`. Import `image.oci.tar` locally, or copy the
OCI archive to the installation registry without changing its manifest
digest; pin deployments to the resulting `repository@sha256:…` reference.
The contract harness checks
the exported files against that manifest, imports the OCI archive, and runs
with the extracted BitBake snapshot mounted read-only and the fixture layer
from `tests/meta-ubs-test`. Before
testing offline, populate the repository's Cargo cache (`cargo fetch --locked`
from the repository root) and seed the archive with
`sh tests/seed-uninative.sh RELEASE DOWNLOAD_MIRROR`. Then run
`YOCTO_TEST_MIRROR=DOWNLOAD_MIRROR ./test-contract.sh RELEASE --network=none`.
Set `YOCTO_OUTPUT` if the release bundles are outside `out/`.
The harness passes runner output through the corresponding `ubs-model` Rust
deserializer and does not permit an external network in the executor.
