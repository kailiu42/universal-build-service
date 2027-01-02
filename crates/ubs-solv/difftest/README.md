# BSSolv differential tests

From the repository root:

```sh
# Pre-merge: Rust and recorded goldens only; no Perl, container, or network.
cargo test -p ubs-solv --test difftest --locked -- --exact golden_bssolv

# Nightly: recorded goldens, the live oracle, and all five sample repositories.
bash crates/ubs-solv/difftest/nightly.sh

# Regenerate golden output after reviewing the changes to golden-cases.json.
bash crates/ubs-solv/difftest/nightly.sh --bless
```

The live runner needs Docker (or `CONTAINER_ENGINE=podman`), Python 3.11+
for TOML, and the native libraries needed to build `ubs-solv-sys`. Blessing
also needs `jq`. `UBS_SOLV_IMAGE` overrides the local image tag;
`UBS_SOLV_WORKDIR` overrides `target/solv-difftest`, where the runner
writes `report.json` and transient `.solv` files. Runtime containers have no
network and mount only this working directory. Use a directory writable by
the invoking user.

The image digest and three upstream commits are pinned in
[`oracle/Containerfile`](oracle/Containerfile): Perl-BSSolv, libsolv, and
obs-build. Both implementations use libsolv's built-in `qsort_r` and the same
multi-semantics/format options. The oracle runs with `PERL_HASH_SEED=0` and
`PERL_PERTURB_KEYS=0`. Perl is never a Rust build or deployment dependency.

## Case format

The oracle reads an array of JSON cases on stdin and writes a JSON object
keyed by unique case name on stdout. Every case has a `name`, `kind` and
the fields below. See [`golden-cases.json`](golden-cases.json) for examples.

| `kind` | Additional fields |
| --- | --- |
| `expand` | `pool`, `requests` (arrays of OBS expand arguments), optional `config` |
| `whatprovides` | `pool`, `queries` (libsolv testcase dependency strings) |
| `prepare_hashes` | `pool`, `local`, optional `notready` (repo to source-name list) |
| `depsort` / `depsort2` | `dependencies`, `packages`, optional `map` and `mode` (`cycles`, `sccs`, `both`); `depsort2` also accepts `sources` |
| `gen_meta` | `subpackages`, `lines`, optional `algo` (`legacy`, `cycle_aware`) |
| `add_meta` | `base`, `input` (lines or text), `bin`, optional `packid` |
| `diffdepth` | `left` (lines), `right` (lines or text) |
| `pkg2data` | `pool`; the live runner sets `oracle_write` for a one-repo cross-read |
| `load_solv` | `bytes` (malformed test input); returns whether the repository was accepted |

`pool` takes `dist` (`rpm` by default, `deb`, `arch`, `apk`), optional
`unordered`, and ordered `repositories`. Each repository has a `name` and
either an array of BSSolv `packages` records or a `solv` path relative to
the working directory. `config` takes `prefer`, `ignore`, `conflict`,
`fileprovides`, and the boolean flags `ignoreconflicts`, `dorecommends`,
`dosupplements`, and `keepfilerequires`. For `add_meta`, BSSolv treats an
array argument as a reference to one text blob in its first element.

JSON object order is insignificant. Successful expansion package lists
and provider sets are sorted, with multiplicity retained. Provider IDs are
replaced by `[repo, name, arch, epoch, version, release]`; the libsolv system
solvable is not a package. Error text and its sequence, graph order and
cycle records, metadata lines, and `pkg2data` order/dependency strings are
compared exactly. `pkg2data` compares the BSSolv schema, not fields only
available in Rust (`hdrid` and the whole-file checksum).

## Corpus and reports

[`corpus.toml`](corpus.toml) records full package checksums, the distro
configs, and SHA-256 for the converted `.solv` snapshots. The corpus uses
real x86_64 Tumbleweed, Fedora Rawhide (including RPM rich requires),
Debian, Arch, and Alpine binaries. It is deliberately not a complete
installable repository. Failed expansions such as missing prerequisites
are compared as results, not ignored.

Checked-in base64 snapshots are package metadata, not binaries. Nightly
validates their decoded checksums instead of depending on rolling mirrors
to retain particular package revisions. It parses each pinned prjconf
with obs-build, expands every binary, samples providers, compares hashes,
sorts the in-snapshot dependency graphs, and cross-reads `.solv` written by
each implementation in the other. Both sides consume exactly the same
input snapshots and resolved project settings.

To regenerate from the original binaries, use the manifest's URLs or
point the runner at a local cache containing files under their original
names. A cached file is accepted only when its SHA-256 matches:

```sh
bash crates/ubs-solv/difftest/nightly.sh --regenerate-corpus [package-cache]
```

The image converts the verified binaries using the pinned `rpms2solv`,
`deb2solv`, `archpkgs2solv`, and `apk2solv` tools. Review and copy the
candidate `.solv.b64` files and their printed hashes into `corpus/` and
`corpus.toml`; regeneration does not overwrite the checked-in corpus.
The bracketed argument above is optional, not literal.

Any unregistered deviation, stale exception, or live-oracle golden drift
fails the runner. [`known-differences.toml`](known-differences.toml)
exceptions require an exact case name, both normalized results as JSON
strings, and a reason. Do not bless Rust output or register unexplained
regressions. `report.json` separates unregistered differences from the
registered differences and upstream golden drift for review.

## Distribution indexes and source graphs

[`real/PROVENANCE.md`](real/PROVENANCE.md) identifies the distribution
indexes behind the curated boundary cases. Their `.solv.b64` files contain
gzip-compressed snapshots; the recorded checksums refer to the raw `.solv`.
The path-filtered `solver-corpus`
job compares the checked-in BSSolv results without using an oracle container
or contacting mirrors. To run the same cases locally:

```sh
cargo test --locked -p ubs-solv --test real_corpus -- --ignored
cargo test --locked -p ubs-scheduler --lib expand::real_corpus::curated_graph -- --ignored --exact
cargo test --locked -p ubs-scheduler --test real_graph -- --ignored
```

`nightly.sh --compare` also checks the curated goldens against the live
oracle. `nightly.sh --full` acquires the complete indexes, converts them to
`.solv`, compares solver cases by distribution, and records the full source
graphs for the scheduler job. The graph oracle runs obs-build's
`Build::get_deps` with the pinned BSSolv expander and then `depsort2`; its
results include per-source dependencies or errors, order, cycles and SCCs.
For Alpine, both sides consume BuildRequires from the production APKBUILD
parser; the comparison is not a comparison of shell parsers.
The scheduler checks the same inputs through its production graph path and
exercises SCC convergence with PostgreSQL:

```sh
bash crates/ubs-solv/difftest/nightly.sh --full
export UBS_SCHED_FULL_GRAPH="$PWD/target/solv-difftest/real-full"
cargo --config 'profile.test.package.ubs-solv.opt-level=2' \
  --config 'profile.test.package.ubs-solv-sys.opt-level=2' \
  test --locked -p ubs-scheduler --lib expand::real_corpus::full_graph:: -- --ignored
cargo test --locked -p ubs-scheduler --test real_graph -- --ignored
```

Index conversion uses `prepare_index` (RPM primary/filelists, Debian
Packages, Arch repository DB, or Alpine APKINDEX). `build_graph` reads one
graph specification plus its named config and repositories from the oracle
workdir. `nightly.sh --bless-real` records candidate goldens in the workdir;
review those results before copying them into `real/`. A change in the
Rust output alone is never a reason to update a golden.
