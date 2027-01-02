def pr_skip($output):
  $event == "pull_request"
  and .changes.result == "success"
  and .changes.outputs[$output] == "false";

["test-api", "test-backend", "test-db", "test-rest", "test-storage"] as $shards
| {
    "loom": "loom",
    "miri": "miri",
    "asan-solv": "asan_solv",
    "source-corpus": "source_corpus",
    "builder-corpus": "builder_corpus",
    "package-diff-qa": "package_diff",
    "podman-smoke": "podman_smoke"
  } as $pr_checks
| . as $jobs
| keys == (["changes", "test-ui-contracts", "recipe-corpus", "binary-corpus", "solver-corpus", "xml-corpus", "rpm-changelog"] + $shards + ($pr_checks | keys) | sort)
  and (
    if pr_skip("rust_tests") then
      .["test-ui-contracts"].result == "success"
      and all($shards[]; $jobs[.].result == "skipped")
    else
      .["test-ui-contracts"].result == "skipped"
      and all($shards[]; $jobs[.].result == "success")
    end
  )
  and .["recipe-corpus"].result == (if pr_skip("recipe_corpus") then "skipped" else "success" end)
  and .["binary-corpus"].result == (if pr_skip("binary_corpus") then "skipped" else "success" end)
  and .["xml-corpus"].result == (if pr_skip("xml_corpus") then "skipped" else "success" end)
  and .["rpm-changelog"].result == (if pr_skip("rpm_changelog") then "skipped" else "success" end)
  and (
    .["solver-corpus"].result as $result
    | if $event != "pull_request" or .changes.result != "success" then
        $result == "success"
      else
        (.changes.outputs.solver_corpus == "true" and $result == "success")
        or (.changes.outputs.solver_corpus == "false" and $result == "skipped")
      end
  )
  and all($pr_checks | to_entries[];
    $jobs[.key].result == (
      if $event == "pull_request"
         and ($jobs.changes.result != "success" or $jobs.changes.outputs[.value] != "false")
      then "success"
      else "skipped"
      end
    )
  )
