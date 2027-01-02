# openEuler 24.03 LTS SP5 nightly sources

[`corpus.toml`](corpus.toml) records version, official SP5 source repository
URL, and SHA-256 for each unmodified SRPM: zlib, libpng, diffutils, dos2unix,
ed, oniguruma, jq, tree, and which. [`base.lock`](base.lock) pins the binary
build root from the official SP5 `everything/x86_64` repository. The RPMs
were verified against the [SP5 release key](keys/RPM-GPG-KEY-openEuler.asc),
fingerprint `8AA16BF9F2CA5244010DCA963B477C60B675600B`.
On an official CDN timeout, the harness can retry the same locked object
from [openEuler's documented Huawei Cloud mirror](https://www.openeuler.org/en/blog/2024-10-15-boostYum/2024-10-15-boostYum).
The SHA-256 and release signature checks apply to either source.

The build-root selection includes the distribution `filesystem` bootstrap
RPM and the openEuler RPM macro packages. Preinstall includes `gmp` for
`coreutils` and `tpm2-tss` for `ima-evm-utils-libs`, as in the native SP5
RPM bootstrap smoke check. The required package list names
the already-locked RPMs whose file dependencies build expansion can miss:
`chkconfig` owns `/usr/sbin/alternatives` and `/usr/sbin/update-alternatives`,
`chrpath` owns `/usr/bin/chrpath`, `digest-list-tools` owns
`/usr/bin/gen_digest_lists`, and `man-db` owns `/usr/bin/man`.
`FileProvides` maps Valgrind's `/usr/bin/perl` requirement to the locked
`perl` RPM without adding it to every build root.

libpng selects the corpus-built zlib development package; jq selects the
corpus-built oniguruma development package. The clean openEuler client
installs runtime and tool splits without using the distribution's package
repositories.
