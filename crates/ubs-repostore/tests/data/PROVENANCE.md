The `fixture-*`, `fixture.deb`, and `widget*` packages are deliberately
synthetic unit fixtures. The RPMs contain one versioned text file; the
Debian and Arch fixtures exercise metadata edge cases such as epochs,
pre-release versions, and split-package dependencies. Regenerate the
`fixture` packages with `sh regen.sh` and a system `rpmbuild`.

`alpine-keys-2.5-r0.apk` is an upstream Alpine package used by the APK
signing and publication tests. Real-package acceptance fixtures for all
four package formats are maintained separately in the
[binary corpus](../../../../testdata/binary-corpus/PROVENANCE.md).
