# Debian nightly sources

[`corpus.toml`](corpus.toml) pins the unmodified Bookworm sources for zlib,
libpng1.6, attr, ed, patch, tree, xxhash, and lz4. The SHA-256 values come
from `main/source/Sources.xz` in the 2026-06-01 Debian snapshot, verified
against the signed Release using the Debian fixture keyring. All files the
`.dsc` names are included, including attr's detached upstream signature.

libpng1.6 uses the rebuilt `zlib1g-dev`, and patch uses the rebuilt `ed`.
The lane also installs split shared libraries, tools, and selected development
packages. [`lock.tsv`](lock.tsv) adds the corpus build dependencies to the
Bookworm fixture seed without adding prebuilt copies of the build-chain
providers.
