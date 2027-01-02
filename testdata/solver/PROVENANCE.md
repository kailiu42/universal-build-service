# Solver fixture provenance

UBS-authored case inputs and comparisons are Apache-2.0. Published package
metadata, sample binaries, and prjconf retain their upstream terms; see
[real/PROVENANCE.md](real/PROVENANCE.md) and [corpus.toml](corpus.toml) for the
sources and checksums. `golden.json`, `real/real-golden.json`, and the four
`*.graph-golden.json` files retain only the decision fields of the previous
recordings, not upstream test code or diagnostic text.

## Case audit

The synthetic inputs were checked against the tests in the pinned oracle’s
perl-BSSolv (`9c0a99d71b50760f4375f6d6a3066b9e13089895`) and obs-build
(`a1d70618b41ab5bc2f31985ae20d9af106060745`) trees. The retained inputs use
independently defined package records, dependency edges, and metadata lines.
The existing upstream-derived in-crate tests are not part of this corpus.

| Basic case | Disposition and source |
| --- | --- |
| `preferred-and-ambiguous-rpm` | UBS: build-tool and three compiler providers with a project preference. |
| `dependency-errors-rpm` | UBS: tool, two compiler candidates and a versioned alternative with no provider. |
| `ordered-rpm-providers` | UBS: two ordered repository copies of GCC and a Clang provider; exact/versioned/absent queries. |
| `prepare-source-and-readiness` | UBS: engine/tool/data ownership and readiness across `local` and `path`. |
| `sort-cycle` | UBS: four-node graph with a virtual edge and a dependency outside the graph. |
| `sort-source-scc` | UBS: three binary names mapped to distinct source names in an SCC. Neither graph uses the upstream randomized or bootstrap graph. |
| `gen-meta-legacy-pruning` | UBS: self-path pruning and duplicate leaves under distinct origins. |
| `gen-meta-cycle-aware` | UBS: duplicate leaf reached by a cyclic and an independent path. |
| `add-meta-provenance` | UBS: prefixing source/child paths onto a base metadata line. |
| `add-meta-self` | UBS: same-package metadata with the text-array input form. |
| `changed-transitive-meta` | UBS: `root/lib/transitive` with one changed payload at the same path; distinct from the upstream `dwz/aaa` additions and removals. |
| `pkg2data-deb` | UBS: synthetic Debian `example` record, not a copied binary or test record. |
| `debian-epoch-tilde-multiarch-and-alternatives` | UBS: toolbox/fallback/helper records exercising Debian version and multiarch rules. |
| `arch-compact-epoch-and-ordered-shadowing` | UBS: compact epoch requests over ordered simulated compiler repositories. |
| `corrupt-solv-rejected` | Excluded: UBS input for the retired cross-format cache contract, not a solver-result case. Its old exception is also removed. |

The 33 real-index cases use the indicated publisher's metadata and UBS-authored
requests. Dependency strings drawn from package records and distribution
configuration are not copies of upstream test fixtures.

| Case | Evidence in the distribution fixture |
| --- | --- |
| `opensuse/rich-if` | Leap `aaa_base` and an explicit glibc conditional. |
| `opensuse/rich-or` | Leap `systemd` / `systemd-mini` alternative. |
| `opensuse/weak-off` | Leap `aaa_base` with recommendations disabled. |
| `opensuse/weak-on` | Same package, recommendations enabled. |
| `opensuse/file-requires` | `/bin/sh` and `/usr/bin/perl` routes from Leap/SLFO policy. |
| `opensuse/baselibs` | `glibc-32bit` and a versioned libc ABI capability. |
| `opensuse/systemd-bootstrap-conflict` | Leap `systemd` and `systemd-mini` co-installability. |
| `opensuse/staged-slfo-gcc-conflict` | Staged SLFO `gcc-PIE` directive and the public index. |
| `openeuler/rich-or` | `beakerlib` and openEuler `wget` / `curl` alternatives. |
| `openeuler/perl-provider-choice` | openEuler `perl(MY)` capability. |
| `openeuler/prefer-perl-module` | Same capability with a UBS preference. |
| `openeuler/openssl-epoch` | openEuler OpenSSL epoch boundary. |
| `openeuler/repository-order` | OpenSSL and Bash in OS/everything order. |
| `openeuler/overlapping-repos` | The same two capabilities queried across both publisher repos. |
| `openeuler/overlapping-repos-reversed` | Same overlapping records with repository order reversed. |
| `debian/mail-alternative` | trixie `default-mta` versus `mail-transport-agent`. |
| `debian/virtual-mail-agent` | Virtual mail-provider queries on trixie. |
| `debian/versioned-provides` | Published `debhelper-compat` capabilities queried at two levels; no copied DSC test stanza or profile fixture. |
| `debian/multiarch` | trixie `libc6` unqualified, `:any`, and `:native` queries. |
| `debian/epoch-tilde` | trixie `debhelper` and `vim` release/epoch boundaries. |
| `debian/python-bootstrap` | `python3-build` and `python3-poetry-core` closures on trixie. |
| `arch/soname-version` | Versioned Arch `libssl.so` capabilities. |
| `arch/virtual-sh` | Arch virtual `sh`. |
| `arch/epoch` | Arch `dialog` epoch boundary. |
| `arch/python-bootstrap` | Arch `python-flit-core`, `python-build`, and `python-wheel` closures. |
| `arch/prefer-zlib-in-python-bootstrap` | Same Arch requests with UBS zlib-provider preference. |
| `alpine/versioned-provides` | Alpine `so:`, `cmd:` and `pc:` capabilities. |
| `alpine/fuzzy-version` | APKINDEX BusyBox positive/negative fuzzy-version requests. |
| `alpine/file-and-provider-priority` | Alpine shell filename and command provider. |
| `alpine/install-if-off` | BusyBox/docs with supplements disabled. |
| `alpine/install-if-on` | The same request with supplements enabled. |
| `alpine/origin-split` | Alpine `libssl3` and `openssl-dev` split packages. |
| `alpine/debug-conflicts` | Alpine meta-package and debug-package conflicts. |

Each entry in `corpus.toml` defines a UBS request set over publisher records:

| Snapshot | Case selection |
| --- | --- |
| `tumbleweed-20261209` | glibc and tree; ABI and version boundaries. |
| `fedora-rawhide-fc46` | glibc, langpack and gconv; versioned capabilities and rich requests. |
| `debian-12` | `hello` and its libc provider boundary. |
| `arch` | tree and version boundaries. |
| `alpine-3.22` | musl and Bash capability and version queries. |
| `alpine-3.22-apk-v2-headers` | BusyBox, BusyBox shell split and coreutils; APK fuzzy versions, commands and package records. |

The `opensuse`, `openeuler`, `debian`, and `arch` curated graphs each use the
corresponding distribution source metadata and reviewed corpus policy, not
graph fixtures from either upstream test suite. Their `graph-case` inputs
record preprocessed requests and ownership from those same inputs. The live
Alpine graph uses the pinned aports recipe catalog as documented in
[real/PROVENANCE.md](real/PROVENANCE.md).
