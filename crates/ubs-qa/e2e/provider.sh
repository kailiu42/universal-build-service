#!/usr/bin/env bash
# Opt-in, real provider QA. Start only with a disposable deployment.
# shellcheck source-path=SCRIPTDIR
set -euo pipefail

usage() {
    printf '%s\n' \
        'Usage: UBS_QA_PROVIDER_REPORT=/absolute/new/directory bash crates/ubs-qa/e2e/provider.sh <bootstrap|packages|yocto|cancel|local>' \
        'See crates/ubs-qa/e2e/README.md for the disposable environment and evidence requirements.'
}

if [[ $# == 1 && $1 == --help ]]; then
    usage
    exit
fi
if [[ $# != 1 ]]; then
    usage >&2
    exit 2
fi
scenario=$1
case "$scenario" in
    bootstrap | packages | yocto | cancel | local) ;;
    *) usage >&2; exit 2 ;;
esac

if [[ ${UBS_QA_PROVIDER_REPORT:-} != /* ]]; then
    printf 'UBS_QA_PROVIDER_REPORT must be an absolute path to a new directory\n' >&2
    exit 2
fi

qa_e2e=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
repo_root=$(cd -- "$qa_e2e/../../.." && pwd -P)
umask 077
mkdir -- "$UBS_QA_PROVIDER_REPORT"
evidence=$(cd -- "$UBS_QA_PROVIDER_REPORT" && pwd -P)
cd -- "$repo_root"
revision=$(git rev-parse --verify HEAD)
printf 'scenario=%s\nqa_revision=%s\nhost_arch=%s\nstarted_utc=%s\n' \
    "$scenario" "$revision" "$(uname -m)" \
    "$(date -u +%Y-%m-%dT%H:%M:%SZ)" > "$evidence/run.txt"
printf 'Private evidence: %s\n' "$evidence" >&2

case "$scenario" in
    bootstrap | local)
        # shellcheck source=provider-bootstrap.sh
        source "$qa_e2e/provider-bootstrap.sh"
        ;;
    packages | yocto | cancel)
        # shellcheck source=provider-workloads.sh
        source "$qa_e2e/provider-workloads.sh"
        ;;
esac
"provider_$scenario"
