// SPDX-License-Identifier: Apache-2.0

#![cfg(target_os = "linux")]

use std::{
    ffi::OsStr,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, ensure};
use ubs_builder::runtime::rpm_changelog::{convert, convert_for_spec, select};

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/changelogs");

fn inputs(dir: &Path, extension: &str) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(dir).with_context(|| format!("list {}", dir.display()))? {
        let entry = entry?;
        let path = entry.path();
        if path.extension() == Some(OsStr::new(extension)) {
            ensure!(
                entry.file_type()?.is_file(),
                "{} is not a file",
                path.display()
            );
            paths.push(path);
        }
    }
    paths.sort_unstable();
    Ok(paths)
}

fn read(path: &Path) -> Result<Vec<u8>> {
    fs::read(path).with_context(|| format!("read {}", path.display()))
}

fn compare(expected: &[u8], actual: &[u8]) -> Result<()> {
    if expected == actual {
        return Ok(());
    }
    let index = expected
        .iter()
        .zip(actual)
        .position(|(a, b)| a != b)
        .unwrap_or(expected.len().min(actual.len()));
    anyhow::bail!(
        "byte {index}: expected {:02x?} ({} bytes total), got {:02x?} ({} bytes total)",
        &expected[index..expected.len().min(index + 32)],
        expected.len(),
        &actual[index..actual.len().min(index + 32)],
        actual.len()
    );
}

fn check_cases(paths: &[PathBuf], check: impl Fn(&Path) -> Result<()>) -> Result<()> {
    let mut mismatches = String::new();
    let mut failures = 0;
    for path in paths {
        if let Err(error) = check(path) {
            failures += 1;
            writeln!(mismatches, "{}: {error:#}", path.display())?;
        }
    }
    eprintln!("compared {} fixtures; {failures} differences", paths.len());
    ensure!(failures == 0, "{mismatches}");
    Ok(())
}

fn heading_dates(changelog: &[u8]) -> Result<Vec<&str>> {
    // Only headings start with "* " at column zero; body bullets are indented.
    // The date occupies the next 15 bytes ("Wed Jan  1 2025").
    let mut dates = changelog
        .split(|&byte| byte == b'\n')
        .filter_map(|line| line.strip_prefix(b"* "))
        .map(|heading| {
            let date = heading.get(..15).context("truncated RPM heading date")?;
            Ok(std::str::from_utf8(date)?)
        })
        .collect::<Result<Vec<_>>>()?;
    // RPM may reorder entries by day. Compare the dates with multiplicity.
    dates.sort_unstable();
    Ok(dates)
}

fn check_dataset_conversion(path: &Path) -> Result<()> {
    let bytes = read(path)?;
    let actual = convert(&bytes);
    if path.with_extension("rejected").try_exists()? {
        ensure!(
            !path.with_extension("expected").try_exists()?,
            "both accepted and rejected oracle results exist"
        );
        ensure!(
            actual.is_err(),
            "oracle rejected the input; Rust accepted it"
        );
        return Ok(());
    }
    let expected = read(&path.with_extension("expected"))?;
    compare(&expected, actual?.as_deref().unwrap_or_default())
}

#[test]
fn convert_golden() -> Result<()> {
    let paths = inputs(&Path::new(FIXTURES).join("convert"), "changes")?;
    ensure!(paths.len() >= 24, "incomplete OBS changelog corpus");
    check_cases(&paths, |path| {
        let input = read(path)?;
        let expected = read(&path.with_extension("expected"))?;
        let spec = convert_for_spec(&input).context("convert for RPM spec")?;
        let spec_dates = heading_dates(spec.as_deref().unwrap_or_default())?;
        let expected_dates = heading_dates(&expected)?;
        ensure!(
            spec_dates.len() == expected_dates.len(),
            "RPM spec: expected {} headings, got {}",
            expected_dates.len(),
            spec_dates.len()
        );
        for (expected, actual) in expected_dates.into_iter().zip(spec_dates) {
            ensure!(
                expected == actual,
                "RPM spec heading date: expected {expected:?}, got {actual:?}"
            );
        }
        let obs = convert(&input).context("convert for OBS")?;
        compare(&expected, obs.as_deref().unwrap_or_default()).context("OBS conversion")
    })
}

#[test]
fn select_golden() -> Result<()> {
    let paths = inputs(&Path::new(FIXTURES).join("select"), "txt")?;
    ensure!(paths.len() >= 10, "incomplete OBS selection corpus");
    check_cases(&paths, |path| {
        let input = read(path)?;
        let mut lines = std::str::from_utf8(&input)?.lines();
        let recipe = lines
            .next()
            .filter(|line| !line.is_empty())
            .context("no recipe")?;
        let expected = read(&path.with_extension("expected"))?;
        let actual = select(recipe, lines);
        match expected.strip_suffix(b"\n") {
            Some(filename) => compare(filename, actual.context("no source selected")?.as_bytes()),
            None => {
                ensure!(
                    expected.is_empty(),
                    "nonempty selection golden must end in LF"
                );
                ensure!(actual.is_none(), "unexpected selection {actual:?}");
                Ok(())
            }
        }
    })
}

#[test]
#[ignore = "requires an upstream OBS dataset and oracle output"]
fn full_dataset() -> Result<()> {
    let dir = std::env::var_os("UBS_CHANGELOG_DATASET").context("set UBS_CHANGELOG_DATASET")?;
    let paths = inputs(Path::new(&dir), "changes")?;
    ensure!(!paths.is_empty(), "no OBS changelogs in the dataset");
    check_cases(&paths, check_dataset_conversion)
}
