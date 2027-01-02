#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
set -euo pipefail

: "${1:?usage: bash prepare.sh /path/to/fixture-cache}"
fixture_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
mkdir -p -- "$1"
cache=$(cd -- "$1" && pwd -P)
engine=${CONTAINER_ENGINE:-docker}
image=docker.io/openeuler/openeuler@sha256:82f9624469a259459832d3154d2fcabc044e9c4173a189e34a6316195f9566aa
repos=(
    https://de-repo.openeuler.org/openEuler-24.03-LTS-SP5
    https://repo.openeuler.org/openEuler-24.03-LTS-SP5
    https://mirrors.huaweicloud.com/openeuler/openEuler-24.03-LTS-SP5
    https://mirrors.tencent.com/openeuler/openEuler-24.03-LTS-SP5
)
# shellcheck source-path=SCRIPTDIR source=../rpm-fetch.sh
source "$fixture_dir/../rpm-fetch.sh"
fixture_init "$cache"

rpms=()
while read -r nevra path digest; do
    [[ -n $nevra && $nevra != \#* ]] || continue
    rpms+=("/rpms/${path##*/}")
    fixture_spawn "$cache/${path##*/}" "$path" "$digest" "${repos[@]}"
done < "$fixture_dir/rpms.lock"
fixture_wait_all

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
