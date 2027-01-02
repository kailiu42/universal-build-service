// SPDX-License-Identifier: Apache-2.0

#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

use serde_json::Value;

fn fixture_scripts() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("e2e/denoise")
}

fn require_success(command: &mut Command) {
    let output = command.output().unwrap_or_else(|error| {
        panic!("could not run {command:?}: {error}");
    });
    assert!(
        output.status.success(),
        "{command:?} failed: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn classify(cases: &Path, report: &Path) -> Command {
    let diff_bin =
        env::var_os("UBS_PACKAGE_DIFF").expect("set UBS_PACKAGE_DIFF to ubs-package-diff");
    let mut command = Command::new(env!("CARGO_BIN_EXE_ubs-qa"));
    command
        .args(["denoise", "classify", "--cases"])
        .arg(cases)
        .arg("--diff-bin")
        .arg(diff_bin)
        .arg("--out")
        .arg(report);
    command
}

#[test]
#[ignore = "requires UBS_PACKAGE_DIFF and Podman or Docker with pinned native build images"]
fn native_package_variants_have_the_expected_class_and_reason() {
    let temp = tempfile::tempdir().expect("create denoise fixture workspace");
    let cases = temp.path().join("cases");
    let report = temp.path().join("report");
    let mut classify = classify(&cases, &report);
    require_success(
        Command::new("python3")
            .arg(fixture_scripts().join("classification-cases.py"))
            .arg(&cases),
    );
    require_success(&mut classify);
}

#[test]
#[ignore = "requires UBS_PACKAGE_DIFF and UBS_DENOISE_UPSTREAM fetched with fetch.sh"]
fn locked_distribution_packages_have_the_expected_class_and_reason() {
    let cases = env::var_os("UBS_DENOISE_UPSTREAM")
        .expect("set UBS_DENOISE_UPSTREAM to the directory populated by fetch.sh");
    let tier = env::var("UBS_DENOISE_UPSTREAM_TIER").unwrap_or_else(|_| "full".into());
    let temp = tempfile::tempdir().expect("create denoise evidence workspace");
    require_success(
        classify(Path::new(&cases), temp.path())
            .arg("--upstream-lock")
            .arg(fixture_scripts().join("upstream.lock"))
            .arg("--upstream-tier")
            .arg(&tier),
    );
    let report: Vec<Value> = serde_json::from_slice(
        &fs::read(temp.path().join("classification.json")).expect("read classification evidence"),
    )
    .expect("parse classification evidence");
    for format in ["rpm", "deb", "arch", "apk"] {
        let count = report
            .iter()
            .filter(|entry| entry["expected"]["format"] == format)
            .count();
        let minimum = if tier == "full" { 15 } else { 1 };
        assert!(
            count >= minimum,
            "{tier} upstream corpus must contain at least {minimum} {format} pairs; got {count}"
        );
    }
}
