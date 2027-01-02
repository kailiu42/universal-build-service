# Arch `.SRCINFO` corpus

These 18 fixtures are byte-for-byte `.SRCINFO` files from [official Arch Linux
package repositories](https://gitlab.archlinux.org/archlinux/packaging/packages).
For each row of `manifest.txt`, the columns are the package base, immutable
Git revision, SHA-256 of the full `.SRCINFO` file, and expected pkgbase
`validpgpkeys` fingerprints (space separated; `-` means no keys). The exact
upstream URL for each file is:

```text
https://gitlab.archlinux.org/archlinux/packaging/packages/<pkgbase>/-/raw/<revision>/.SRCINFO
```

The corpus covers single and multiple keys, detached signatures with `.sig`,
`.sign`, and `.asc` suffixes, fingerprints without a detached signature
source (`python`), unsigned keyless recipes, split packages, architecture
specific sources (`linux`), and an epoch (`zlib`). These declarations use
regular file sources, not VCS checkouts.

No 64-hex OpenPGP v6 fingerprints were found in the Arch samples examined.
The targeted `pgp_keys_require_full_uppercase_pkgbase_fingerprints` unit test
covers the 64-hex case, malformed values, and misplaced declarations without
modifying any upstream file.
