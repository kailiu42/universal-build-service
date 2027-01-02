#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-or-later
set -euo pipefail

: "${1:?usage: bash prepare.sh /path/to/fixture-cache}"
fixture_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
qa_dir=$fixture_dir/../../../../ubs-qa/e2e
mkdir -p -- "$1"
cache=$(cd -- "$1" && pwd -P)
archive=https://archive.archlinux.org/repos/2026/12/01
tmp=$(mktemp "$cache/.arch-signed.XXXXXX")
trap 'rm -f -- "$tmp"' EXIT

verify() {
    [[ -f $2 ]] && printf '%s  %s\n' "$1" "$2" | sha256sum --check --status
}

cache_file() {
    local digest=$1 dest=$2 kind=$3 location=$4
    if verify "$digest" "$dest"; then return; fi
    if [[ $kind == extract ]]; then
        tar -xOf "$cache/zlib-recipe.tar.gz" -- "$location" >"$tmp"
    else
        curl --fail --location --silent --show-error --retry 2 --max-time 120 \
            "$location" --output "$tmp"
    fi
    if ! verify "$digest" "$tmp"; then
        printf 'SHA-256 mismatch for %s\n' "$dest" >&2
        return 1
    fi
    mv -f -- "$tmp" "$dest"
}

while IFS=$'\t' read -r kind name _ digest location; do
    case "$kind" in
        ''|\#*) continue ;;
        package) location=$archive/$location ;;
        download|extract) ;;
        *) printf 'Invalid signed Arch fixture kind: %s\n' "$kind" >&2; exit 1 ;;
    esac
    cache_file "$digest" "$cache/$name" "$kind" "$location"
done < "$fixture_dir/inputs.tsv"

while IFS=$'\t' read -r location _ digest _; do
    case "$location" in
        ''|\#*|*/which-2.25-1-*) continue ;;
    esac
    cache_file "$digest" "$cache/${location##*/}" package "$archive/$location"
done < "$qa_dir/fixtures/arch/lock.tsv"

image=$(awk -F '"' '/^arch = / {print $2}' "$qa_dir/images.toml")
podman image exists "$image" || podman pull --platform linux/amd64 "$image"
printf 'UBS_ARCH_FIXTURE=%q\n' "$cache"
