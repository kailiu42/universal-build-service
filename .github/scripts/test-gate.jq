["test-api", "test-backend", "test-db", "test-rest", "test-storage"] as $shards
| {"loom": "loom", "miri": "miri", "asan-solv": "asan_solv"} as $pr_checks
| . as $jobs
| keys == (["changes", "test-ui-contracts"] + $shards + ($pr_checks | keys) | sort)
  and (
    if $event == "pull_request"
       and .changes.result == "success"
       and .changes.outputs.rust_tests == "false"
    then
      .["test-ui-contracts"].result == "success"
      and all($shards[]; $jobs[.].result == "skipped")
    else
      .["test-ui-contracts"].result == "skipped"
      and all($shards[]; $jobs[.].result == "success")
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
