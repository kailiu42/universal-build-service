//! Verify the exported RPM and lifecycle evidence from an authorized K3s run.

use std::{env, fs, path::Path};

use anyhow::{Context, Result, ensure};
use serde_json::Value;

fn evidence(report: &Path, file: &str) -> Result<Value> {
    let path = report.join(file);
    serde_json::from_slice(&fs::read(&path).with_context(|| format!("read {}", path.display()))?)
        .with_context(|| format!("decode {}", path.display()))
}

fn positive(object: &Value, field: &str) -> Result<u64> {
    object[field]
        .as_u64()
        .filter(|value| *value != 0)
        .with_context(|| format!("missing positive {field}"))
}

#[test]
#[ignore = "post-merge: set UBS_QA_POD_REPORT to a completed disposable userns or Kata run"]
fn verify_native_pod_report() -> Result<()> {
    let report = env::var_os("UBS_QA_POD_REPORT").context("set UBS_QA_POD_REPORT")?;
    let report = Path::new(&report);
    let run = evidence(report, "run.json")?;
    ensure!(run["status"] == "passed", "Pod run did not pass");
    let scope = evidence(report, "pod-scope.json")?;
    let commit = fs::read_to_string(report.join("commit.txt"))?;
    ensure!(
        scope["commit"] == commit.trim(),
        "scope does not match run revision"
    );
    ensure!(
        scope["mode"] == run["mode"],
        "scope does not match run mode"
    );
    match scope["mode"].as_str() {
        Some("userns") => ensure!(
            scope["runtime_class"].is_null(),
            "userns selected a RuntimeClass"
        ),
        Some("kata") => ensure!(
            scope["runtime_class"]
                .as_str()
                .is_some_and(|class| !class.is_empty()),
            "Kata did not select a RuntimeClass"
        ),
        _ => anyhow::bail!("unexpected Pod mode"),
    }

    let steps = evidence(report, "report.json")?;
    let steps = steps["steps"].as_array().context("missing step results")?;
    for id in [
        "pod.preflight",
        "pod.rpm.build",
        "pod.rpm.install",
        "pod.restart",
        "pod.cancel",
    ] {
        ensure!(
            steps
                .iter()
                .any(|step| step["id"] == id && step["status"] == "pass"),
            "missing successful {id}"
        );
    }
    let rpm = evidence(report, "pod.rpm.build.json")?;
    let restart = evidence(report, "pod.restart.json")?;
    let cancel = evidence(report, "pod.cancel.json")?;
    ensure!(
        rpm["successful_transfers"] == 1,
        "expected one RPM transfer"
    );
    ensure!(
        restart["kubernetes"]["original_pod_succeeded"] == true
            && restart["obs_attempt_count"] == 1,
        "restart did not retain the original build through settlement"
    );
    ensure!(
        cancel["kubernetes"]["original_pod_deleted"] == true && cancel["late_success"] == false,
        "cancellation evidence does not rule out a late result"
    );
    for build in [&rpm, &restart["kubernetes"], &cancel["kubernetes"]] {
        let resources = build["resources"]
            .as_array()
            .context("missing resource evidence")?;
        let [resources] = resources.as_slice() else {
            anyhow::bail!("each scenario must have exactly one original Pod");
        };
        let overhead = positive(build, "input_budget_bytes")?
            .checked_add(positive(build, "output_budget_bytes")?)
            .and_then(|n| n.checked_add(build["writable_layer_margin_bytes"].as_u64()?))
            .context("missing or overflowing storage overhead")?;
        ensure!(
            positive(resources, "workspace_budget_bytes")?.checked_add(overhead)
                == Some(positive(resources, "ephemeral_storage_bytes")?),
            "ephemeral-storage budget does not cover build and transfer"
        );
    }
    let install = evidence(report, "pod.rpm.install.json")?;
    let archives = install["archives"]
        .as_array()
        .context("missing installed archives")?;
    let [rpm] = archives.as_slice() else {
        anyhow::bail!("expected a single installed RPM");
    };
    ensure!(
        install["network"] == "none"
            && rpm["name"] == "hello.rpm"
            && rpm["sha256"].as_str().is_some_and(|sha| {
                sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit())
            }),
        "missing digest for the offline-installed RPM"
    );
    Ok(())
}
