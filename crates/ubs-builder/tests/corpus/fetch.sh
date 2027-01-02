#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
set -euo pipefail

if [[ $# != 2 || ( $2 != curated && $2 != full ) ]]; then
    printf 'usage: bash fetch.sh DIR curated|full\n' >&2
    exit 2
fi

corpus=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
mkdir -p -- "$1"/{leap,euler}
dest=$(cd -- "$1" && pwd -P)
tmp=$(mktemp "$dest/.rpm.XXXXXX")
trap 'rm -f -- "$tmp"' EXIT

verify() {
    printf '%s  %s\n' "$1" "$2" | sha256sum -c --status
}

fetch() {
    local set=$1 lock=$2 digest row_set distro role url extra base out
    while read -r digest row_set distro role url extra; do
        [[ -z $digest || $digest == \#* ]] && continue
        if [[ ! $digest =~ ^[a-f0-9]{64}$ || $row_set != "$set" ||
            ! $role =~ ^(bootstrap|source|main|package)$ ||
            ! $url =~ ^[a-zA-Z0-9_+.-]+(/[a-zA-Z0-9_+.-]+)+\.rpm$ ||
            /$url/ == */../* || -n $extra ]]; then
            printf 'Invalid RPM row in %s: %s %s %s %s %s %s\n' \
                "$lock" "$digest" "$row_set" "$distro" "$role" "$url" "$extra" >&2
            return 1
        fi
        case $distro/$url in
            leap/src/*) base=https://download.opensuse.org/source/distribution/leap/16.0/repo/oss ;;
            leap/*) base=https://download.opensuse.org/distribution/leap/16.0/repo/oss ;;
            euler/*) base=https://repo.openeuler.org/openEuler-24.03-LTS-SP4 ;;
            *) printf 'Unknown corpus distro: %s\n' "$distro" >&2; return 1 ;;
        esac
        out=$dest/$distro/${url##*/}
        if [[ -f $out ]] && verify "$digest" "$out"; then
            continue
        fi
        curl --fail --location --silent --show-error --max-time 300 \
            "$base/$url" --output "$tmp"
        if ! verify "$digest" "$tmp"; then
            printf 'Bad SHA256 for %s/%s\n' "$base" "$url" >&2
            return 1
        fi
        mv -f -- "$tmp" "$out"
    done < "$lock"
}

fetch curated "$corpus/rpms.lock"
if [[ $2 == full ]]; then
    fetch full "$corpus/full.lock"
fi
