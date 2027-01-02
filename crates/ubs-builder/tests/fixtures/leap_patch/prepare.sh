#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
set -euo pipefail

: "${1:?usage: bash prepare.sh /path/to/fixture-cache}"
fixture_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
mkdir -p -- "$1"
cache=$(cd -- "$1" && pwd -P)
engine=${CONTAINER_ENGINE:-docker}
image=registry.opensuse.org/opensuse/leap@sha256:613e8f412410c9e4ea2b11da08ecb27d8e87a05d7fb5d3805ba1366a469075f3
repo=https://download.opensuse.org/distribution/leap/16.0/repo/oss
source_repo=https://download.opensuse.org/source/distribution/leap/16.0/repo/oss
# shellcheck source-path=SCRIPTDIR source=../rpm-fetch.sh
source "$fixture_dir/../rpm-fetch.sh"
fixture_init "$cache"

while read -r digest name _epoch version release arch; do
    filename=$name-$version-$release.$arch.rpm
    base=$repo
    if [[ $arch == src ]]; then base=$source_repo; fi
    fixture_spawn "$cache/$filename" "$arch/$filename" "$digest" "$base"
done < <(cat -- "$fixture_dir/rpms.lock" "$fixture_dir/inspection-rpms.lock" "$fixture_dir/filecaps-rpms.lock")
fixture_wait_all

if ! "$engine" image inspect "$image" >/dev/null 2>&1; then
    "$engine" pull --platform linux/amd64 "$image"
fi
"$engine" run --rm --pull=never --network none --read-only \
    --volume "$cache:/rpms:ro,Z" --entrypoint /bin/sh "$image" \
    -ec 'rpmkeys --checksig /rpms/*.rpm'
printf 'UBS_LEAP_PATCH_FIXTURE=%q\n' "$cache"
