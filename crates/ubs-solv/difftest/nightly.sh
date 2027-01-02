#!/usr/bin/env bash
set -euo pipefail

testdir=$(cd -- "$(dirname -- "$0")" && pwd)
root=$(cd -- "$testdir/../../.." && pwd)
mode=${1:---compare}
if (( $# > 2 )) ||
    [[ "$mode" != --compare && "$mode" != --bless && "$mode" != --regenerate-corpus &&
       "$mode" != --bless-real && "$mode" != --full ]] ||
    { (( $# == 2 )) && [[ "$mode" != --regenerate-corpus ]]; }; then
    printf 'usage: %s [--compare | --full | --bless | --bless-real | --regenerate-corpus [package-cache]]\n' "$0" >&2
    exit 2
fi

export UBS_SOLV_IMAGE=${UBS_SOLV_IMAGE:-ubs-bssolv-oracle}
export UBS_SOLV_WORKDIR=${UBS_SOLV_WORKDIR:-"$root/target/solv-difftest"}
mkdir -p -- "$UBS_SOLV_WORKDIR"
UBS_SOLV_WORKDIR=$(cd -- "$UBS_SOLV_WORKDIR" && pwd)
report_pending() {
    # Keep a report for environment/setup failures, too. The test replaces it
    # with normalized results after both implementations have run.
    mkdir -p -- "$1"
    printf '{"runner_error":"nightly did not reach result comparison; see job log"}\n' \
        > "$1/report.json"
}

record_graphs() {
    local directory=$1
    shift
    local distro input
    for distro in "$@"; do
        input="$directory/$distro.graph.json"
        if [[ "$distro" == alpine ]]; then
            input="$directory/alpine.oracle-graph.json"
        fi
        UBS_SOLV_WORKDIR="$directory" bash "$testdir/oracle/run.sh" build_graph \
            < "$input" > "$directory/$distro.graph-golden.json.tmp"
        mv -- "$directory/$distro.graph-golden.json.tmp" "$directory/$distro.graph-golden.json"
    done
}

case "$mode" in
    --compare) report_pending "$UBS_SOLV_WORKDIR"; report_pending "$UBS_SOLV_WORKDIR/real" ;;
    --full) report_pending "$UBS_SOLV_WORKDIR/real-full" ;;
esac

"${CONTAINER_ENGINE:-docker}" build --file "$testdir/oracle/Containerfile" \
    --tag "$UBS_SOLV_IMAGE" "$testdir/oracle"

case "$mode" in
    --compare)
        python3 "$testdir/corpus.py" snapshot "$UBS_SOLV_WORKDIR" |
            bash "$testdir/oracle/run.sh" prepare > "$UBS_SOLV_WORKDIR/corpus-cases.json"
        cd -- "$root"
        cargo test -p ubs-solv --test difftest --locked -- --ignored --exact nightly_bssolv
        workdir="$UBS_SOLV_WORKDIR/real"
        python3 "$testdir/real.py" snapshot "$workdir"
        record_graphs "$workdir" opensuse openeuler debian arch
        for distro in opensuse openeuler debian arch; do
            diff -u -- "$testdir/real/$distro.graph-golden.json" "$workdir/$distro.graph-golden.json"
        done
        UBS_SOLV_LIVE_CORPUS="$workdir" cargo test --locked -p ubs-solv --test real_corpus -- --ignored --nocapture
        ;;
    --full)
        workdir="$UBS_SOLV_WORKDIR/real-full"
        python3 "$testdir/real.py" full "$workdir"
        cd -- "$root"
        UBS_SOLV_LIVE_CORPUS="$workdir" UBS_SOLV_FULL_CORPUS=1 \
            cargo test --locked -p ubs-solv --test real_corpus -- --ignored --nocapture
        UBS_SCHED_FULL_GRAPH="$workdir" \
            cargo test --locked -p ubs-scheduler --test oracle_apk_graph -- --ignored --exact prepare_apk_graph
        record_graphs "$workdir" opensuse openeuler debian arch alpine
        ;;
    --bless-real)
        workdir="$UBS_SOLV_WORKDIR/real"
        python3 "$testdir/real.py" snapshot "$workdir"
        UBS_SOLV_WORKDIR="$workdir" bash "$testdir/oracle/run.sh" run \
            < "$workdir/real-cases.json" > "$workdir/real-golden.json.tmp"
        mv -- "$workdir/real-golden.json.tmp" "$workdir/real-golden.json"
        record_graphs "$workdir" opensuse openeuler debian arch
        printf 'Review candidate goldens in %s before copying them into real/.\n' "$workdir"
        ;;
    --bless)
        candidate="$UBS_SOLV_WORKDIR/golden.json"
        bash "$testdir/oracle/run.sh" run < "$testdir/golden-cases.json" | jq -S . > "$candidate"
        cp -- "$candidate" "$testdir/golden.json"
        ;;
    --regenerate-corpus)
        python3 "$testdir/corpus.py" fetch "$UBS_SOLV_WORKDIR" "${@:2}" |
            bash "$testdir/oracle/run.sh" prepare > "$UBS_SOLV_WORKDIR/candidate-cases.json"
        python3 "$testdir/corpus.py" pack "$UBS_SOLV_WORKDIR"
        printf 'Review candidate snapshots in %s before replacing the pinned corpus.\n' "$UBS_SOLV_WORKDIR"
        ;;
esac
