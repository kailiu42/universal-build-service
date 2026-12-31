//! CLI regression tests for RFC-0009 lab evidence replay.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use anyhow::Result;
use serde_json::{Value, json};

fn cli(action: &str, args: &[&Path]) -> Result<Output> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ubs-qa"));
    command.args(["e2e", "check", action]);
    for (option, path) in ["--out", "--lab"].into_iter().zip(args) {
        command.arg(if action == "replay" {
            "--input"
        } else {
            option
        });
        command.arg(path);
    }
    Ok(command.output()?)
}

fn matrix() -> Value {
    json!({
        "schema_version": 2,
        "ubs_revision": "1111111111111111111111111111111111111111",
        "builds": [
            {
                "format": "rpm", "version": "fixture", "arch": "x86_64", "backend": "kvm",
                "mode": "server", "wave": "none", "cache": "none"
            },
            {
                "format": "yocto", "version": "kirkstone", "arch": "x86_64", "backend": "kvm",
                "mode": "server", "wave": "precise", "cache": "cold"
            },
        ],
    })
}

fn save(dir: &Path, matrix: &Value) -> Result<()> {
    fs::write(dir.join("matrix.json"), serde_json::to_vec(matrix)?)?;
    Ok(())
}

#[test]
fn mixed_trigger_assembles_policy_and_input_events_separately() -> Result<()> {
    let driver_tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("e2e/check/test_schedule_run.py");
    let result = Command::new("python3")
        .arg("-B")
        .arg(driver_tests)
        .output()?;
    assert!(
        result.status.success(),
        "schedule assembly regression failed:\n{}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(())
}

#[test]
fn replay_accepts_selected_cells_but_requires_their_evidence() -> Result<()> {
    let archive = tempfile::tempdir()?;
    save(archive.path(), &matrix())?;
    let result = cli("replay", &[archive.path()])?;
    assert!(!result.status.success());
    let stderr = String::from_utf8(result.stderr)?;
    for slice in ["contract", "schedule", "builds"] {
        assert!(
            stderr.contains(&format!("{slice}: NOT ACCEPTED")),
            "{stderr}"
        );
    }
    assert!(String::from_utf8(result.stdout)?.contains("no live staging verification performed"));
    Ok(())
}

#[test]
fn replay_rejects_an_unsupported_archive_schema() -> Result<()> {
    let archive = tempfile::tempdir()?;
    let mut old = matrix();
    old["schema_version"] = json!(1);
    save(archive.path(), &old)?;
    let result = cli("replay", &[archive.path()])?;
    assert!(!result.status.success());
    assert!(String::from_utf8(result.stderr)?.contains("unsupported check matrix schema"));
    Ok(())
}

#[test]
fn replay_rejects_duplicate_cells() -> Result<()> {
    let archive = tempfile::tempdir()?;
    let mut duplicate = matrix();
    let builds = duplicate["builds"].as_array_mut().expect("matrix array");
    let first = builds.first().expect("matrix cell").clone();
    builds.push(first);
    save(archive.path(), &duplicate)?;
    let result = cli("replay", &[archive.path()])?;
    assert!(!result.status.success());
    assert!(String::from_utf8(result.stderr)?.contains("duplicate cell rpm"));
    Ok(())
}

#[test]
fn live_refuses_to_claim_evidence_without_lab_inputs() -> Result<()> {
    let lab = tempfile::tempdir()?;
    let output = lab.path().join("output");
    save(lab.path(), &matrix())?;
    fs::write(lab.path().join("collector"), "#!/bin/sh\nexit 0\n")?;
    let result = cli("live", &[&output, lab.path()])?;
    assert!(!result.status.success());
    let stderr = String::from_utf8(result.stderr)?;
    assert!(stderr.contains("UNVERIFIED: missing lab input"));
    assert!(stderr.contains("browser-config.json"));
    assert!(!output.exists(), "preflight must not create an archive");
    Ok(())
}

#[cfg(unix)]
#[test]
fn live_does_not_start_if_a_lab_adapter_cannot_execute() -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let lab = tempfile::tempdir()?;
    let output = lab.path().join("output");
    save(lab.path(), &matrix())?;
    fs::write(lab.path().join("browser-config.json"), "{}")?;
    let adapter = lab.path().join("schedule-lab");
    fs::write(&adapter, "#!/bin/sh\nexit 0\n")?;
    fs::set_permissions(&adapter, fs::Permissions::from_mode(0o600))?;
    let result = cli("live", &[&output, lab.path()])?;
    assert!(!result.status.success());
    let stderr = String::from_utf8(result.stderr)?;
    assert!(stderr.contains("lab adapter is not executable"));
    assert!(stderr.contains("schedule-lab"));
    assert!(!output.exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn replay_rejects_linked_evidence_files() -> Result<()> {
    let archive = tempfile::tempdir()?;
    let unrelated = tempfile::tempdir()?;
    save(unrelated.path(), &matrix())?;
    std::os::unix::fs::symlink(
        unrelated.path().join("matrix.json"),
        archive.path().join("matrix.json"),
    )?;
    let result = cli("replay", &[archive.path()])?;
    assert!(!result.status.success());
    assert!(String::from_utf8(result.stderr)?.contains("without symlinks: matrix.json"));
    Ok(())
}
