<!-- SPDX-License-Identifier: Apache-2.0 -->

# Denoise upstream package corpus

`upstream.lock` pins 74 independently selected pairs of unmodified distribution
artifacts. No package or detached signature blobs are checked in. Each file has
its original upstream URL, SHA-256 and exact compressed byte count.

| Format | Full | PR | Upstream editions and boundaries |
| --- | ---: | ---: | --- |
| RPM | 18 | 4 | [openSUSE Leap 16.0 OSS (including SLFO RPMs)][leap], [Leap debuginfo][leap-debug], [openEuler 24.03 LTS][euler], its [source][euler-source] and [debug][euler-debug] repos. Zstd and xz binary payloads, gzip source RPMs, library and DWARF splits. |
| DEB | 20 | 4 | [Debian bookworm][debian], [bookworm-security][debian-security] and [bookworm-debug][debian-debug], all at `20250101T000000Z`. Point-release/security editions, shared-library and debug splits, architecture-independent binaries, and installer `.udeb` members. |
| Arch | 17 | 4 | [Arch Linux Archive][arch]. Historical xz and zstd releases, native and `any` packages, with the matching upstream detached OpenPGP `.sig` on each side. |
| APK | 19 | 4 | [Alpine v3.22 main, x86_64][alpine]. Signed APK v2, native and `noarch`, shared-library, development, documentation, terminfo and DWARF splits. The signature is the first gzip member inside each APK, not a detached file. |

## Independent oracle

Pair expectations come from listing and hashing the original named artifact
inventories, not running UBS. `Exact / exact` means identical member names and
bytes (including signature files where present). An example with different URLs
is `deb-libexpat1-security`: the main and security snapshot indexes point to
the same package bytes. `Changed / set_changed` means the original named
package inventories differ, as with versioned editions or distinct split
packages. These pairs deliberately keep names intact; they do not test that
renaming a new release to the old filename yields a tree-only or metadata-only
change. A comment directly above each lock record gives the rationale.

The selected files were downloaded and inspected before pinning:

- RPM binaries were checked against `primary.xml` package sizes and digests
  (SHA-512 for Leap and SHA-256 for openEuler). RPM header identities and
  compressor tags came from `rpm -qp`; `rpm -K --nosignature` checked
  the embedded digests, and `bsdtar -tf` listed the payloads.
- Debian files were checked against the snapshot `Packages` sizes and
  SHA-256 fields. `ar` and `bsdtar` inspected the control and data members
  and the declared `Package`, `Version`, `Architecture` and `Source` fields.
- Arch packages were listed with `bsdtar` and identified through `.PKGINFO`.
  `gpgv` checked the detached signatures against the public keys in the
  archived `archlinux-keyring` package.
- Alpine signature, control and data members were inspected separately. The
  compressed control checksum matched `APKINDEX`, `.PKGINFO`'s SHA-256
  `datahash` matched the compressed payload, and OpenSSL checked the embedded
  RSA signature with Alpine's [published release key][alpine-key].

These are provenance checks and comparison controls, not assertions that UBS
safely reuses the artifacts or authenticates distribution packages.

## Fetching

From the repository root, with Bash, curl, and Python 3.11 or newer:

```sh
bash crates/ubs-qa/e2e/denoise/fetch.sh pr /tmp/denoise-upstream-pr
bash crates/ubs-qa/e2e/denoise/fetch.sh full /tmp/denoise-upstream-full
```

`pr` selects 16 cases (approximately 4 MB downloaded); `full` includes the PR
cases and downloads approximately 26 MB. Each destination must be absent or
empty. Each pair is laid out as `<case-id>/left/<upstream-basename>` and
`<case-id>/right/<upstream-basename>`, including any adjacent `.sig`. HTTPS
transfers have redirect, time and byte bounds. The script checks the size and
SHA-256 of every package or signature before publishing the completed
destination; it never substitutes a newer revision. For openEuler it tries
the official European mirror, release repository and CDN in that order,
using the same release path and pin on each. A successful transfer with a
mismatching size or digest is rejected rather than retried elsewhere.
Leap, openEuler and
Alpine repository URLs are not timestamped snapshots. If an upstream package
is retired, select and independently inspect a named replacement instead of
loosening the hash check.

The openEuler build image in `../images.toml` pins the OCI index resolved from
`docker.io/openeuler/openeuler:24.03-lts` using
`docker buildx imagetools inspect`. Its Linux/amd64 manifest digest is
`sha256:02532e5314c8d3a026f660b2ac0ac0cb2db84a337cf08a54d278dd7ddd864526`.

[leap]: https://download.opensuse.org/distribution/leap/16.0/repo/oss/
[leap-debug]: https://download.opensuse.org/debug/distribution/leap/16.0/repo/oss/
[euler]: https://repo.openeuler.org/openEuler-24.03-LTS/OS/x86_64/
[euler-source]: https://repo.openeuler.org/openEuler-24.03-LTS/source/Packages/
[euler-debug]: https://repo.openeuler.org/openEuler-24.03-LTS/debuginfo/x86_64/Packages/
[debian]: https://snapshot.debian.org/archive/debian/20250101T000000Z/
[debian-security]: https://snapshot.debian.org/archive/debian-security/20250101T000000Z/
[debian-debug]: https://snapshot.debian.org/archive/debian-debug/20250101T000000Z/
[arch]: https://archive.archlinux.org/packages/
[alpine]: https://dl-cdn.alpinelinux.org/alpine/v3.22/main/x86_64/
[alpine-key]: https://alpinelinux.org/keys/alpine-devel@lists.alpinelinux.org-6165ee59.rsa.pub
