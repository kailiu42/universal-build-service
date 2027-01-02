# Contributing to UBS

Start a topic branch from the latest `main` and open one PR per issue. Include
the issue key in the PR title and the checks you ran in the description. Sign
off every commit with `git commit -s`. Do not push directly to `main`,
self-merge, or open throwaway PRs to exercise CI.

Use `area: summary` for commit subjects, wrap the body at 72 characters, and
include an `Issue: UBS-n` trailer before `Signed-off-by`.

## Domain boundaries

Modify only the crates or directories your issue owns. `architecture.toml`
lists each crate's `domain` and `allowed-dependencies`, including build and
test dependencies. API code accesses backend services through the
`ubs-backend` facade; compatibility tests use HTTP and CLI only. Coordinate
cross-domain changes through prerequisite issues and explain changes to the
dependency policy in the PR.

Where present, `allowed-closure` limits which internal crates are reachable
through the `allowed-dependencies` policy. A facade may publicly re-export
internal crates only from its `allowed-reexports` list, and those crates must
already be allowed dependencies of the facade and its consumers.
`cargo xtask check-arch` checks `pub use` and `pub extern crate` in the
facade's Rust sources. Reviewers still need to check cross-module re-exports
via `crate::`, `self::`, and `super::`, public type aliases and signatures,
macro expansions, and files referenced by `#[path]` outside the source tree.

Each domain may add dependencies in the root `Cargo.toml` under
`[workspace.dependencies]` and update `Cargo.lock` accordingly. Inherit
external dependencies in members. Changes to policy files (`architecture.toml`,
`deny.toml`, `.github/` including `CODEOWNERS`, `xtask/`, `rust-toolchain.toml`,
and `clippy.toml`)
require approval from Kai Liu (`kailiu42`).

Use the pinned toolchain from `rust-toolchain.toml`. Upgrade it in its own PR
with the accompanying lint fixes. `ubs-solv-sys` is the only crate allowed to
contain `unsafe`; each unsafe block there must have a documented safety
invariant.

Reimplement upstream behavior from its contracts and compatibility tests,
rather than translating upstream code line by line. Review license terms when
adopting source or adding dependencies. The GPL-2.0-or-later
[solver oracle](tools/solver-oracle) is only a black-box test tool, not part
of any crate or production binary. Vendored
[libsolv](third_party/libsolv/libsolv) retains its BSD-3-Clause license;
see [NOTICE](NOTICE) for the full list of exceptions.

## PR checks

Run these from the repository root:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked --features ubs-publisher/testing -- -D warnings
cargo test --workspace --locked --features ubs-publisher/testing
cargo xtask check-arch
cargo deny --locked check
```

Install `cargo-deny` 0.22.3 for the same dependency checks as CI. The
`ubs-model` XML contract tests require `xmllint` on `PATH` (`libxml2-utils`
on Ubuntu/Debian, `libxml2-tools` on openSUSE). Report verification results in
the PR. Each commit needs a `Signed-off-by` trailer. CI normally requires the
trailer email to match the commit's author email (case-insensitively).

CI accepts `support@github.com` as a sign-off only when GitHub identifies
Dependabot (account ID `49699333`) as the PR opener and the commit has the
exact author email `49699333+dependabot[bot]@users.noreply.github.com` and
committer email `noreply@github.com`. Human commits in bot PRs still need
their own matching sign-offs. Kai manually rebase-merges bot PRs after the
required checks pass and, when triggered, the Images smoke checks pass.

For changes under `deploy/`, install Python 3 with PyYAML and `jq`, then run:

```sh
bash deploy/helm/ubs/hack/install-check-tools.sh
bash deploy/helm/ubs/hack/verify.sh
```

Use `deploy/helm/ubs/templates/<component>/` for component resources. Keep
the values schema and the render matrix in step with any new values.
Run the [kind smoke checks](deploy/kind/) separately; the PR CI job does not
start a cluster.

For changes under `deploy/container/`, use the
[service image commands](deploy/container/README.md) or manually run the
**Images** workflow to build all nine smoke-test targets on Linux `amd64`.

For protobuf changes, use Buf 1.76.0 and run `buf lint crates/ubs-proto` and
`buf format --diff --exit-code crates/ubs-proto`. CI checks compatibility
against the base commit. Follow the
[worker protocol versioning rules](crates/ubs-proto/proto/ubs/worker/v1/README.md)
when evolving an existing schema.

## CI path conditions

On PRs, the CI workflow uses `cargo xtask ci-changes` to select jobs. The
`changes` job summary shows the selection and the first matching path for
each selected check. The required
checks are `fmt`, `clippy`, `test`, `arch`, `deny`, `dco`, `sqlx-offline`,
`webui`, and `fuzz-smoke`.

The `test` check always runs. On PRs that only change `webui/**`, root
`README.md` or `CONTRIBUTING.md`, or Markdown under `docs/`, it requires the
frontend contract job instead of the full Rust test shards. Changes to
`webui/openapi/ui-api-v1.json` run the API's Rust OpenAPI contract test;
changes to `webui/security-headers.json` run the `ubs-webui` Rust tests.
Any path outside this allowlist, a non-PR run, or a missing or failed
change plan requires all Rust test shards to pass.
On PRs, `test` also requires each selected `recipe-corpus`, `loom`, `miri`,
`asan-solv`, `solver-corpus`, and `source-corpus` job to pass. Unselected verification jobs
are skipped before a runner is allocated.

Paths in the table are relative to the repository root. A crate's
dependency closure includes the crate itself and its transitive workspace
dependencies through normal and build dependencies.

| Runs | Changed inputs |
| --- | --- |
| All conditional jobs except `recipe-corpus`, `solver-corpus`, and `xml-corpus` | Root `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `.cargo/**`, `xtask/**`, `.github/actions/ci-changes/**`, `.github/workflows/ci.yml`, or any path under `crates/` that no longer maps to a workspace member |
| `helm` | `deploy/helm/**`, `deploy/kind/**`, `deploy/staging/**`, `deploy/container/*.sh`, or the `ubs-admin` dependency closure |
| `proto` | `crates/ubs-proto/**` |
| `fuzz-smoke` | Dependency closures of the packages in `verify-plan.fuzz`, and their configured regression directories (including `testdata/recipe/fuzz/**`) |
| `loom` | Dependency closures of the packages in `verify-plan.loom` |
| `miri` | `ubs-solv-sys` dependency closure |
| `asan-solv` | `ubs-solv-sys` and `ubs-solv` dependency closures |
| `miri` and `asan-solv` | `.github/actions/verify-solv/**` or `third_party/libsolv/**` |
| `fuzz-smoke`, `loom`, `miri`, and `asan-solv` | `architecture.toml`, `.github/verify-tools.env`, or `.github/scripts/verify-plan.jq` |
| `source-corpus` | `ubs-source` dependency closure, including `crates/ubs-source/tests/fixtures/source-corpus/**` |
| `solver-corpus` | `crates/ubs-solv/**`, `crates/ubs-solv-sys/**`, `crates/ubs-scheduler/**`, `testdata/solver/**`, `third_party/libsolv/**`, `tools/solver-oracle/**`, `deploy/staging/seed/slfo.prjconf`, `.github/actions/ci-changes/**`, `.github/workflows/ci.yml`, `.github/workflows/solv.yml`, `xtask/src/ci_changes.rs`, `xtask/src/architecture/changes.rs`, or `xtask/src/architecture/changes/tests.rs` |
| `recipe-corpus` | `testdata/recipe/**`, `tools/recipe-parity/**`, `tools/recipe-corpus/**`, `crates/ubs-buildrecipe/**`, `crates/ubs-worker/src/executor/native_inputs.rs`, `crates/ubs-worker/src/executor/native_inputs/**`, `deploy/staging/seed/slfo.prjconf`, `deploy/staging/seed/prjconf`, `xtask/src/ci_changes.rs`, `xtask/src/architecture/changes.rs`, `xtask/src/architecture/changes/tests.rs`, `.github/actions/ci-changes/**`, `.github/workflows/ci.yml`, `.github/workflows/recipe-parity.yml`, `.github/scripts/test-gate.jq`, or `.github/scripts/test-gate-test.sh` |
| `xml-corpus` | `crates/ubs-model/**`, `crates/ubs-source/**`, `xtask/src/ci_changes.rs`, `xtask/src/architecture/changes.rs`, `xtask/src/architecture/changes/tests.rs`, `.github/actions/ci-changes/**`, or `.github/workflows/ci.yml` |

`fuzz-smoke` reports the combined result of the `fuzz-smoke-run (<package>)`
matrix, with one job per fuzz project. Each target gets `480s / target count`
across the full plan; the plan fails if that would give any target less than 20s.

`recipe-corpus` also checks formatting, Clippy, and tests for the standalone
parity driver, and runs the dataset fetcher's Python unit tests.

The filters fail open: if `changes` fails or is skipped, eligible jobs run
without path filtering. An absent verification output also runs the
corresponding job on a PR. CI runs `helm`, `proto`, `fuzz-smoke`,
`recipe-corpus`, and `solver-corpus` on pushes to `main`, scheduled runs,
and manual runs.
CI's `loom`, `miri`, `asan-solv`, and `source-corpus` jobs run only on
PRs; Loom reports a skip if no crate declares a model package. A new
commit cancels superseded PR runs in both **CI** and **Base images**.

**Verify Nightly** still runs deep property tests, long fuzzing, full Loom,
Miri, and the solver sanitizers on a schedule or on demand. **RustSec
advisories** also runs on a schedule or on demand.

[**Rolling source corpus**](.github/workflows/source-corpus.yml) checks
manifest parity against current openSUSE and openEuler data weekly and
can also be run manually.

**Images**, **Release packages**, and **Solver compatibility**
do not run automatically on PRs. **Images** and **Release packages** run
on version tags and nightly at 01:17 Beijing time (17:17 UTC the previous
day), not on ordinary pushes to `main`. Choose `main` in **Run workflow**
to publish [commit-tagged images](deploy/container/README.md#ghcr-publication)
or update the [nightly binary prerelease](deploy/release/README.md#nightly-builds).
On another branch, **Images** smoke-tests service images and publishes
only a worker QA candidate, and **Release packages** verifies unsigned
archives for both architectures without publishing. **Solver compatibility**
runs its differential check and long reader fuzz test nightly; run it
manually for the sanitizer and short fuzz jobs.

To preview the selection locally, pass NUL-separated paths from the
repository root:

```sh
printf '%s\0' crates/ubs-proto/src/lib.rs | cargo xtask ci-changes
```

## Verification (RFC-0002)

Use unit and PostgreSQL integration tests for state transitions. For
concurrent transitions, synchronize on observable progress instead of
sleeping. Test public HTTP and CLI behavior and package artifacts against
independent expectations in [`ubs-qa`](crates/ubs-qa/README.md).

Every crate with a `fuzz/` project declares a verification policy. Shared
fuzz targets must match the crate's `fuzz/Cargo.toml` and have nonempty
directories under `fuzz/regressions/`, unless the policy sets a
workspace-relative `fuzz-regressions` directory. If an existing workflow runs
the crate's fuzz project separately, set `fuzz-runner = "dedicated"` instead
of listing `fuzz-targets`. These targets are not included in `verify-plan`;
[`solv.yml`](.github/workflows/solv.yml) runs the `ubs-solv` fuzz targets with
their native sanitizer and toolchain settings.

Use `cfg(loom)`-specific dependencies for Loom. Run these from the repository
root, substituting the crate name:

```sh
PROPTEST_RNG_SEED=1 PROPTEST_CASES=2000 cargo test -p <crate>
RUSTFLAGS="--cfg loom" LOOM_MAX_PREEMPTIONS=2 cargo test --release -p <crate> loom_
cargo xtask verify-plan --json
```

For a fuzz target, source `.github/verify-tools.env` and install `cargo-fuzz` with
`cargo install --locked cargo-fuzz --version "$CARGO_FUZZ_VERSION"`, install
the pinned nightly with `rustup toolchain install "$NIGHTLY_TOOLCHAIN"`, then
run `cargo +"$NIGHTLY_TOOLCHAIN" fuzz run <target>` from the crate directory.
Avoid `ProptestConfig::with_cases(n)` in properties expected to honor
`PROPTEST_CASES`: it overrides the nightly case count.

`cargo xtask check-arch` enforces the `unsafe-lints = "strict"` policy on
`ubs-solv-sys`: unsafe operations in unsafe functions still require explicit
blocks, and each block may contain only one unsafe operation.

Miri checks the solver's Rust-side conversions; ASan runs the native solver
tests as well. With the [solver build dependencies](crates/ubs-solv-sys/README.md)
and Clang's sanitizer runtime installed, run:

```sh
source .github/verify-tools.env
rustup toolchain install "$NIGHTLY_TOOLCHAIN" --profile minimal --component miri,rust-src
cargo +"$NIGHTLY_TOOLCHAIN" miri setup
cargo +"$NIGHTLY_TOOLCHAIN" miri test --locked -p ubs-solv-sys
CC=clang UBS_SOLV_SANITIZE=address,undefined RUSTFLAGS=-Zsanitizer=address \
  cargo +"$NIGHTLY_TOOLCHAIN" test --locked -p ubs-solv-sys -p ubs-solv --target x86_64-unknown-linux-gnu
```

Use the [solver corpus](testdata/solver) to compare against the committed
golden results without running the oracle:

```sh
bash testdata/solver/tools/run-golden.sh cargo run --locked -q -p ubs-solv --example case-runner --
```

If a verification tool found the defect your commit fixes, add
`Found-by: <tool>` alongside `Issue:`, before `Signed-off-by`. Use one of
`proptest`, `fuzz`, `loom`, `miri`, `asan`, or `diff`.

### Real-world corpus and full-dataset E2E

**Development-time boundary corpus (path-filtered PR CI).** Every change to an
external input parser, validator, solver, builder, or publisher must include
tests against curated upstream fixtures. Synthetic unit tests may supplement
these fixtures but cannot replace them.

- **Provenance.** RPM corpora must cover both openSUSE (Leap 16.0 / SLFO) and
  openEuler (24.03 LTS). Use official upstream fixtures for Debian, Arch,
  Alpine, and Yocto. Record the source URLs, distribution and package
  versions, SHA256 checksums, and any trimming in `PROVENANCE.md`.
- **Boundary coverage.** Use at least 15 representative upstream samples
  per core parser, typically 15–30 and more where needed. Do not pad the set
  with trivial `hello`-style packages. Cover boundaries relevant to the input:
  non-UTF-8 or Latin-1 text; multi-subpackage specs with no main binary RPM;
  complex `%if`, multiline `Macros:`, and `_multibuild`; pre-1997 changelog
  dates, time zones, and out-of-order entries; usrmerge and `/run/*` mount
  traversal; rich dependencies, conflicts, and strongly connected component
  (SCC) cycles; epochs, debuginfo, and zstd payloads; large `_meta` files and
  `_result` responses with 1,000 or more packages.
- **Upstream parity.** Use upstream golden results or differential checks
  where available. Fix UBS when it disagrees on valid upstream input; do not
  change the fixture to match UBS behavior.
- **CI selection.** Keep fixtures under the owning crate or in an explicitly
  matched shared directory such as [`testdata/recipe/`](testdata/recipe/).
  Ensure `cargo xtask ci-changes` selects the corpus tests when either the
  fixtures or the code they exercise changes. If you add a dedicated job,
  wire it into path selection and update
  [CI path conditions](#ci-path-conditions).

**Periodic full-dataset E2E (nightly or weekly).** Verify core pipelines on
complete distribution datasets in scheduled jobs that can also run on
demand. These runs are not required PR checks. A one- to three-package
mini-corpus does not substitute for any full-dataset run.

- Run solver and scheduler checks against complete openSUSE and openEuler
  repodata.
- [**Recipe parity**](.github/workflows/recipe-parity.yml) compares the
  curated and full recipe datasets nightly or on demand. Each family and
  shard publishes a Markdown and JSON report.
- Build and publish real artifacts across supported formats, then install
  them from the published repositories with native clients (`zypper`, `dnf`,
  `apt`, `pacman`, and `apk`, as applicable).
- Run KVM, Podman, and `pesign` smoke checks and exercise the staging Verify
  projects described in the [Staging runbook](deploy/staging/README.md).

## Database development

Integration tests start isolated PostgreSQL 17 and Valkey 8.1 containers via
Docker. Without Docker, set `UBS_TEST_DATABASE_URL` to a PostgreSQL test role
with `CREATEDB` and access to the `postgres` maintenance database, and set
`UBS_TEST_REDIS_URL` to a Valkey test service. Do not use production services.
When testing `ubs-db` by itself, enable `--features testing,redis`.
The TLS fixtures require Docker to control the server's CA and authentication.
The PostgreSQL TLS test skips when `UBS_TEST_DATABASE_URL` is set; the Valkey
TLS test skips when `UBS_TEST_REDIS_URL` is set. With Docker enabled, run the
Valkey TLS test using `cargo test -p ubs-db --features testing,redis --test redis_tls`.

After adding a migration or changing a checked SQL query, install `sqlx-cli`
0.9.1 and point `DATABASE_URL` at a disposable PostgreSQL 17 database:

```sh
UBS__DATABASE__URL=postgres://postgres@127.0.0.1:5432/ubs \
  UBS__DATABASE__SSL_MODE=disable cargo run --locked -p ubs-admin -- migrate
SQLX_OFFLINE=false cargo sqlx prepare --workspace -- --all-targets --all-features
SQLX_OFFLINE=false cargo sqlx prepare --workspace --check -- --all-targets --all-features
```

Commit the regenerated `.sqlx/` metadata. In a deployment, use
`ubs-admin migrate --config /etc/ubs/admin.yaml` and supply the password via
`database.password_file`, not in `database.url`. Use `--status` to inspect
pending migrations without applying them. Keep the default `verify-full` for
remote servers and set `database.ssl_root_cert_file` for a private CA.
Only disposable local services should use `database.ssl_mode: disable`.
PostgreSQL listeners and session advisory locks require a direct connection
or a session pooler, not a transaction pooler.

### Upgrade search on an existing database

1. As the migration role, run
   `ubs-admin search preflight --config /etc/ubs/admin.yaml`. This reads the
   catalog without installing anything. Missing search indexes are expected
   before the upgrade; resolve unavailable `pg_trgm`, insufficient install
   privileges, and invalid indexes before continuing. If an authorized role
   preinstalls `pg_trgm`, its `gin_trgm_ops` operator class must be on the
   migration role's search path.
2. Run `ubs-admin migrate --config /etc/ubs/admin.yaml`, then rerun preflight
   and confirm the search indexes are valid. If a concurrent index build was
   interrupted, verify that no migration is still running and that the index
   is invalid. Follow the corresponding migration's `DROP INDEX CONCURRENTLY`
   recovery instruction and rerun `migrate`; do not drop a valid index.
3. Run `ubs-admin search backfill --config /etc/ubs/admin.yaml --batch-size 250`.
   A restart resumes the last committed batch. This queues versioned requests
   on `search.backfill.v1`; only the projection workers with source and
   publication volume access can complete them. `Pending` and `Completed`
   describe current versions when scanned, including empty projections in
   `Completed`. `Stale` counts superseded requests still active when their
   task ID was scanned. Queuing a request does not count as completion.
   All counts are progress observations, not a readiness check: a new HEAD
   or snapshot can appear behind the cursor even when `Pending` is zero.
4. Upgrade `repostore` first, then `scheduler`, so new build files get
   provenance at import. Let jobs scheduled before the upgrade drain.
   Keep the old publisher running for withdrawals. On each repository
   volume, run `ubs-backend publisher --check-search-provenance` with the
   publisher's configuration. If the check reports missing or conflicting
   evidence, rebuild and publish the affected packages or withdraw their
   old results through the existing controls. Do not edit sealed snapshots.
   Drain the old publishers and run the check again on every shard before
   starting the new publisher. Never run old and new publishers concurrently
   against the same volume.
   Deploy `srcstore` on all source shards and let the consumers process the
   queue. Run another backfill sweep to pick up changes behind the checkpoint
   or retry requests that did not complete. A served v1 snapshot whose files
   have matching build receipts can be backfilled in place without another
   build or publication. Only metadata present in that snapshot is indexed.
5. For cutover, pause and drain writes that change source HEADs, publication
   pointers or which objects are live. Keep projection consumers running.
   With a single backfill operator, finish any interrupted sweep, then run
   `search backfill` again from the beginning. If anything is pending, let
   consumers complete it and repeat full sweeps until one started and
   finished under the write pause reports `Pending: 0`. Only then enable
   search readers and resume writes. If writes resume early, repeat this
   cutover before exposing volume-backed results.

## Observability

Initialize stderr logging once per process through `ubs-telemetry`. Explicit
log filters take precedence over `RUST_LOG`; stdout remains available for CLI
output. Libraries emit events and metrics without installing global state.

Use metric names of the form `ubs_<component>_<name>_<unit>`; do not use project
names, package names, or usernames as labels. Keep `/livez`, `/readyz`, and
`/metrics` on an internal admin listener (conventional port 9464), not on the
public Gateway. Workers should bind this listener to loopback by default.
Liveness reports that the server is running; readiness reports whether its
registered dependencies are usable.
