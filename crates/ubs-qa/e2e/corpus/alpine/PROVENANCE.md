# Alpine nightly sources

[`corpus.toml`](corpus.toml) pins the unmodified Alpine 3.22 main APKBUILDs
and all source files for zlib, libpng, bzip2, ed, diffutils, lz4, xxhash, and
which. Recipe revisions come from `c:` in the signed x86_64 APKINDEX
`v3.22.8-179-g99a107dd682`. Sources were fetched from the Alpine 3.22 distfile
mirror or the same aports revision and matched the recipes' SHA-512 lists.

libpng uses the rebuilt `zlib-dev`; lz4 uses the rebuilt `diffutils` during
its package checks. The lane installs runtime, tool, and static-library split
outputs using the stock Alpine client with no external repository fallback.
[`packages.lock`](packages.lock) adds libpng's build tooling to the Alpine
fixture seed.
