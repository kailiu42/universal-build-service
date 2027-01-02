# openEuler 24.03 LTS source cassettes

Recorded 2027-01-02 from the `openEuler-24.03-LTS` branch of the
[`src-openeuler`](https://gitee.com/src-openeuler) Git repositories.
[`index.json`](index.json) gives each clone URL, full Git commit, package
version, license and SHA-256 of every retained file. Each sample represents the
entire flat tree of tracked files at that commit, not just the files named in
its spec. The versions reflect the package specs: GCC declares `12.3.1` even
though its tarball is named `gcc-12.3.0.tar.xz`.

## What was retained

| Package | Form | License evidence or omission reason |
| --- | --- | --- |
| bash | Manifest only | `bash.spec`: GPLv3; the tarball also exceeds 1 MiB. |
| brotli | Byte-complete | `brotli.spec` and `brotli-1.1.0/LICENSE`: MIT. The two backports modify the MIT-licensed Python binding. |
| gcc | Manifest only | `gcc.spec`: mixed GPL/LGPL/BSD; the tarball exceeds 1 MiB. |
| hiredis | Byte-complete | `hiredis.spec`: BSD; `hiredis-1.2.0/COPYING` specifies BSD-3-Clause. The backports change files in the same project. |
| inih | Byte-complete | `inih.spec`: BSD; `inih-r56/LICENSE.txt` and source headers specify BSD-3-Clause. |
| kernel | Manifest only | `kernel.spec`: GPLv2; the largest patch is 22,545,237 bytes. |
| libuv | Manifest only | `libuv.spec`: MIT and CC-BY-4.0; the tarball also exceeds 1 MiB. |
| openssl | Manifest only | `openssl.spec`: Apache-2.0; the tarball is 15,204,575 bytes. |
| xxhash | Manifest only | `xxhash.spec`: BSD-2-Clause and GPL-2.0-or-later; the tarball also exceeds 1 MiB. |
| yajl | Byte-complete | `yajl.spec` and `yajl-2.1.0/COPYING`: ISC. The backports through [yajl-ruby](https://github.com/brianmario/yajl-ruby/tree/a8ca8f476655adaa187eedc60bdc770fff3c51ce) modify its bundled ISC-licensed YAJL C code. |

For complete cassettes, the license audit covered the spec declarations, the
source archive license files and headers, and the files changed by backports.
Source archives and other source files are retained exactly as stored in Git,
including the licenses inside archives. The four `files/` trees total
786,096 bytes; the largest file is `brotli/files/v1.1.0.tar.gz` (511,969 bytes).
Manifest-only cassettes retain no source bytes, only names, sizes and digests.

## How the goldens were recorded

The [old OBS API](https://build.openeuler.openatom.cn/public/source/openEuler:24.03:LTS)
redirected to EulerMaker, which returned HTTP 403 on anonymous access. No live
OBS directory, source revision, link expansion or commit history was available.
The `upstream.xml` files are derived OBS-shaped manifests, **not live OBS API
captures**. Git commit IDs are recorded in the index, not represented as OBS
revision numbers or timestamps.

The oracle image was built from `crates/ubs-source/oracle/Containerfile` with
`OBS_COMMIT=d0db5019b21101973cd2024a11ad0dc3c11525c8`,
`OBS_BUILD_TAG=20261204`, and
`OBS_BUILD_COMMIT=a1d70618b41ab5bc2f31985ae20d9af106060745`.
For each sample, `git archive <rev>` staged the tracked files outside the
repository. Mount the staged tree read-only at `/fixtures` and run the image
with Perl as the entrypoint and these arguments:

```text
-I/obs-build -I/obs/src/backend /oracle/tree.pl /obs/src/backend /fixtures <package>
```

`tree.pl` streams the Git blobs through Perl's `Digest::MD5`, uses the pinned
OBS `BSSrcrep::calcsrcmd5` for the tree digest, and uses the upstream OBS XML
schema and serializer. The complete cassettes additionally have `expect.json`
from the image's default `commitinfo.pl` entrypoint. Mount a scratch parent at
`/fixtures` with the same raw files in `/fixtures/<package>/` alongside this
oracle input (list every tracked file in the `files` map):

```json
{"package":"<package>","commits":[{"files":{"<filename>":"<filename>"}}]}
```

Pass `<package>` to the image. The resulting version and vrev are the upstream
Perl result for a single commit into an empty OBS package with default project
configuration; they do not reconstruct openEuler's OBS history. Both oracle
modes were run with networking disabled. The upstream Perl is fetched into the
image at build time and is not vendored in the corpus.
