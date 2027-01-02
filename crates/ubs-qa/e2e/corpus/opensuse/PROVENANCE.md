# openSUSE Leap 16.0 nightly sources

[`corpus.toml`](corpus.toml) records the version, official Leap OSS source
repository URL, and SHA-256 of every unmodified SRPM: zlib, libpng16, diffutils,
dos2unix, ed, bzip2, tree, and which. The SRPMs and the additive
[`rpms.lock`](rpms.lock) build packages were checked against the official
repository metadata and RPM signatures. The public keys are shared with the
existing [Leap seed](../../fixtures/base/keys).

The seed keyring fingerprints are `1C59D66FCD52563A16933DBCFEC28EAF09D9EA69`,
`F044C2C507A1262B538AAADD8A49EB0325DB7AE0`,
`BF3F9A67D3A2FF98A73F5E07488C583D287A0027`,
`AD485664E901B867051AB15F35A2F86E29B700A4`,
`FEAB502539D846DB2C0961CA70AF9E8139DB7C82`, and
`7F009157B127B994D5CFBE76F74F09BC3FA1D6CE`.

The [Leap OSS `build-mkbaselibs` RPM](https://downloadcontentcdn.opensuse.org/distribution/leap/16.0/repo/oss/noarch/build-mkbaselibs-20260415-160000.1.1.noarch.rpm)
provides `/usr/lib/build/mkbaselibs` and its global configuration. Its SHA-256
is `24082e1cea95bf1295a703c47bb60c6e147f87c74e4ec96e162403b9422ae7ba`.
`rpmkeys --checksig --verbose` verified its RSA/SHA512 signature against the
SUSE 16 Package Signing Key (`09D9EA69`, the first fingerprint above).
The existing seed supplies `perl-base` (the interpreter and `File::Temp`,
`POSIX`, and `strict`), `filesystem`, and `rpm-build` with its `rpm` and `cpio`
dependencies. No additional RPMs are needed to run the helper. Its global
configuration has no baselibs target for plain `x86_64` RPMs; this lane does
not expect 32-bit or hwcaps output.

libpng16 builds against the corpus-built zlib development package. zlib
produces split packages rather than a binary named `zlib`. The corpus project
config omits the KVM kernel input because rootless Podman does not boot a guest.

bzip2 builds without another corpus package and installs both its CLI and
`libbz2-1`. Its compression round trip was checked against the corresponding
Leap OSS x86_64 RPMs. The source and both binary RPMs match the SHA-512 entries
in the Leap OSS metadata signed by the openSUSE Project Signing Key
(`29B700A4`); all three RPMs carry the SUSE 16 Package Signing Key (`09D9EA69`).
