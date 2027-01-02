#!/usr/bin/env bash
set -euo pipefail

tools=$(cd -- "$(dirname -- "$0")" && pwd)
testdir=$(dirname -- "$tools")
root=$(cd -- "$testdir/../.." && pwd)
oracle="$root/tools/solver-oracle"
mode=${1:---compare}
if (( $# > 2 )) ||
    [[ "$mode" != --compare && "$mode" != --bless && "$mode" != --regenerate-corpus &&
       "$mode" != --bless-real && "$mode" != --full ]] ||
    { (( $# == 2 )) && [[ "$mode" != --regenerate-corpus ]]; }; then
    printf 'usage: %s [--compare | --full | --bless | --bless-real | --regenerate-corpus [package-cache]]\n' "$0" >&2
    exit 2
fi

export UBS_SOLV_IMAGE=${UBS_SOLV_IMAGE:-ubs-bssolv-oracle}
work=$(realpath -m -- "${UBS_SOLV_WORKDIR:-"$root/target/solv-difftest"}")
mkdir -p -- "$work"
cd -- "$root"
runner=(cargo run --locked -q -p ubs-solv --example case-runner --)
curated=(opensuse openeuler debian arch)

run_oracle() {
    local directory=$1
    shift
    UBS_SOLV_WORKDIR="$directory" bash "$oracle/run.sh" "$@"
}

record_cases() {
    local dir=$1 input=$2 raw=$3 projected=$4
    run_oracle "$dir" run < "$input" > "$raw"
    python3 "$tools/diff.py" project --cases "$input" --input "$raw" --output "$projected"
}

record_graphs() {
    local dir=$1 distro input
    shift
    for distro in "$@"; do
        input="$dir/$distro.graph.json"
        if [[ "$distro" == alpine ]]; then
            input="$dir/alpine.oracle-graph.json"
        fi
        run_oracle "$dir" graph-case "$distro" < "$input" \
            | jq -c . > "$dir/$distro.graph-case.json.tmp"
        mv -- "$dir/$distro.graph-case.json.tmp" "$dir/$distro.graph-case.json"
        run_oracle "$dir" build_graph < "$input" > "$dir/$distro.graph-raw.json"
        python3 "$tools/diff.py" project --graph "$distro" \
            --input "$dir/$distro.graph-raw.json" --output "$dir/$distro.graph-golden.json"
    done
}

compare() {
    local dir=$1 input=$2 expected=$3
    shift 3
    "${runner[@]}" --workdir "$dir" < "$input" > "$dir/actual.json"
    python3 "$tools/diff.py" compare --cases "$input" --expected "$expected" \
        --actual "$dir/actual.json" --report "$dir/report.json" "$@"
}

graph_suite() {
    local dir=$1 cases=$2 distro
    shift 2
    local graph_cases=() graph_results=() recorded=()
    for distro in "$@"; do
        graph_cases+=("$dir/$distro.graph-case.json")
        graph_results+=("$dir/$distro.graph-result.json")
        jq --arg name "$distro" '{($name): .}' "$dir/$distro.graph-golden.json" \
            > "$dir/$distro.graph-result.json"
        if [[ "$mode" == --compare ]]; then
            recorded+=("$dir/$distro.graph-recorded.json")
            jq --arg name "$distro" '{($name): .}' "$testdir/real/$distro.graph-golden.json" \
                > "$dir/$distro.graph-recorded.json"
        fi
    done
    jq -s '.[0] + .[1:]' "$cases" "${graph_cases[@]}" > "$dir/cases.json"
    jq -s 'add' "$dir/projected.json" "${graph_results[@]}" > "$dir/expected.json"
    if [[ "$mode" == --compare ]]; then
        jq -s 'add' "$testdir/real/real-golden.json" "${recorded[@]}" > "$dir/recorded.json"
    fi
}

"${CONTAINER_ENGINE:-docker}" build --file "$oracle/Containerfile" \
    --tag "$UBS_SOLV_IMAGE" "$oracle"

case "$mode" in
    --compare)
        python3 "$tools/corpus.py" snapshot "$work" |
            run_oracle "$work" prepare > "$work/corpus-cases.json"
        jq -s 'add' "$testdir/golden-cases.json" "$work/corpus-cases.json" > "$work/cases.json"
        record_cases "$work" "$work/cases.json" "$work/raw.json" "$work/expected.json"
        compare "$work" "$work/cases.json" "$work/expected.json" --recorded "$testdir/golden.json"

        dir="$work/real"
        python3 "$tools/real.py" snapshot "$dir"
        record_cases "$dir" "$dir/real-cases.json" "$dir/raw.json" "$dir/projected.json"
        record_graphs "$dir" "${curated[@]}"
        graph_suite "$dir" "$dir/real-cases.json" "${curated[@]}"
        compare "$dir" "$dir/cases.json" "$dir/expected.json" --recorded "$dir/recorded.json"
        ;;
    --full)
        dir="$work/real-full"
        trimmed="$work/real-trimmed"
        python3 "$tools/real.py" snapshot "$trimmed"
        record_cases "$trimmed" "$trimmed/real-cases.json" "$trimmed/raw.json" "$trimmed/projected.json"
        python3 "$tools/diff.py" compare --cases "$trimmed/real-cases.json" \
            --expected "$testdir/real/real-golden.json" --actual "$trimmed/projected.json" \
            --report "$trimmed/report.json"
        python3 "$tools/real.py" full "$dir"
        record_cases "$dir" "$dir/full-cases.json" "$dir/raw.json" "$dir/projected.json"
        UBS_SCHED_FULL_GRAPH="$dir" \
            cargo test --locked -p ubs-scheduler --test oracle_apk_graph -- --ignored --exact prepare_apk_graph
        record_graphs "$dir" "${curated[@]}" alpine
        graph_suite "$dir" "$dir/full-cases.json" "${curated[@]}" alpine
        compare "$dir" "$dir/cases.json" "$dir/expected.json" --full \
            --recorded "$testdir/real/real-golden.json" \
            --raw-expected "$dir/raw.json" --raw-recorded "$trimmed/raw.json"
        ;;
    --bless-real)
        dir="$work/real"
        python3 "$tools/real.py" snapshot "$dir"
        record_cases "$dir" "$dir/real-cases.json" "$dir/raw.json" "$dir/real-golden.json"
        record_graphs "$dir" "${curated[@]}"
        printf 'Review candidate goldens and graph cases in %s before copying them into real/.\n' "$dir"
        ;;
    --bless)
        record_cases "$work" "$testdir/golden-cases.json" "$work/raw.json" "$work/golden.json"
        printf 'Review the candidate golden in %s before replacing golden.json.\n' "$work"
        ;;
    --regenerate-corpus)
        python3 "$tools/corpus.py" fetch "$work" "${@:2}" |
            run_oracle "$work" prepare > "$work/candidate-cases.json"
        python3 "$tools/corpus.py" pack "$work"
        printf 'Review candidate snapshots in %s before replacing the pinned corpus.\n' "$work"
        ;;
esac
