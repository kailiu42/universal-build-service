# Build recipes

`ubs-buildrecipe` parses OBS project configuration and RPM spec metadata,
expands RPM macros, and computes build dependencies without running Perl, RPM,
or a resolver process. The compatibility reference is obs-build 20261204.

Debian `.dsc` and `debian/control`, Arch `PKGBUILD`, and Alpine `APKBUILD`
metadata is read by `recipe::deb`, `recipe::arch`, and `recipe::apk` without
executing any recipe code. `RecipeParser` supports RPM (`Spec`), Debian (`Dsc`),
Arch (`Arch`), and Alpine (`Apk`).

Use `recipe::RecipeParser` for production dispatch or `recipe::parse_typed` for
a single recipe. Both parse RPM specs with the OBS backend profile.
Use `spec::SpecParser` directly for compatibility testing, selecting
`SpecOptions::obs_backend()` or `SpecOptions::obs_build()` explicitly.

## Repository configuration

Use one format across all architectures of a repository. `Type` selects the
recipe, `Binarytype` selects dependency semantics, and `Repotype` selects
repository metadata. The scheduler accepts these combinations:

| Type | Binarytype | Repotype | Source file |
| --- | --- | --- | --- |
| `spec` | `rpm` | `rpm-md` | `*.spec` |
| `dsc` | `deb` | `debian` | `*.dsc` or `debian.control` |
| `arch` | `arch` | `arch` | `PKGBUILD` |
| `apk` | `apk` | `apk` | `APKBUILD` |

UBS also accepts `Type: deb` as an alias for `Type: dsc`. The original
`_config` is preserved; `_buildconfig` and queued jobs use `dsc`. If `Type`
is omitted, `Preinstall` can select the format via `rpm`, `debianutils`,
`pacman` or `apk-tools`. An omitted `Repotype` follows `Binarytype` except
for APK, which requires `Repotype: apk` explicitly. Scheduling support
does not enable publishing or bypass mandatory Arch package signing.

## Compatibility tests

The golden tests and fuzz regression replay run offline:

```sh
cargo test -p ubs-buildrecipe --locked --test golden --test fuzz_regressions
```

From the workspace root, use `tools/recipe-parity/oracle/regen-golden.sh`
after changing a golden input. It uses Docker or
Podman and a pinned obs-build checkout in a container. `CONTAINER_RUNTIME=podman`
selects Podman explicitly. If containers cannot run locally, set
`OBS_BUILD_CHECKOUT` to a clean checkout of the pinned tag to opt into direct
host Perl execution. Do not set this variable in shared automation.

Use [recipe-parity](../../tools/recipe-parity/README.md) to compare against the
pinned obs-build oracle on curated and full distribution corpora. To compare a
single curated case without fetching a full corpus, run:

```sh
cargo run --locked --manifest-path tools/recipe-parity/Cargo.toml -- \
  run --case prjconf testdata/recipe/golden/prjconf/lists
```

See [the canonical format](../../tools/recipe-parity/CANONICAL.md) for inputs
and comparison rules.

## Generative differences

`tools/recipe-parity/oracle/gen-diff.sh` generates inputs with the strategies in
`tests/strategies/`, evaluates them in one long-running oracle process and in
Rust, and compares the canonical output. It needs Docker or Podman (or
`OBS_BUILD_CHECKOUT`, as above). From the workspace root:

```sh
tools/recipe-parity/oracle/gen-diff.sh --seed 1 --out target/recipe-gen-diff
tools/recipe-parity/oracle/gen-diff.sh --seed 1 --cases 500 --inject-difference rpm-tilde
tools/recipe-parity/oracle/gen-diff.sh --seed 1 --kinds spec,dsc,pkgbuild,apkbuild --inject-difference deps-order
```

By default `--cases` requests 2000 inputs **each** for `prjconf`, `macros`,
`version`, `rich`, `spec`, `dsc` (including `debian.control`), `pkgbuild` and
`apkbuild`. Each target gets an equal share of the remaining `--time-budget`
for generation and comparison. Unused time rolls forward. See `compare:<target>`
in `report.json` for elapsed seconds; shrinking is timed separately.

Each run first checks the oracle on every golden case. It writes `report.md`,
`report.json`, `oracle-stderr.log` and one case directory per new difference
under `cases/`. Differences with the same signature form one group; the first
input of a group is shrunk while it keeps that signature and is then checked
again in a new oracle process. The exit status is 0 if every difference is
registered, 1 for new differences, and 2 if the run is unreliable: the
self-check fails, more than 1% of oracle calls fail, a new process disagrees,
or any target runs fewer than 25% of its requested inputs.

To write just the inputs for recipe-parity, without starting the oracle, run:

```sh
cargo run --locked -p ubs-buildrecipe --example recipe-gen-diff -- \
  --emit-cases target/recipe-gen-cases --seed 1 --cases 2000
```

To triage a group, rerun it with the `--replay TARGET:INDEX` command from the
report. Then either
- fix the Rust code, or open an issue and add a `tracked` `[[generated]]`
  entry naming it, or
- for an intended difference, add a fixture under `testdata/recipe/limits/` with a
  `[[difference]]` and an `intended` `[[generated]]` entry that refers to it.

A useful case can become a golden test: move `cases/<group>/` without
`perl.json` and `rust.json` to `testdata/recipe/golden/<kind>/<name>/` (use `recipe`
for `dsc`, `pkgbuild` and `apkbuild`) and run
`tools/recipe-parity/oracle/regen-golden.sh`.
`cargo run --example recipe-gen-diff -- --in-process`
runs the harness without Perl, which only checks the protocol and generators.

## Fuzzing

From this crate directory, with `cargo-fuzz` 0.13.2 installed:

```sh
mkdir -p fuzz/corpus/macro_expand
cargo fuzz run --sanitizer none macro_expand \
  fuzz/corpus/macro_expand ../../testdata/recipe/fuzz/macro_expand \
  -- -max_total_time=60 -seed=1 -timeout=10 -rss_limit_mb=2048
```

The checked-in samples are initial edge-case inputs. Put minimized crash
inputs in `testdata/recipe/fuzz/<target>/` to replay them offline and seed that
target in CI.

## Verification

- Property tests live in `tests/properties/`, with unit properties alongside
  private helpers and the document budget. Strategies and renderers in
  `tests/strategies/` are shared with the generative differential tests.
- Commit any `proptest-regressions` file that a real failure produces.

From the workspace root:

```sh
PROPTEST_RNG_SEED=1 cargo test -p ubs-buildrecipe --locked --test properties
PROPTEST_CASES=20000 cargo test -p ubs-buildrecipe --locked
```
