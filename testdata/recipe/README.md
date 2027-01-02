# Recipe parser fixtures

These inputs and snapshots are shared by the legacy parser tests and the
temporary [parity driver](../../tools/recipe-parity/README.md).

| Directory | Contents |
| --- | --- |
| `real-corpus/` | Curated distribution inputs, pinned oracle expectations, and per-source license and provenance |
| `golden/` | Authored behavior examples with `case.toml` and pinned oracle expectations |
| `limits/` | Authored boundary cases for parser budgets and diagnostic retention |
| `fuzz/` | Minimized regression inputs, grouped by fuzz target; replayed by the legacy crate and CI |
| `datasets/` | Locks and provenance for full distributions; fetched inputs are cached under `target/`, not checked in |

Read each directory's `PROVENANCE.md` before reusing inputs. The `obs-build`
source fixtures, adapted upstream test vectors, and the crate-only OpenSC
fixture are not part of the shared corpus. `expand` inputs are for legacy
regression only: the new parser has no reference dependency expander.
