#!/usr/bin/env bash
set -euo pipefail
export LC_ALL=C
umask 022

if [[ $# != 1 ]]; then
    printf 'Usage: %s OUTPUT_ROOT\n' "$0" >&2
    exit 2
fi

recipes=$(cd -- "$(dirname -- "$0")" && pwd)
mkdir -p -- "$1"
output=$(cd -- "$1" && pwd)
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT

epoch=1704067200

source_tree() {
    local package=$1 version=$2 tree=$3
    install -Dm644 "$recipes/$package/control" "$tree/debian/control"
    install -Dm755 "$recipes/$package/rules" "$tree/debian/rules"
    mkdir -p "$tree/debian/source"
    printf '3.0 (native)\n' > "$tree/debian/source/format"
    cat > "$tree/debian/changelog" <<EOF
$package ($version) unstable; urgency=medium

  * UBS Debian lifecycle fixture.

 -- UBS Fixture <fixture@example.invalid>  Mon, 01 Jan 2024 00:00:00 +0000
EOF
}

native_source() {
    local package=$1 generation=$2 arch=$3 dest=$4
    local version="$generation.0"
    local tree="$package-$version" tarball="${package}_${version}.tar.xz"
    local bytes sha1 sha256 md5
    source_tree "$package" "$version" "$work/$tree"
    case "$package" in
        ubs-app)
            install -m644 "$recipes/$package/main.c" "$work/$tree/main.c"
            ;;
        ubs-lib)
            install -m644 "$recipes/$package/ubs.c" "$work/$tree/ubs.c"
            sed "s/@GENERATION@/$generation/" "$recipes/$package/ubs.h" > "$work/$tree/ubs.h"
            ;;
        ubs-support)
            printf 'support=%s\n' "$generation" > "$work/$tree/message.txt"
            ;;
    esac

    mkdir -p "$dest"
    tar --sort=name --format=gnu --mtime="@$epoch" --owner=0 --group=0 --numeric-owner \
        -C "$work" -cf - "$tree" | xz --threads=1 > "$dest/$tarball"
    bytes=$(wc -c < "$dest/$tarball")
    sha1=$(sha1sum < "$dest/$tarball")
    sha256=$(sha256sum < "$dest/$tarball")
    md5=$(md5sum < "$dest/$tarball")
    {
        printf 'Format: 3.0 (native)\nSource: %s\nBinary: %s\nArchitecture: %s\nVersion: %s\n' \
            "$package" "$package" "$arch" "$version"
        sed -n '/^$/q; /^Maintainer: /p; /^Standards-Version: /p; /^Build-Depends: /p; /^Build-Conflicts: /p' "$work/$tree/debian/control"
        printf 'Package-List:\n %s deb misc optional arch=%s\n' "$package" "$arch"
        printf 'Checksums-Sha1:\n %s %s %s\n' "${sha1%% *}" "$bytes" "$tarball"
        printf 'Checksums-Sha256:\n %s %s %s\n' "${sha256%% *}" "$bytes" "$tarball"
        printf 'Files:\n %s %s %s\n' "${md5%% *}" "$bytes" "$tarball"
    } > "$dest/${package}_${version}.dsc"
}

native_source ubs-lib 1 amd64 "$output/sources/ubs-lib"
native_source ubs-app 1 amd64 "$output/sources/ubs-app"
native_source ubs-support 1 all "$output/sources/ubs-support"
native_source ubs-lib 2 amd64 "$output/v2/ubs-lib"
native_source ubs-support 2 all "$output/v2/ubs-support"

# Retain the independent buildinfo probes for the historical OBS SCM recipe.
app="$output/legacy/ubs-app"
mkdir -p "$app"
source_tree ubs-app 1.0 "$work/ubs-app"
install -m644 "$recipes/ubs-app/main.c" "$work/ubs-app/main.c"
install -m644 "$recipes/ubs-app/control" "$app/debian.control"
(
    cd "$work/ubs-app"
    find . -exec touch -h -d "@$epoch" {} +
    find . -mindepth 1 -printf '%P\0' | sort -z |
        cpio --null --reproducible --owner=0:0 --format=newc --create --quiet
) > "$app/source.obscpio"
