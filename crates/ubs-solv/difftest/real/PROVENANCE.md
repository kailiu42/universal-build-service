# Real distribution metadata

These fixtures contain **package metadata only**: no RPM, DEB, APK, or Arch
package payloads. The package names, versions, dependencies, and index fields
come from the distribution publishers. The project configurations downloaded
from OBS or extracted from the pinned obs-build image retain their respective
upstream licensing. The openEuler project configuration is a corpus-local
build policy; it is not an upstream project configuration.
For Arch the otherwise unmodified obs-build configuration has a corpus-owned
`Prefer: dbus-broker-units` line, reflecting Arch's default D-Bus
implementation since [2024-01](https://archlinux.org/news/making-dbus-broker-our-default-d-bus-daemon/).
The Alpine obs-build configuration adds the explicit `Repotype: apk` that UBS
requires for APK projects.

## Inputs

[`manifest.toml`](manifest.toml) is the machine-readable provenance: it lists
the exact download URL and compressed SHA-256 of **every** input, project
configuration, seed set, and boundary requests. The curated samples are:

| Distribution | Target | Snapshot and metadata |
| --- | --- | --- |
| openSUSE Leap 16.0 | x86_64 | Leap 16.0 OSS; binary `primary`/`filelists` and source `primary` from download.opensuse.org. The OSS endpoint is a release URL, not a point-in-time archive; the content-addressed objects and SHA-256 pin the retrieved state. |
| openEuler 24.03 LTS SP4 | x86_64 | `OS` then `everything` binary RPM metadata and `source` primary from repo.openeuler.org. The two binary repositories remain separate. |
| Debian 13 (trixie) | amd64 | snapshot.debian.org `20260101T000000Z`, `main/binary-amd64/Packages.xz` and `main/source/Sources.xz`. |
| Arch Linux | x86_64 | archive.archlinux.org `2026/01/01`, `core` then `extra` sync databases. |
| Alpine Linux v3.22 | x86_64 | `main` then `community` APKINDEX archives retrieved from dl-cdn.alpinelinux.org on 2027-01-02. The nightly source catalog uses Alpine aports tag `v3.22.0`, commit `76769759d295378b24d0ed9a9d252dfe525cf1c0`. |

The openSUSE `systemd:mini` OBS key is based on the `mini` declaration in
`SUSE:SLFO:Main/systemd/_multibuild` at revision
`3b2cb862a1964b7ff72374132048f166`; the binary/source RPM name remains
`systemd-mini`. The `/bin/sh` and `/usr/bin/perl` file-provider configuration is
in both Leap and the worktree's SLFO prjconf. The scheduler graph uses the
public Leap project configuration, with the corpus preferring the release
compiler's `libasan8-gcc15`, `libtsan2-gcc15`, and `libubsan1-gcc15` when
the public metadata offers equal-version aliases. The staged SLFO configuration conflicts
with the public `gcc-PIE` and expects an internal build provider unavailable
in the public index. The staged directive is covered separately as a negative
solver case.

The Debian graph uses the public `Debian:13` configuration from OBS rather
than the pinned obs-build unstable configuration. The fixture removes only
`VMInstall: kernel-obs-build`: OBS supplies that package from
`OBS:DefaultKernel/deb`, outside the Debian `main` indexes, and the graph
does not boot VMs. The binary closure also retains `debootstrap` and
`lsb-release` for the scheduler's Debian build-system setup.

## Selection

The curator reads original binary records, seeds named source and binary
packages, project configuration dependencies, and the providers mentioned in
each exercise, and walks strong
dependencies by capability to a fixed point. It keeps all matching **names**
and candidates for alternatives and rich terms (the oracle, not the curator,
interprets version constraints and boolean conditions). Weak dependencies do
not recursively pull in the entire distribution; their observed packages are
seeded separately. RPM indexes are filtered to the x86 family and `noarch`;
filelists are joined by package checksum and the curated subset retains paths
needed by selected packages and the explicit file-provider cases. The same
pinned libsolv converter in the BSSolv image reads the filtered and full
inputs. The curating script does not use the Rust port to compute expectations.

The RPM graph uses source RPM BuildRequires and binary RPM source names;
it selects the latest build timestamp per source name when the index lists
multiple builds. The Debian graph preserves the original Sources stanza so
the production parser sees alternatives, architecture and profile
restrictions, qualifiers, and Build-Conflicts. The Arch graph uses the
sync database package base and its runtime, make, and check dependencies.
Alpine APKINDEX lacks build dependencies; the curated suite only uses it for
solver requests. Nightly carries the original APKBUILD input for each `main`
or `community` recipe in the pinned aports tree and uses the production APKBUILD
parser to extract build requirements for both engines. Source versions computed
by shell are preserved as expressions, not evaluated in the curator. Since
the nightly binaries are rolling and the recipe tree is pinned, the two
do not imply identical build timestamps.

The solver cases preserve split repository identities; the scheduler uses
one Arch catalog and one nightly Alpine catalog to resolve package-base
ownership across both components. The published openEuler OS and everything
indexes share identical NEVRAs for overlapping names, so the order/identity
exercises do not claim to cover conflicting versions across those repos.
The pinned Leap primary index has no nonzero epochs; the openEuler, Debian,
and Arch fixtures supply that coverage. The pinned Arch indexes exercise
soname versions, but neither contains a fractional `pkgrel`.

[`snapshots.json`](snapshots.json) records the exact count, byte size, and
SHA-256 of each raw `.solv` snapshot and the source count per graph. The
checked-in `*.solv.b64` files encode the same bytes using gzip (mtime zero,
without an original filename) followed by base64.
`real.py snapshot WORKDIR` materializes and validates those hashes without
downloading anything. `real.py fetch WORKDIR` validates input downloads under
`WORKDIR/downloads`. `real.py trim WORKDIR` regenerates curated data, leaving
the oracle goldens untouched. `real.py full WORKDIR` uses complete target
indexes plus the source data, refreshes Alpine's rolling binary indexes, and
records the actual downloaded hashes in `WORKDIR/index-digests.json`.
