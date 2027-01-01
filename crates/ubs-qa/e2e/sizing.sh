#!/usr/bin/env bash
set -Eeuo pipefail
umask 077

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
[[ $# == 1 && $1 == run ]] || {
    printf 'Usage: %s run\n' "$0" >&2
    exit 2
}
export UBS_QA_POD_REPORT=${UBS_QA_POD_REPORT:-$here/../../../target/compat/e2e-sizing/report}
exec bash "$here/pod-worker.sh" userns --scenario sizing
