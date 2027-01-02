# Arch Linux nightly corpus

`corpus.toml` pins the original Arch Linux packaging tag archives and every
external file uploaded for each build by HTTPS URL and SHA-256. PKGBUILDs and
auxiliary files (for example, `bzip2.pc`) are used as published. Source keys
from each packaging tag's `keys/pgp/` directory are pinned separately and
uploaded under the flat `<FINGERPRINT>.asc` names that the offline Arch
builder expects. zlib and bzip2 retain the detached signatures declared by
their recipes.

| Source | Arch tag | Coverage |
| --- | --- | --- |
| zlib | `1-1.4-1` | Signed source; epoch `1`; split `zlib`, `zlib-static`, and `minizip` |
| libpng | `1.6.43-1` | Builds after zlib with the official tarball-based recipe; newer tags fetch via `git+https` |
| bzip2 | `1.0.8-6` | Signed source plus Arch-local `bzip2.pc`; compression round trip |
| libyaml | `0.2.5-3` | Builds from the PyYAML project release tarball |
| lzo | `2.10-5` | Same version as the Arch snapshot; builds the runtime from the upstream LZO tarball |
| lzop | `1.04-4` | Builds against the corpus-built `lzo`; both install from the UBS repository for the compression round trip |
| oniguruma | `6.9.10-1` | Source basename differs from package name |
| uthash | `2.3.0-1` | Architecture-independent headers; source renamed by PKGBUILD |
| which | `2.25-1` | GNU release tarball from the kernel.org mirror and executable version probe |

The libpng tarball comes from the direct download path for the
[libpng 1.6.43 release](https://sourceforge.net/projects/libpng/files/libpng16/1.6.43/).
The legacy SourceForge URL returned a 139,146-byte response in hosted CI
that failed the SHA-256 check. The direct URL returned the 1,044,076-byte
release tarball and matched the existing pin. Only the download URL changed.

The Arch `lzo` tag declares only the upstream tarball and its SHA-256
checksum, with no detached signature or source signing key.

`lock.tsv` adds base dependencies from the same
[2026-12-01 Arch Linux Archive snapshot](https://archive.archlinux.org/repos/2026/12/01/)
as [`fixtures/arch/lock.tsv`](../../fixtures/arch/lock.tsv). The original
base remains unchanged. The `prjconf` overlay adds `autoconf`, `automake`,
`diffutils`, `libtool`, and `m4`, tools the zlib recipe assumes from Arch's
`base-devel`. Each base package and detached signature was matched to the
snapshot index and verified with the existing
[`seed-keyring.asc`](../../fixtures/arch/seed-keyring.asc). No additional
Arch release keys are needed.
