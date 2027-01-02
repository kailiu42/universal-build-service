# openSUSE Leap 16.0 nightly sources

[`corpus.toml`](corpus.toml) records the version, official Leap OSS source
repository URL, and SHA-256 of every unmodified SRPM: zlib, libpng16, diffutils,
dos2unix, ed, oniguruma, jq, tree, and which. The SRPMs and the additive
[`rpms.lock`](rpms.lock) build packages were checked against the official
repository metadata and RPM signatures. The public keys are shared with the
existing [Leap seed](../../fixtures/base/keys).

The seed keyring fingerprints are `1C59D66FCD52563A16933DBCFEC28EAF09D9EA69`,
`F044C2C507A1262B538AAADD8A49EB0325DB7AE0`,
`BF3F9A67D3A2FF98A73F5E07488C583D287A0027`,
`AD485664E901B867051AB15F35A2F86E29B700A4`,
`FEAB502539D846DB2C0961CA70AF9E8139DB7C82`, and
`7F009157B127B994D5CFBE76F74F09BC3FA1D6CE`.

libpng16 builds against the corpus-built zlib development package and jq
against the corpus-built oniguruma. zlib produces split packages rather than
a binary named `zlib`. The corpus project config omits the KVM kernel input
because rootless Podman does not boot a guest.
