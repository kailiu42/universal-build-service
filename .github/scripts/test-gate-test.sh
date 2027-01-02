#!/usr/bin/env bash
set -euo pipefail

gate="$(dirname -- "${BASH_SOURCE[0]}")/test-gate.jq"
full='{
  "changes":{"result":"success","outputs":{"rust_tests":"true","recipe_corpus":"true","loom":"true","miri":"true","asan_solv":"true","solver_corpus":"true","source_corpus":"true","builder_corpus":"true","binary_corpus":"true","xml_corpus":"true","podman_smoke":"true","rpm_changelog":"true","package_diff":"true"}},
  "xml-corpus":{"result":"success"},
  "rpm-changelog":{"result":"success"},
  "binary-corpus":{"result":"success"},
  "loom":{"result":"success"},
  "miri":{"result":"success"},
  "asan-solv":{"result":"success"},
  "solver-corpus":{"result":"success"},
  "recipe-corpus":{"result":"success"},
  "source-corpus":{"result":"success"},
  "builder-corpus":{"result":"success"},
  "package-diff-qa":{"result":"success"},
  "podman-smoke":{"result":"success"},
  "test-api":{"result":"success"},
  "test-backend":{"result":"success"},
  "test-db":{"result":"success"},
  "test-rest":{"result":"success"},
  "test-storage":{"result":"success"},
  "test-ui-contracts":{"result":"skipped"}
}'
light=$(jq '
  with_entries(
    if .key == "changes" then .value.outputs |= map_values("false")
    elif .key == "test-ui-contracts" then .value.result = "success"
    else .value.result = "skipped"
    end
  )
' <<< "$full")

expect() {
  local expected=$1 event=$2 input=$3 actual
  actual=$(jq --arg event "$event" -f "$gate" <<< "$input")
  if [[ "$actual" != "$expected" ]]; then
    printf 'Expected %s, got %s for %s:\n%s\n' "$expected" "$actual" "$event" "$input" >&2
    return 1
  fi
}

expect true pull_request "$full"
expect true pull_request "$light"
expect false push "$light"
expect false pull_request "$(jq '.changes.outputs.rust_tests = "false"' <<< "$full")"

for check in loom:loom miri:miri asan-solv:asan_solv recipe-corpus:recipe_corpus source-corpus:source_corpus builder-corpus:builder_corpus binary-corpus:binary_corpus xml-corpus:xml_corpus podman-smoke:podman_smoke rpm-changelog:rpm_changelog package-diff-qa:package_diff; do
  job=${check%:*}
  output=${check#*:}
  enabled=$(jq --arg job "$job" --arg output "$output" '
    .changes.outputs[$output] = "true" | .[$job].result = "success"
  ' <<< "$light")
  expect true pull_request "$enabled"
  expect true pull_request "$(jq --arg job "$job" --arg output "$output" '
    .changes.outputs[$output] = "false" | .[$job].result = "skipped"
  ' <<< "$full")"

  for fallback in \
    "del(.changes.outputs[\$output])" \
    ".changes.outputs[\$output] = false" \
    ".changes.outputs[\$output] = \"unknown\""; do
    expect true pull_request "$(jq --arg output "$output" "$fallback" <<< "$enabled")"
    expect false pull_request "$(jq --arg output "$output" "$fallback" <<< "$light")"
  done
done

expect true pull_request "$(jq '
  .changes.outputs.solver_corpus = "true" | .["solver-corpus"].result = "success"
' <<< "$light")"
expect true pull_request "$(jq '
  .changes.outputs.solver_corpus = "false" | .["solver-corpus"].result = "skipped"
' <<< "$full")"
for invalid in \
  'del(.changes.outputs.solver_corpus)' \
  '.changes.outputs.solver_corpus = false' \
  '.changes.outputs.solver_corpus = "unknown"'; do
  expect false pull_request "$(jq "$invalid" <<< "$full")"
  expect false pull_request "$(jq "$invalid" <<< "$light")"
done

for fallback in \
  '.changes |= {"result":"skipped"}' \
  'del(.changes.outputs.rust_tests)' \
  '.changes.outputs.rust_tests = false' \
  '.changes.outputs.rust_tests = "unknown"'; do
  expect true pull_request "$(jq "$fallback" <<< "$full")"
  expect false pull_request "$(jq "$fallback" <<< "$light")"
done
for status in failure cancelled skipped; do
  fallback=$(jq --arg status "$status" '
    .changes.result = $status | .changes.outputs |= map_values("false")
  ' <<< "$full")
  expect true pull_request "$fallback"
  for job in loom miri asan-solv solver-corpus recipe-corpus source-corpus builder-corpus binary-corpus xml-corpus podman-smoke rpm-changelog package-diff-qa; do
    expect false pull_request "$(jq --arg job "$job" '.[$job].result = "skipped"' <<< "$fallback")"
  done
done

non_pr=$(jq '(.loom.result, .miri.result, .["asan-solv"].result, .["source-corpus"].result, .["builder-corpus"].result, .["podman-smoke"].result, .["package-diff-qa"].result) = "skipped"' <<< "$full")
for event in push schedule workflow_dispatch; do
  expect true "$event" "$non_pr"
  expect true "$event" "$(jq '(.changes.outputs.recipe_corpus, .changes.outputs.binary_corpus, .changes.outputs.solver_corpus, .changes.outputs.xml_corpus, .changes.outputs.rpm_changelog) = "false"' <<< "$non_pr")"
  skipped_changes=$(jq '.changes |= {"result":"skipped"}' <<< "$non_pr")
  expect true "$event" "$skipped_changes"
  for job in recipe-corpus binary-corpus solver-corpus xml-corpus rpm-changelog; do
    expect false "$event" "$(jq --arg job "$job" 'del(.[$job])' <<< "$skipped_changes")"
    for status in failure cancelled skipped; do
      expect false "$event" "$(jq --arg job "$job" --arg status "$status" '
        .[$job].result = $status
      ' <<< "$skipped_changes")"
    done
  done
  for job in loom miri asan-solv source-corpus builder-corpus podman-smoke package-diff-qa; do
    expect false "$event" "$(jq --arg job "$job" '.[$job].result = "success"' <<< "$non_pr")"
  done
done

for job in test-api test-backend test-db test-rest test-storage test-ui-contracts loom miri asan-solv solver-corpus recipe-corpus source-corpus builder-corpus binary-corpus xml-corpus podman-smoke rpm-changelog package-diff-qa; do
  expect false pull_request "$(jq --arg job "$job" 'del(.[$job])' <<< "$full")"
  for status in failure cancelled; do
    for input in "$full" "$light"; do
      expect false pull_request "$(jq --arg job "$job" --arg status "$status" \
        '.[$job].result = $status' <<< "$input")"
    done
  done
  expect false pull_request "$(jq --arg job "$job" '
    .[$job].result |= if . == "success" then "skipped" else "success" end
  ' <<< "$full")"
  expect false pull_request "$(jq --arg job "$job" '
    .[$job].result |= if . == "success" then "skipped" else "success" end
  ' <<< "$light")"
done

expect false pull_request "$(jq 'del(.changes)' <<< "$full")"
expect false pull_request "$(jq '.unexpected = {"result":"success"}' <<< "$full")"
echo 'Test gate cases passed'
