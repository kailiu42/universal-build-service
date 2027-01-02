These unmodified zlib packages exercise the native RPM, Debian, and Arch
header readers without network access. The upstream library is copyright
Jean-loup Gailly and Mark Adler and distributed under the zlib license.
Debian's package includes its copyright and license declarations at
`/usr/share/doc/zlib1g/copyright`; Arch's at `/usr/share/licenses/zlib/LICENSE`.
The RPM's license tag is `Zlib`. This crate does not build or link the fixtures.

| Fixture | URL | SHA-256 |
| --- | --- | --- |
| `libz1-1.3.1-3.3.x86_64.rpm` | <https://download.opensuse.org/history/20261209/tumbleweed/repo/oss/x86_64/libz1-1.3.1-3.3.x86_64.rpm> | `b659d757a18f96e4fe88fb106a16285efda009e3988bad902e7caac821973979` |
| `zlib1g_1.2.13.dfsg-1_amd64.deb` | <https://deb.debian.org/debian/pool/main/z/zlib/zlib1g_1.2.13.dfsg-1_amd64.deb> | `d7dd1d1411fedf27f5e27650a6eff20ef294077b568f4c8c5e51466dc7c08ce4` |
| `zlib-1.3.1-2-x86_64.pkg.tar.zst` | <https://archive.archlinux.org/packages/z/zlib/zlib-1%3A1.3.1-2-x86_64.pkg.tar.zst> | `4e44ca417663fbdbadd2aa975cb5f56c2fe771ca76bc1462f63760d813fe2458` |

The APK test reuses `busybox-binsh-1.37.0-r24.apk` in `testdata/solver/corpus/`.
