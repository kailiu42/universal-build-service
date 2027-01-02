#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-or-later
set -euo pipefail

engine=${CONTAINER_ENGINE:-docker}
userns=()
if [[ "${engine##*/}" == podman ]]; then
    userns+=(--userns=keep-id)
fi
exec "$engine" run \
    --rm --interactive --network none \
    "${userns[@]}" \
    --user "$(id -u):$(id -g)" \
    --volume "${UBS_SOLV_WORKDIR:?missing oracle workspace}:/work" \
    "${UBS_SOLV_IMAGE:-ubs-bssolv-oracle}" "$@"
