# Binary acceptance corpus

[`manifest.tsv`](manifest.tsv) records each selected binary's SHA-256,
redistribution license, package identity, and coverage. The matching rows in
[`sources.tsv`](sources.tsv) give the exact upstream URLs. All 25 packages and
the one detached signature are unmodified release binaries. The only extracted
fixtures are the two kernel modules: the source table pins the containing RPM
SHA-256 and the exact `cpio` member. The corpus stores the compressed members
unchanged, including their original kernel signatures.

| Distribution and upstream repository | Coverage |
| --- | --- |
| openSUSE Leap 16.0 OSS and debug | `zstd`, `libzstd1`, and `libzstd1-debuginfo` share a source; `python313-six` is noarch; `shim` supplies an EFI member. The signed RPM v4 headers describe Zstandard payloads. |
| openEuler 24.03 LTS OS and debuginfo | `libpng`, `libpng-devel`, and `libpng-debuginfo` share a source and have epoch 2; `python3-six` is noarch; `shim` supplies an EFI member. The signed RPM v4 headers describe xz payloads. |
| Debian 13, dated Debian and Debian Debug snapshots | `libzstd1` on amd64 and arm64, `zstd` and `libzstd1-dbgsym` share a source; `python3-six` is architecture `all`; `libjpeg62-turbo` has epoch 1. |
| Arch Linux Archive and official `core-debug` mirror | `zstd` and its original `.sig`, matching `zstd-debug`, epoch-1 split packages `zlib` and `minizip`, and `python-six` on architecture `any`. The detached signature was checked against the official Arch keyring (signing fingerprint `E240B57E2C4630BA768E2F26FC1B547C8D8172C8`). |
| Alpine v3.22 `main/x86_64` CDN | `musl`, `zstd` and `zstd-libs` sharing origin `zstd`, and `py3-six` on architecture `noarch`. |

The EFI files are not copied separately: on Leap,
`./usr/share/efi/x86_64/shim.efi` links to the regular payload
`./usr/share/efi/x86_64/shim-sles.efi`; openEuler's member is
`./boot/efi/EFI/openEuler/shimx64.efi`. The matching `tcp_bbr` module compression
is Zstandard on Leap and xz on openEuler. Each fixture is below 3 MiB; total
binary size is about 11.3 MiB.

## Licensing

- Select the permissive BSD branch for Zstandard on all distributions. Leap's
  RPM header lists both the BSD-style license and GPL-2.0-only as
  `BSD-3-Clause AND GPL-2.0-only`; the
  [upstream source notice](https://github.com/facebook/zstd/blob/v1.5.7/programs/zstdcli.c)
  explicitly permits either license. The RPM includes both license texts, and
  the Arch `zstd` package includes the BSD notice for the 1.6.0 build used by
  Arch and Alpine. Debian's `libzstd` copyright also records MIT/Expat
  components.
- openEuler labels the `libpng` family `zlib` in the RPM header. The `LICENSE`
  shipped by `libpng` 1.6.40 identifies it as the PNG Reference Library License
  version 2. The Debian `libjpeg62-turbo` copyright covers the IJG, BSD, and
  Zlib terms.
- The modules identify themselves as `Dual BSD/GPL` in `.modinfo`. Select the
  BSD-3-Clause branch identified by
  [the Linux TCP BBR source](https://github.com/torvalds/linux/blob/master/net/ipv4/tcp_bbr.c).
  See the [module redistribution notice](licenses/tcp_bbr-BSD-3-Clause).
  The containing kernels are not redistributed here.
- Alpine's musl package does not carry its upstream copyright file; see the
  [musl 1.2.5 notice](licenses/musl-COPYRIGHT), from the
  [1.2.5 release archive](https://musl.libc.org/releases/musl-1.2.5.tar.gz).

## Refresh and check

`bash refresh.sh --check` hashes the local curated files (including the Arch
signature) and regenerates the package identities for comparison, without
writing fixtures or accessing the network. `bash refresh.sh` restores missing
or mismatched files from the pinned HTTPS sources, checks the recorded SHA-256
before accepting bytes, and rewrites the native identity columns. For a fixture
update, change its source pin and expected digest together; review any license
and coverage changes before regenerating the manifest. A URL disappearing from
the Arch debug mirror or Alpine CDN does not affect the offline check.

The source table's trailing fields are optional: `upstream_sha256` is used
for a detached signature or the enclosing RPM of an extracted module, and
`member` is used only for extraction.

RPM identity uses `rpm -qp`, with the version and extension removed from
`SOURCERPM`. Debian uses the control fields from `dpkg-deb`, taking the name
from `Source` if present and the binary name otherwise. Arch uses `.PKGINFO`
`pkgbase` and Alpine uses `.PKGINFO` `origin`; `any`, `noarch`, and `all` are
kept as spelled by the respective formats. Epoch defaults to zero. Package
release and version are separate, and module identity comes from ELF
`.modinfo` with the owning kernel RPM name as source. Payload values are the
RPM compressor tag or the archive compression suffix.

`UBS_BINARY_CORPUS_DIR=/path/to/output bash refresh.sh --full` adds the 330
packages in [`full.lock`](full.lock) to a copy of the curated corpus. The lock
pins 90 openSUSE Leap 16.0 packages, 90 openEuler 24.03 LTS packages, 120 Arch
packages from the 2026-11-15 snapshot, and 30 Alpine v3.22 packages. Hashes were
verified against the distribution indexes (openSUSE's published SHA-512 was
verified before computing the locked SHA-256). The expanded binaries are not
checked in. Cached bytes are checked against the lock each time before use.
Use the same directory as `UBS_BINARY_CORPUS_DIR` when running the publisher
corpus tests.

### Expanded Alpine fixtures

All 30 APKs are unmodified downloads from Alpine's official v3.22
`main/x86_64` CDN. The
[`APKINDEX.tar.gz`](https://dl-cdn.alpinelinux.org/alpine/v3.22/main/x86_64/APKINDEX.tar.gz)
and each package's control segment were verified against
[Alpine's `6165ee59` RSA key](https://alpinelinux.org/keys/alpine-devel@lists.alpinelinux.org-6165ee59.rsa.pub).
Each control checksum and package size matched the signed index, and each
compressed payload matched the `datahash` in its signed `.PKGINFO`. The lock
records SHA-256 of the full APK and the license from the signed metadata.
The Alpine CDN serves current package versions; if a pinned URL returns
HTTP 404 on a cold cache, verify the replacement against the signed index
and refresh its version, URL, and SHA-256 together.

| Boundary | Observed in the downloaded APKs |
| --- | --- |
| Install and upgrade scripts | `nginx` contains `.pre-install`, `.post-install`, and `.post-upgrade`; `dhcpcd` contains `.pre-install` and `.post-upgrade`. |
| Trigger | `fontconfig` contains `.trigger` and declares `/usr/share/fonts/*` in `.PKGINFO`. |
| Per-file PAX metadata | `fping` stores a binary `SCHILY.xattr.security.capability` attribute and an `APK-TOOLS.checksum.SHA1` record on `usr/sbin/fping`. |
| Payload links | `tzdata` hardlinks `usr/share/zoneinfo/Africa/Accra` to `usr/share/zoneinfo/Africa/Abidjan`. `fontconfig` has relative config symlinks, while `nginx` has an absolute symlink from `var/lib/nginx/logs` to `/var/log/nginx`. |
| Noarch and splits | `curl`, `libcurl`, `curl-dev`, and `curl-doc` share origin `curl`; `.PKGINFO` marks `curl-doc` as `noarch`. `cups-openrc`, `icu-data-en`, and `tzdata` are also `noarch`. |
| Package scale | `dhcpcd-openrc` is under 2 KiB compressed with three payload entries; `python3` is about 7.7 MiB compressed with 779 payload entries. |
