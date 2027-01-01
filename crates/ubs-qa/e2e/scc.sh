#!/usr/bin/env bash
# Capture in a disposable lab, or replay previously reviewed observations.
set -euo pipefail
umask 077

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
repo=$(cd -- "$here/../../.." && pwd -P)

usage() {
    printf 'Usage: %s live LAB NEW_ARCHIVE | replay MANIFEST [NEW_REPORT]\n' "$0" >&2
    exit 2
}

replay() {
    local manifest report=''
    manifest=$(realpath -e -- "$1")
    if [[ -n ${2:-} ]]; then
        report=$(realpath -m -- "$2")
    fi
    (
        cd -- "$repo"
        if [[ -n $report ]]; then
            export UBS_QA_SCC_REPORT="$report"
        else
            unset UBS_QA_SCC_REPORT
        fi
        UBS_QA_SCC_MANIFEST="$manifest" cargo test -p ubs-qa --test scc replay \
            -- --exact --ignored --nocapture
    )
}

live() {
    local lab archive limit driver logs case_name rc=0
    lab=$(realpath -e -- "$1")
    archive=$(realpath -m -- "$2")
    limit=${UBS_QA_SCC_TIMEOUT:-3600}
    driver=$lab/scc-lab
    [[ -f $lab/disposable-scc-lab && -x $driver && -f $lab/manifest.json && -f $lab/policy.json ]] ||
        { printf 'Missing disposable lab marker, executable scc-lab, manifest.json, or policy.json\n' >&2; return 2; }
    [[ $limit =~ ^[1-9][0-9]{0,5}$ ]] || { printf 'Invalid capture timeout\n' >&2; return 2; }
    mkdir -- "$archive"
    logs=$(mktemp -d -- "$lab/scc-logs.XXXXXX")
    export UBS_QA_SCC_LAB="$lab" UBS_QA_SCC_FIXTURES="$here/fixtures/scc"
    export UBS_QA_SCC_DEBIAN="$here/fixtures/debian"
    cp -- "$lab/manifest.json" "$archive/manifest.json"
    run_stage() {
        local stage=$1
        shift
        if ! timeout --kill-after=30 "$limit" "$@" >"$logs/$stage.log" 2>&1; then
            printf 'SCC stage %s failed or timed out; see private lab logs\n' "$stage" >&2
            return 1
        fi
    }
    cleanup() {
        local status=$?
        trap - EXIT
        run_stage cleanup "$driver" cleanup "$archive" || status=1
        exit "$status"
    }
    (
        cd -- "$lab"
        trap cleanup EXIT
        trap 'exit 130' INT
        trap 'exit 143' TERM
        run_stage setup "$driver" setup "$archive" || exit 1
        run_stage policy python3 "$here/scc/policy.py" "$lab" "$archive/policy.json" || rc=1
        run_stage compatibility "$driver" compatibility "$archive" || rc=1
        mkdir -- "$archive/cases"
        for case_name in bootstrap semantic-change unchanged-counter-sync oscillating-w1-held \
            oscillating-w2-discard oscillating-w16-held cold-start failover switch-in-flight rebuild; do
            run_stage "$case_name" "$driver" build "$case_name" "$archive/cases/$case_name.json" || rc=1
        done
        run_stage distributions "$driver" distributions "$archive" || rc=1
        ((rc == 0)) || exit "$rc"
        python3 - "$archive" <<'PY'
import json
import sys
from pathlib import Path

root = Path(sys.argv[1])
with (root / "builds.json").open("x") as output:
    cases = sorted((root / "cases").glob("*.json"))
    if len(cases) != 10:
        raise SystemExit("missing or surplus SCC build observations")
    json.dump([json.loads(case.read_text(encoding="utf-8")) for case in cases], output)
PY
    )
    replay "$archive/manifest.json" "$archive/report.json"
}

case ${1:-} in
    replay) [[ $# == 2 || $# == 3 ]] || usage; replay "$2" "${3:-}" ;;
    live) [[ $# == 3 ]] || usage; live "$2" "$3" ;;
    *) usage ;;
esac
