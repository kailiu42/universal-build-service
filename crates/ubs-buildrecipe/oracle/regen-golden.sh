#!/usr/bin/env bash
set -euo pipefail
oracle=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
read -r tag commit < "$oracle/OBS_BUILD_REF"
usage() {
    echo "Usage: $0 [KIND] | --curated [FAMILY [CASE]]" >&2
    exit 2
}
root=$oracle/../tests/golden
curated=false
if [[ ${1:-} == --curated ]]; then
    shift
    curated=true
    root=$oracle/../tests/fixtures/real_corpus
    case ${1:-} in ''|prjconf|spec|debian-dsc|debian-control|arch|alpine) ;; *) usage ;; esac
    [[ $# -le 2 ]] || usage
    [[ -z ${OBS_BUILD_CHECKOUT:-} ]] || {
        echo "The curated corpus requires the container oracle, not OBS_BUILD_CHECKOUT." >&2
        exit 2
    }
else
    case ${1:-} in ''|buildconfig|prjconf|macros|expand|spec|recipe|version|rich) ;; *) usage ;; esac
    [[ $# -le 1 ]] || usage
fi
if [[ ${1:-} != buildconfig && -z ${ORACLE_IMAGE:-} ]]; then
    ORACLE_IMAGE=$("$oracle/run.sh" --build)
    export ORACLE_IMAGE
fi
found=false
for case_dir in "$root"/*/*/; do
    [[ -d $case_dir ]] || continue
    family=$(basename -- "$(dirname -- "${case_dir%/}")")
    if [[ $family != buildconfig && ! -f $case_dir/case.toml ]]; then
        continue
    fi
    [[ -z ${1:-} || $family == "$1" ]] || continue
    [[ -z ${2:-} || $(basename -- "${case_dir%/}") == "$2" ]] || continue
    found=true
    kind=$family
    if [[ $curated == true ]]; then
        case $family in debian-dsc|debian-control|arch|alpine) kind=recipe ;; esac
    fi
    output=$(mktemp)
    trap 'rm -f -- "$output"' EXIT
    if [[ $kind == buildconfig ]]; then
        perl "$oracle/concatconfigs.pl" "$case_dir" > "$output"
        expected=expected.conf
    else
        "$oracle/run.sh" "$kind" "$case_dir" |
            python3 -c '
import json, sys
result = json.load(sys.stdin)
print("{")
print(f"  \"obs_build\": {json.dumps(sys.argv[1])},")
print(f"  \"commit\": {json.dumps(sys.argv[2])},")
print("  \"result\": {")
print(",\n".join(f"    {json.dumps(arch)}: {json.dumps(value, separators=(chr(44), chr(58)), sort_keys=True)}" for arch, value in sorted(result.items())))
print("  }\n}")
' "$tag" "$commit" > "$output"
        expected=expected.json
    fi
    chmod 0644 "$output"
    mv -- "$output" "$case_dir/$expected"
done
[[ $found == true ]] || { echo "No golden cases matched" >&2; exit 1; }
