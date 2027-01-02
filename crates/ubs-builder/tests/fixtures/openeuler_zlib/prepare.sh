#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
set -euo pipefail

: "${1:?usage: bash prepare.sh /path/to/fixture-cache}"
fixture_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
mkdir -p -- "$1"
cache=$(cd -- "$1" && pwd -P)
engine=${CONTAINER_ENGINE:-docker}
image=docker.io/openeuler/openeuler@sha256:82f9624469a259459832d3154d2fcabc044e9c4173a189e34a6316195f9566aa
repo=https://repo.openeuler.org/openEuler-24.03-LTS-SP5
mirror=https://mirrors.huaweicloud.com/openeuler/openEuler-24.03-LTS-SP5
tmp=$(mktemp -d "$cache/.prepare.XXXXXX")
trap 'rm -rf -- "$tmp"' EXIT

verify() {
    local sum
    sum=$(sha256sum < "$2") && [[ ${sum%% *} == "$1" ]]
}

fetch() {
    curl --fail --location --silent --show-error --retry 2 --connect-timeout 15 \
        --max-time 120 --proto '=https' --proto-redir '=https' --output "$2" "$1"
}

download() {
    local path=$1 digest=$2 filename=${1##*/}
    if ! verify "$digest" "$cache/$filename" 2>/dev/null; then
        if ! { fetch "$repo/$path" "$tmp/$filename" ||
               fetch "$mirror/$path" "$tmp/$filename"; } ||
           ! verify "$digest" "$tmp/$filename"; then
            printf 'Could not download or verify %s\n' "$path" >&2
            return 1
        fi
        mv -f -- "$tmp/$filename" "$cache/$filename"
    fi
}

wait_batch() {
    local pid failed=0
    for pid in "${pending[@]}"; do
        wait "$pid" || failed=1
    done
    pending=()
    return "$failed"
}

rpms=()
pending=()
while read -r nevra path digest; do
    [[ -n $nevra && $nevra != \#* ]] || continue
    rpms+=("/rpms/${path##*/}")
    download "$path" "$digest" &
    pending+=("$!")
    if ((${#pending[@]} == 8)); then
        wait_batch
    fi
done < "$fixture_dir/rpms.lock"
wait_batch

if ! "$engine" image inspect "$image" >/dev/null 2>&1; then
    "$engine" pull --platform linux/amd64 "$image" >&2
fi
# shellcheck disable=SC2016
"$engine" run --rm --pull=never --platform linux/amd64 --network none --read-only \
    --tmpfs /tmp \
    --volume "$cache:/rpms:ro,Z" \
    --volume "$fixture_dir/RPM-GPG-KEY-openEuler.asc:/release-key.asc:ro,Z" \
    --entrypoint /bin/sh "$image" -ec '
        export LC_ALL=C
        db=$(mktemp -d /tmp/rpmdb.XXXXXX)
        rpmkeys --dbpath "$db" --import /release-key.asc
        for rpm do
            if ! result=$(rpmkeys --dbpath "$db" --checksig "$rpm" 2>&1); then
                printf "%s\n" "$result" >&2
                exit 1
            fi
            case ${result#*:} in
                *" signatures OK") ;;
                *) printf "Missing verified release signature: %s\n" "$result" >&2; exit 1 ;;
            esac
        done
    ' sh "${rpms[@]}" >&2

printf 'UBS_OPENEULER_ZLIB_FIXTURE=%q\n' "$cache"
