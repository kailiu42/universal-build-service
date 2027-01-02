# Recipe parity driver

The temporary RFC-0013 QA driver runs the pinned `obs-build` oracle, legacy
`ubs-buildrecipe`, and (when present) the working-tree `ubs-recipe` as
subprocesses. It compares their outputs using the current
`known-differences.toml`. The driver is Apache-2.0; the oracle is a separately
licensed container context and is not linked into the driver or any parser
binary.

## Run locally

Use a Linux checkout with Rust, Git, GNU `tar` and `timeout`, Docker or Podman,
and Python 3.11 or newer for downloaded datasets. Corpus preparation also uses
distribution-specific tools (for example `bsdtar` and `zstd` for openEuler).
The first run needs network access for the image and any uncached datasets.
Set `CONTAINER_RUNTIME=podman` to select Podman explicitly.

From the repository root:

```sh
cargo run --locked --manifest-path tools/recipe-parity/Cargo.toml -- \
    run --family curated --out target/curated-parity
cargo run --locked --manifest-path tools/recipe-parity/Cargo.toml -- \
    run --family spec-leap --shard 1/4 --limit 50 --jobs 4 --out target/leap-parity
cargo run --locked --manifest-path tools/recipe-parity/Cargo.toml -- \
    run --family gen --seed 123 --limit 2000 --out target/generated-parity
cargo run --locked --manifest-path tools/recipe-parity/Cargo.toml -- \
    run --case spec testdata/recipe/limits/spec/tag-first-colon --out target/one-case
```

For `--case`, provide any directory containing a compatible `case.toml` and
inputs. See [PROTOCOL.md](PROTOCOL.md) for supported kinds and formats.

| Family | Inputs |
| --- | --- |
| `curated` | `golden`, `real-corpus`, and `limits` manifests in `testdata/recipe`; `expand` assets only exercise legacy. Buildconfig fixtures use their separate renderer test. |
| `prjconf` | Pinned project configuration snapshots |
| `spec-factory`, `spec-rawhide`, `spec-leap`, `spec-openeuler` | Distribution spec datasets, each requesting `backend` and `default` |
| `debian-dsc`, `debian-control`, `arch`, `alpine` | Distribution recipe datasets |
| `versions` | Version pairs extracted from distribution recipes |
| `gen` | Cases emitted by the legacy generator; default seed `0` and count `2000` |

Use a 1-based hash shard (`--shard i/n`) and a positive `--limit` for smaller
runs. For generated cases `--limit` sets the generator count before sharding;
recipe/version dataset preparation applies its source sampling before
sharding; spec sampling is per selected shard. `--jobs` controls the number
of concurrent parser subprocess batches; spec downloads are separately capped
at four. `--timeout-seconds` bounds each parser invocation, including
transport, defaulting to 1200 seconds.

`--rev REV` selects the locally available Git revision (default `HEAD`) of
the oracle sources and the archived legacy tree in a sparse checkout. Local
legacy sources are built when present. The new parser is always built from
the working tree and is omitted when `crates/ubs-recipe/Cargo.toml` is absent.
Commit oracle changes before running a comparison that should use them; the
driver does not build the image from uncommitted changes.

The output directory contains `run.json`, `report.md`, and `report.json`.
Corpus provenance and preparation/build logs are retained alongside them.
Keep `run.json` to rejudge with an updated registry without restarting parsers:

```sh
cargo run --locked --manifest-path tools/recipe-parity/Cargo.toml -- \
    diff target/curated-parity
```

Both commands return nonzero for a failing report. `diff` never fetches,
builds, or runs a parser. The OBS and legacy result caches are under
`target/recipe-parity/cache/`; the new parser is never cached. Cache hits
retain the original measurement samples. Remove those result caches before
running a fresh timing comparison. Downloads are stored separately under
`target/recipe-corpus/` and `target/recipe-corpus-cache/`.

## Clean-room checkout

Start in a new checkout and session, with a revision that contains the driver
and archived oracle sources. Do not open or inspect the excluded legacy or
oracle source trees:

```sh
git sparse-checkout set --no-cone '/*' \
    '!/crates/ubs-buildrecipe/' '/crates/ubs-buildrecipe/Cargo.toml' \
    '!/tools/recipe-parity/oracle/'
mkdir -p crates/ubs-buildrecipe/src
touch crates/ubs-buildrecipe/src/lib.rs
```

The legacy manifest and uncommitted empty `src/lib.rs` let Cargo resolve the
root workspace when building the new example. Do not commit the empty file
or build the legacy example from this working tree yourself. The driver
extracts the oracle context and complete legacy tree directly from Git into
`target/recipe-parity/` for black-box execution. Observe the parser behavior
through the reports and the checked-in fixtures, not through those extracted
source trees.
