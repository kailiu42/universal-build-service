#!/usr/bin/env bash
set -euo pipefail

fuzz=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
fixtures="$fuzz/../../../testdata/solver/corpus"
headers="$fuzz/../tests/fixtures"
mkdir -p -- "$fuzz/corpus/solv_read" "$fuzz/corpus/package_header"

for snapshot in "$fixtures"/*.solv.b64; do
  name=${snapshot##*/}
  base64 -d "$snapshot" > "$fuzz/corpus/solv_read/${name%.b64}"
done

# Prefix each complete package with its format selector.
seed_package() {
  { printf '%b' "$1"; cat -- "$2"; } > "$fuzz/corpus/package_header/${2##*/}"
}

for pkg in "$headers"/*.rpm; do seed_package '\000' "$pkg"; done
for pkg in "$headers"/*.deb; do seed_package '\001' "$pkg"; done
for pkg in "$headers"/*.pkg.tar.zst; do seed_package '\002' "$pkg"; done
seed_package '\003' "$fixtures/busybox-binsh-1.37.0-r24.apk"
