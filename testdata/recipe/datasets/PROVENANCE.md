# Pinned full-dataset recipe sources

The locks contain upstream metadata, not copies of package recipes or archives.
The downloader is `tools/recipe-corpus/fetch.py`; it preserves the original
recipe and include bytes for the comparisons.

## `spec-leap`: openSUSE Leap 16.0

- Upstream project inventory: [`openSUSE:Leap:16.0?view=info`](https://api.opensuse.org/public/source/openSUSE:Leap:16.0?view=info),
  SHA-256 `8b4c900c2187e4aa7b47a5455335b46ab70b3a24109fd09d939645ee18abb2cf`.
- `leap-16.0.sourceinfo.tsv` SHA-256:
  `c8caca8d09900e9f1bcbeffc54a6dd3895df1d60d108e156ee6a02b65b29d403`.
  It records all 7,819 entries, including 305 multibuild flavors, sorted by
  package and flavor. `-` means the upstream inventory did not provide a
  flavor, link revision, or filename. The captured inventory included no
  `lsrcmd5` or filenames; every entry had its expanded `srcmd5`.
- Each package is fetched via `rev=<srcmd5>&expand=1`. If a future lock
  supplies `lsrcmd5`, the fetcher can use that link to resolve the same
  expanded revision. The source directory must match the locked `srcmd5`,
  and each loaded file must match its inventory size and MD5.
- Config layers, in order: [`obs:leap-16` (rev 7078)](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/_config?rev=7078),
  SHA-256 `b2936f42759ccf7aab20e5238a0de3c67bfcdbb41e368bea35533e3ec7909156`.
- Architectures: `x86_64`, `aarch64`, `ppc64le`, `s390x`.

## `spec-openeuler`: openEuler 24.03 LTS SP4

- [`repodata/repomd.xml`](https://repo.openeuler.org/openEuler-24.03-LTS-SP4/source/repodata/repomd.xml),
  revision `1782671774`, SHA-256
  `47c09a510416e6eed181e873382146ed0a067b52ac45bf813fd0c93f9cde7896`.
  Mirrors in `openeuler-24.03-lts-sp4.toml` must match the same digests.
  The German mirror served the pinned metadata; the archive mirror returned
  404 for this release, which was still on the active repository.
- [Compressed primary metadata](https://repo.openeuler.org/openEuler-24.03-LTS-SP4/source/repodata/147b4b38848fc244f1fd8af2720b37f5ce9ea948b33f2f4bdf088f44430e89b6-primary.xml.zst),
  SHA-256 `147b4b38848fc244f1fd8af2720b37f5ce9ea948b33f2f4bdf088f44430e89b6`;
  decompressed SHA-256 `a5dcce0c7c3ea66a36c8d2d49b5f76e8b009348a52ef635ca5d7daaeb2400426`.
- The primary lists 4,951 SRPMs (about 31.4 GiB). The fetcher checks each
  SRPM against its listed size and SHA-256, loads regular top-level `.spec`
  members and, for specs using `%include`/`%load`, retains eligible
  top-level members no larger than 100,000 bytes. Nonregular members and
  names outside the package manifest's path policy are not extracted. Cache
  entries are keyed by SRPM SHA-256; the SRPMs themselves are not cached.
- Config layers, in order: [`obs:openeuler-24.03` (rev 2)](https://api.opensuse.org/public/source/openEuler:24.03/_config?rev=2),
  SHA-256 `0cda3a04346765bf5c52802ae121b353c746048871a06a0bf51fae953de762bb`,
  then the [SP4 projection](../real-corpus/prjconf/openeuler-sp4/input.conf),
  SHA-256 `e56263c05e01bab5a48d3a8bd8c6093137d5552d8c961c79ec4945575bcd231e`.
- Architectures: `x86_64`, `aarch64`, `riscv64`, `loongarch64`.
