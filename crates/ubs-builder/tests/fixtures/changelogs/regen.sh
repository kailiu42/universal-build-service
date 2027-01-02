#!/usr/bin/env bash
set -euo pipefail

fixtures=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
runner="$fixtures/../../../../../tools/recipe-parity/oracle/run.sh"

usage() {
    echo "Usage: $0 [convert INPUT.changes OUTPUT.expected | select RECIPE.spec [CANDIDATES...]]" >&2
}

select_changes() {
    local recipe=${1##*/} candidate
    shift
    local changes=()
    for candidate in "$@"; do
        if [[ $candidate == *.changes ]]; then
            changes+=("$candidate")
        fi
    done
    recipe=${recipe%.spec}
    "$runner" --changelog-select "${recipe%.dsc}" "${changes[@]}" |
        python3 -c 'import sys; data = sys.stdin.buffer.read(); sys.stdout.buffer.write(data + b"\n" if data else data)'
}

select_case() {
    local sources
    mapfile -t sources < "$1"
    if [[ -z ${sources[0]:-} ]]; then
        echo "$1: missing recipe filename" >&2
        return 1
    fi
    select_changes "${sources[@]}"
}

convert_changes() {
    "$runner" --changelog < "$1"
}

write_expected() (
    output=$1
    shift
    scratch=$(mktemp "${output}.XXXXXX")
    trap 'rm -f -- "$scratch"' EXIT
    "$@" > "$scratch"
    chmod 0644 "$scratch"
    mv -- "$scratch" "$output"
)

case ${1:-} in
    '') ;;
    convert) [[ $# == 3 ]] || { usage; exit 2; } ;;
    select) [[ $# -ge 2 ]] || { usage; exit 2; } ;;
    -h|--help) usage; exit 0 ;;
    *) usage; exit 2 ;;
esac
export ORACLE_IMAGE=${ORACLE_IMAGE:-$("$runner" --build)}

case ${1:-} in
    convert) write_expected "$3" convert_changes "$2" ;;
    select) shift; select_changes "$@" ;;
    '')
        shopt -s nullglob
        convert_cases=("$fixtures"/convert/*.changes)
        select_cases=("$fixtures"/select/*.txt)
        if (( ${#convert_cases[@]} == 0 || ${#select_cases[@]} == 0 )); then
            echo "Missing changelog fixtures under $fixtures" >&2
            exit 1
        fi
        for input in "${convert_cases[@]}"; do
            write_expected "${input%.changes}.expected" convert_changes "$input"
        done
        for input in "${select_cases[@]}"; do
            write_expected "${input%.txt}.expected" select_case "$input"
        done
        ;;
esac
