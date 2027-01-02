# Real distribution corpus provenance

`cargo test --locked -p ubs-buildrecipe --test real_corpus -- --ignored`
uses local byte fixtures only. It never runs the shell, RPM scriptlets, or
downloads any source listed in a recipe. Each family has at least 15 upstream
cases. `expected.json` is canonical `obs-build` output from an offline sandbox,
not Rust output. Regenerate with `oracle/regen-golden.sh --curated [FAMILY [CASE]]`
from `crates/ubs-buildrecipe`; review and resolve any differences before
updating expected results.

See each family's source records: [project configurations](prjconf/PROVENANCE.md),
[spec](spec/PROVENANCE.md), [Debian `.dsc`](debian-dsc/PROVENANCE.md),
[Debian control](debian-control/PROVENANCE.md), [Arch](arch/PROVENANCE.md), and
[Alpine](alpine/PROVENANCE.md). The following records cover the additional
fixtures shared with the structured acceptance tests and Worker.
Ranges are one-based, inclusive, and use the original source line
numbers. Whole files and selected lines are byte-for-byte copies unless
explicitly described as a format projection.

## Project configurations

| File | Source and range | Licensing / SHA-256 |
| --- | --- | --- |
| `deploy/staging/seed/slfo.prjconf` | Existing staging seed for `SUSE:SLFO:1.2`, repository commit `0a0ba139ffd62811bb6617677202ade39c59d286`, entire vendored seed | Reuse repository seed rather than redistributing a new copy. `53f5ab8a7b48894686b8827776c7d24f74c29d79f89c41cf11744c65b443ec04` |
| `deploy/staging/seed/prjconf` | Existing staging seed for `openSUSE:Leap:16.0`, repository commit `35654d7477578f0e9a2000659a9faa7f5306fd47`, entire vendored seed | Reuse repository seed. `8074a4df84ac9d3b134a4f3e88c8fe5459b39b85de9fc79fe6774dead45108ea` |
| `prjconf/debian-12/input.conf` | [OBS Debian:12, rev 1][deb], lines 1, 4–5, 8, 10–15, 18, 20–24, 27, 39–40, 94–95, 231–238 | Functional directive excerpt; no separate upstream project-config license identified. Upstream `6292d24bc5bfe6fb6605f66a38971fc7d0306cd87897cafef1981a6658f3ed6b`; fixture `83e2b69f8445c754ca7f2011cd4976710d1f66ed0ef52ddfbae5b7dd0171be8d` |
| `prjconf/arch-core/input.conf` | [OBS Arch:Core, rev 1][arch], lines 1–16 | Functional directive data; no separate upstream project-config license identified. `c543d7b08b1b31d84e8266ec7f758b03341cd915a806d47dac241938d36157b6` |
| `prjconf/almalinux-8-module/input.conf` | [OBS AlmaLinux:8, rev 1][alma], lines 2, 5, 7–17, 19, 23 | Functional directive excerpt for `ExpandFlags: module:common`; no separate upstream project-config license identified. Upstream `fdd4122b1659fc04ebebed54d8364ccc1f7602974a5d5dd66c7b85beac8dd843`; fixture `4c867ffe4b482c255c860316702b2bd2b3bac21087e3d1a4c662d94bbdd7b7bd` |
| `prjconf/openeuler-sp4/input.conf` | [Official EulerMaker SP4 `everything` project config][euler-yaml], lines 12–43 (`Preinstall`), 44–48 (`Prefer`), 50, 54–55 (`Macros`) of the published YAML textarea | Functional projection from YAML to OBS syntax, package order and macro values unchanged. Not an upstream OBS `_config`; EulerMaker publishes YAML. No separate project-config license identified. Source snapshot SHA-256 `803f0d30540a36e85c787d1f29e97331a6908a770dadd7104b802022631fd64f`; fixture `e56263c05e01bab5a48d3a8bd8c6093137d5552d8c961c79ec4945575bcd231e` |
| `tests/upstream/configs/alpine.conf` | Existing [obs-build Alpine config][alpine-conf] at `a1d70618b41ab5bc2f31985ae20d9af106060745`, entire file | GPL-2.0-or-3.0, see `tests/upstream/PROVENANCE.md`; crate-only. `92dff7e6117fd21cf3cd8873faa8a4296476de6e41c6478c5552cd0068440343`. The test adds a separate UBS `Repotype: apk` repository layer, which upstream omits. |

## Package recipes and companion files

| Files | Source and range | Licensing |
| --- | --- | --- |
| `spec/opensuse-zlib/input.spec`, `baselibs.conf` | [openSUSE:Factory/zlib rev 94][suse-zlib] (`srcmd5=fcfea580b518d73b126fcaec64807088`), complete files for zlib 1.3.1 | The spec header explicitly follows the pristine package license (Zlib; see `ZLIB-LICENSE` from [zlib v1.3.1][zlib-license]). The companion is functional baselibs target/package data without a separate notice. |
| `spec/opensuse-python313-nogil-base/input.spec`, `_multibuild` | [openSUSE:Factory/python313 rev 53][suse-python] (`srcmd5=0f983cd715bef3009008c475f368a288`), complete files for Python 3.13.18 | The spec header explicitly follows the pristine package license; `License: Python-2.0`, see the [Python 3.13.18 license][python-license] preserved in `PYTHON-LICENSE`. `_multibuild` is the factual list of flavor names without a separate notice. |
| `spec/openeuler-sp4-zlib/input.spec` | [openEuler SP4 zlib][euler-zlib] at `bf971cacef2d2e64cecb06776184f675e10e9061` (1.2.13-7), lines 1–3, 5–7, 33, 35, 40, 42–45, 51, 53, 58, 60, 65, 67–68, 102, 107, 116, 119, 124 | Functional metadata and directives only; upstream package declares Zlib and Boost, with no separate spec notice. Full upstream `70b0fb0114c935a13ce8b6cac2a5b3bb6bdcaf69a2d9425c1ebe18550d370518`; excerpt `71f06bb2bfae9d246dada510eab1c4c0eb29004db311aa7c0b122a41cee87489`. Not an independently buildable source RPM. |
| `spec/suse-opensc-latin1/input.spec` | [openSUSE:Factory/opensc rev 15][opensc] (`srcmd5=bca23316736213892f6502e3773d9cef`), complete OpenSC 0.11.9 spec, original ISO-8859-1 bytes (names in the package descriptions) | The header follows the pristine package license (LGPL-2.1-or-later). Crate-only; `OPENSC-COPYING` is the full `COPYING` from the same revision's `opensc-0.11.9.tar.bz2`. Archive `3006ef41fb8903629f5a501eb14e4f3d67f82583d93aa6e75ebde75272291d94`; fixture `e02d6215a5552c6328d28fecc23f77405c5f9dddb8c97de0dfb699b0a184d542`. |
| `debian-dsc/bookworm-zlib/zlib_1.2.13.dfsg-1.dsc`, `debian-control/bookworm-zlib/debian/control` | [Debian zlib `1:1.2.13.dfsg-1` source descriptor][dsc] (complete, with signature); complete `debian/control` from the corresponding [Debian packaging archive][debian-tar] | The archive's `debian/copyright` (`DEBIAN-COPYRIGHT`) explicitly licenses `debian/*` under Zlib. Archive `f66cf3d4f2d7defcd4d1fd1fb0a11ee39f1e01b42ec7d059c9dc5c1695133c44`. |
| `arch/zlib-1.4/PKGBUILD` | [Arch Linux zlib `1:1.4-1` packaging][pkgbuild], complete file at commit `c00d228c3c9cb21846d09fb44c45642945de3b91` | ISC, the packaging repository's `LICENSE`, preserved as `ARCH-LICENSE`. |

Checksums of the complete redistributable recipes and companion data:

```text
7a52614fda47d0552992197f3db85f51d9937ae9e905f48eab08ed6a6224b947  arch/zlib-1.4/PKGBUILD
3d74348a9f3e9c574081b5a4f6f90bde66e2ffe5a6613f29ae88d038038c1d59  _multibuild
ad90ee1e5479c0dc469f3a07ff34fb9bf02259be12925fd98743420eb8e6fbe1  baselibs.conf
9cd58fe66ca583734d02c7b044f575689a3f84771fb1b3478f80af47fc0ad51b  debian-control/bookworm-zlib/debian/control
3fa1e6b2fc525062aa88207dda52fed8e045373c809d362fe8a2bfbf7cf515a8  debian-dsc/bookworm-zlib/zlib_1.2.13.dfsg-1.dsc
ebbfd6ee6a31424f9c3813055715e3b960f97640f74df10106b83539c42c0445  spec/opensuse-python313-nogil-base/input.spec
8bdcf305773ff9159f798775a52954011b5e17227f0c02bffa66d9d976c95fb0  spec/opensuse-zlib/input.spec
```

[deb]: https://api.opensuse.org/public/source/Debian:12/_config?rev=1
[arch]: https://api.opensuse.org/public/source/Arch:Core/_config?rev=1
[alma]: https://api.opensuse.org/public/source/AlmaLinux:8/_config?rev=1
[euler-yaml]: https://eulermaker.openeuler.openatom.cn/project/config?osProject=openEuler-24.03-LTS-SP4%3Aeverything
[alpine-conf]: https://github.com/openSUSE/obs-build/blob/a1d70618b41ab5bc2f31985ae20d9af106060745/configs/alpine.conf
[suse-zlib]: https://api.opensuse.org/public/source/openSUSE:Factory/zlib?rev=94
[suse-python]: https://api.opensuse.org/public/source/openSUSE:Factory/python313?rev=53
[euler-zlib]: https://raw.gitcode.com/src-openeuler/zlib/raw/bf971cacef2d2e64cecb06776184f675e10e9061/zlib.spec
[zlib-license]: https://github.com/madler/zlib/blob/v1.3.1/LICENSE
[python-license]: https://github.com/python/cpython/blob/v3.13.18/LICENSE
[opensc]: https://api.opensuse.org/public/source/openSUSE:Factory/opensc?rev=15
[dsc]: https://deb.debian.org/debian/pool/main/z/zlib/zlib_1.2.13.dfsg-1.dsc
[debian-tar]: https://deb.debian.org/debian/pool/main/z/zlib/zlib_1.2.13.dfsg-1.debian.tar.xz
[pkgbuild]: https://gitlab.archlinux.org/archlinux/packaging/packages/zlib/-/tree/c00d228c3c9cb21846d09fb44c45642945de3b91
