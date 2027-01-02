<!-- SPDX-License-Identifier: Apache-2.0 -->

# Package denoise QA

Run from the repository root on Linux as a non-root user. `ubs-qa` invokes
`ubs-package-diff` as an external process and checks that all input files
retain their bytes, sizes, mtimes and inodes. It does not link the package
parser. `Unknown` records missing or unverified evidence; `isolation` and
`worker_failed` are harness failures, not samples.

```sh
cargo build --locked -p ubs-qa
cargo build --locked -p ubs-builder --bin ubs-package-diff
```

## Classification

With Podman or Docker and the pinned images in `../images.toml`, fetch
the upstream artifacts into a private directory, then run the native
fixture and upstream comparisons:

```sh
export UBS_PACKAGE_DIFF="$PWD/target/debug/ubs-package-diff"
export UBS_DENOISE_UPSTREAM="$(mktemp -d)"
export UBS_DENOISE_UPSTREAM_TIER=pr  # full for the whole locked corpus
bash crates/ubs-qa/e2e/denoise/fetch.sh "$UBS_DENOISE_UPSTREAM_TIER" "$UBS_DENOISE_UPSTREAM"
cargo test --locked -p ubs-qa --test denoise_classify -- --ignored
```

Use `ubs-qa denoise classify --cases DIR --diff-bin PATH --out DIR`
for locally prepared case inventories. Generate the native cases with
`python3 crates/ubs-qa/e2e/denoise/classification-cases.py DIR`.
`classification.json` records the expected and observed verdict for each
case, including failures. For the downloaded corpus, pass
`--upstream-lock crates/ubs-qa/e2e/denoise/upstream.lock --upstream-tier pr`
and use the download directory as `--cases`.
`Exact` describes the entire validated result, not a matching subset.
`ContainerOnly` is restricted to verified unbound gzip MTIME differences.
`Changed` retains signatures, release and version, source/split/debug outputs,
declared side files and install-relevant differences. See
[corpus provenance](PROVENANCE.md) for the upstream artifacts.

## Build perturbations

Use a disposable local build host with the isolation setup required by
`ubsc build`. Copy `plan.toml` and supply the per-format local targets
and pinned build profiles for RPM, DEB, Arch and APK.

For each target, add `BuildFlags: buildtime:<N>` to the trusted project's
`_config` before any `Macros:` block, replacing `<N>` with the chosen
positive Unix timestamp in decimal seconds. Set that same value as
`expected_epoch` in the plan. Confirm that the named package's `_buildinfo`
reports it as `<buildtime>`; `<revtime>` records source revision time and
does not set the build epoch.

Freeze the complete source checkout, including the recipe and all side
files, at the exact contents of the stored package. Keep the server's
expanded `_buildconfig` unchanged. An online `ubsc build` only accepts
the explicit epoch when the named buildinfo response matches the target,
recipe filename, complete source manifest and exact expanded config.
A matching recipe upload alone is not enough. Run `ubsc build` online
with normal dependency verification to create the trusted native input
lock. For an offline run, use `ubsc build --offline` (or set `offline = true`
for that plan target) with the same checkout, target and profile; `ubsc`
verifies the lock against those inputs and the cached dependencies before
using its epoch. Keep source, config and dependency bytes fixed while
varying one environmental input at a time.

```sh
target/debug/ubs-qa denoise run --plan PLAN --out EVIDENCE_DIR \
  --materialize crates/ubs-qa/e2e/denoise/materialize.sh \
  --ubsc /path/to/ubsc --diff-bin "$UBS_PACKAGE_DIFF"
```

Compare variants against a clean baseline without changing the recipe or
dependency bytes. Inspect the actual command, raw artifact digests, logged
epoch and its provenance, native identity and install evidence, and the
diagnostic reason together. A failed build is not a successful perturbation;
an unavailable locale, input, tool or isolation facility is `not_covered`,
not evidence that the corresponding result is reproducible. Missing epoch
isn't a substitute for a frozen explicit epoch. A changed RPM release due to
counter sync is expected job semantics, not archive noise.

For optional live rebuilds, use disposable projects from the
[`pod-worker.sh` scenarios](../README.md), not production. Set the server
targets in the plan and pass `--server` to opt in to `ubsc rebuild`.
Local builds and worker builds cover different paths. Do not infer staging
or KVM coverage from a local result.

## Sample and report

Provide `UBS_COMPAT_UBS_URL` and, for authenticated reads,
`UBS_COMPAT_UBS_TOKEN` in the environment. For private projects, provide a
valid `UBS_COMPAT_UBS_SESSION_COOKIE` for the read-only UI history endpoint,
which adds durable job and attempt identifiers missing from OBS history.
Use an account that can read the target's results, reasons, artifacts and
history. Run with the same target, format and profile on both sides of
an ordinary build window. The sampler does not submit the build.

```sh
target/debug/ubs-qa denoise sample --project P --repository R --arch A \
  --format rpm --profile PROFILE --out before
# Let the ordinary build workflow run, including downstream jobs.
target/debug/ubs-qa denoise sample --project P --repository R --arch A \
  --format rpm --profile PROFILE --out after
target/debug/ubs-qa denoise report --diff-bin "$UBS_PACKAGE_DIFF" --out report before after
```

Keep snapshots private: they can contain internal project names, build
history and downloadable packages. Sampling is not atomic; ambiguous job
identity, timing or runtime inputs belong in `insufficient_evidence`.
`report.json` and `report.md` group artifact pairs by format, diagnostic class
and reason separately from the deduplicated observed downstream job counts.
The report distinguishes sole and concurrent triggers; matches are not
savings. No class, including `Exact`, authorizes reuse, `Unchanged`, skipped
publication or skipped rebuilds.
