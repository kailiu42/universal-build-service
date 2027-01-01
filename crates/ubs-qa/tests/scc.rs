//! Independent RFC-0008 replay. No scheduler, storage, or policy implementation imports.

use std::{
    env,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

#[path = "../src/checksum.rs"]
mod checksum;
#[path = "scc/compat.rs"]
mod compat;
#[path = "scc/trace.rs"]
mod trace;

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    const LIMIT: u64 = 64 * 1024 * 1024;
    (|| {
        let mut data = Vec::new();
        File::open(path)?.take(LIMIT + 1).read_to_end(&mut data)?;
        ensure!(data.len() as u64 <= LIMIT, "capture exceeds size limit");
        Ok(serde_json::from_slice(&data)?)
    })()
    .with_context(|| format!("reading {}", path.display()))
}

fn hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Distribution {
    dataset: String,
    revision: String,
    graph: String,
    stimuli: String,
    events: [String; 3],
    artifacts: [String; 3],
    comparison_case: String,
    legacy: Metrics,
    observe: Metrics,
    bounded: Metrics,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Metrics {
    jobs: u64,
    peak_queue: u64,
    waves: Option<u8>,
    elapsed_ms: u64,
    storage_bytes: u64,
    freeze_reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: u8,
    revision: String,
    // Names of observed distributions. Omission is reported as not verified,
    // never inferred from a synthetic fixture or from host OS information.
    distributions: Vec<String>,
}

fn distributions(root: &Path, manifest: &Manifest) -> Result<serde_json::Value> {
    let known = ["leap-16.0", "slfo"];
    for (index, name) in manifest.distributions.iter().enumerate() {
        ensure!(
            known.contains(&name.as_str()) && !manifest.distributions[..index].contains(name),
            "unexpected or duplicate distribution"
        );
    }
    let mut report = serde_json::Map::new();
    for name in known {
        let row = if manifest.distributions.iter().any(|value| value == name) {
            let evidence: Distribution = read_json(&root.join(format!("{name}/summary.json")))?;
            ensure!(
                evidence.dataset == name && evidence.revision == manifest.revision,
                "{name}: dataset or revision mismatch"
            );
            for digest in [&evidence.graph, &evidence.stimuli]
                .into_iter()
                .chain(&evidence.events)
                .chain(&evidence.artifacts)
            {
                ensure!(hex(digest, 64), "{name}: invalid provenance digest");
            }
            ensure!(
                evidence.legacy.jobs > 0
                    && evidence.legacy.jobs == evidence.observe.jobs
                    && evidence.legacy.freeze_reason.is_none()
                    && evidence.observe.freeze_reason.is_none()
                    && evidence
                        .bounded
                        .waves
                        .is_some_and(|w| (1..=16).contains(&w))
                    && evidence.bounded.jobs > 0
                    && [&evidence.legacy, &evidence.observe, &evidence.bounded]
                        .into_iter()
                        .all(|m| m.elapsed_ms > 0 && m.peak_queue > 0 && m.storage_bytes > 0),
                "{name}: invalid or incomplete comparative metrics"
            );
            let runs = trace::verify(root.join(name).as_path())?;
            let row = runs
                .as_array()
                .and_then(|rows| {
                    rows.iter()
                        .find(|row| row["case"] == evidence.comparison_case)
                })
                .with_context(|| format!("{name}: missing bounded comparison case"))?;
            ensure!(
                row["logical_jobs"] == evidence.bounded.jobs
                    && row["waves"] == serde_json::json!(evidence.bounded.waves)
                    && row["peak_queue"] == evidence.bounded.peak_queue
                    && row["elapsed_ms"] == evidence.bounded.elapsed_ms
                    && row["peak_candidate_bytes"] == evidence.bounded.storage_bytes
                    && row["freeze_reason"] == serde_json::json!(evidence.bounded.freeze_reason),
                "{name}: bounded metrics differ from observed trial"
            );
            serde_json::json!({"status": "checked_capture", "runs": runs, "metrics": evidence})
        } else {
            serde_json::json!({"status": "not_verified", "reason": "no authorized capture supplied"})
        };
        report.insert(name.into(), row);
    }
    Ok(report.into())
}

#[test]
#[ignore = "use e2e/scc.sh with a real capture archive"]
fn replay() -> Result<()> {
    let manifest_path = PathBuf::from(env::var_os("UBS_QA_SCC_MANIFEST").context("set manifest")?);
    let root = manifest_path.parent().context("manifest has no parent")?;
    let manifest: Manifest = read_json(&manifest_path)?;
    ensure!(
        manifest.schema_version == 1 && hex(&manifest.revision, 40),
        "unsupported manifest version or invalid revision"
    );
    let status = Command::new("python3")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/e2e/scc/policy.py"))
        .arg("--replay")
        .arg(root.join("policy.json"))
        .status()
        .context("running project policy replay")?;
    ensure!(
        status.success(),
        "project policy replay rejected the capture"
    );
    compat::verify(root)?;
    let report = serde_json::json!({
        "revision": manifest.revision,
        "check": "evidence_consistency_not_origin_attestation",
        "policy": "checked_capture",
        "compatibility": "checked_capture",
        "builds": trace::verify(root)?,
        "distribution_replay": distributions(root, &manifest)?,
        "out_of_scope": ["rpm-interface-v1", "authorized edge pruning", "pruning-specific forced rebuild"]
    });
    if let Some(output) = env::var_os("UBS_QA_SCC_REPORT") {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(output)?;
        serde_json::to_writer_pretty(file, &report)?;
    }
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}
