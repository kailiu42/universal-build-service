#!/usr/bin/env bash
set -euo pipefail

tools=$(cd -- "$(dirname -- "$0")" && pwd)
testdir=$(dirname -- "$tools")
root=$(cd -- "$testdir/../.." && pwd)
workdir=${UBS_SOLV_WORKDIR:-"$root/target/solv-difftest/golden"}
if (( $# == 0 )); then
    printf 'usage: %s RUNNER [ARGS...]\n' "$0" >&2
    exit 2
fi

mkdir -p -- "$workdir"
workdir=$(cd -- "$workdir" && pwd)
python3 "$tools/real.py" snapshot "$workdir"
graph_cases=()
graph_results=()
for distro in opensuse openeuler debian arch; do
    graph_cases+=("$testdir/real/$distro.graph-case.json")
    graph_results+=("$testdir/real/$distro.graph-golden.json")
done
jq -s '.[0] + .[1] + .[2:]' "$testdir/golden-cases.json" "$workdir/real-cases.json" \
    "${graph_cases[@]}" > "$workdir/cases.json"
jq -n --slurpfile opensuse "${graph_results[0]}" --slurpfile openeuler "${graph_results[1]}" \
    --slurpfile debian "${graph_results[2]}" --slurpfile arch "${graph_results[3]}" \
    '{opensuse: $opensuse[0], openeuler: $openeuler[0], debian: $debian[0], arch: $arch[0]}' \
    | jq -s 'add' "$testdir/golden.json" "$testdir/real/real-golden.json" - \
    > "$workdir/expected.json"

cd -- "$root"
"$@" --workdir "$workdir" < "$workdir/cases.json" > "$workdir/actual.json"
python3 "$tools/diff.py" compare --cases "$workdir/cases.json" \
    --expected "$workdir/expected.json" --actual "$workdir/actual.json" \
    --exceptions "$testdir/known-differences.toml" --report "$workdir/report.json"
