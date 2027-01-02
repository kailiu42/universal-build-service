// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeSet;
use std::fs;
use std::io::{BufWriter, Write as _};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context as _, Result, bail, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use super::diff::{self, Format, Pair, Report};

#[derive(clap::Args)]
pub(super) struct Args {
    /// Directory with cases.json or cases.toml, or fetch.sh's output directory.
    #[arg(long)]
    cases: PathBuf,
    #[arg(long)]
    diff_bin: PathBuf,
    #[arg(long)]
    out: PathBuf,
    /// Check an upstream.lock against the fetched cases instead of a local manifest.
    #[arg(long)]
    upstream_lock: Option<PathBuf>,
    /// Run just the PR subset or the complete upstream lock.
    #[arg(long, value_enum, requires = "upstream_lock")]
    upstream_tier: Option<Tier>,
}

#[derive(Clone, Copy, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
enum Tier {
    Pr,
    Full,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cases<T> {
    case: Vec<T>,
}

#[derive(Deserialize, Serialize)]
struct Expectation {
    id: String,
    format: Format,
    profile: String,
    arch: String,
    stage: String,
    class: String,
    reason: String,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Limits {
    entries: Option<u64>,
    expanded_bytes: Option<u64>,
}

#[derive(Deserialize)]
struct Case {
    #[serde(flatten)]
    expected: Expectation,
    left: PathBuf,
    right: PathBuf,
    #[serde(default)]
    limits: Limits,
}

#[derive(Deserialize)]
struct LockedCase {
    #[serde(flatten)]
    expected: Expectation,
    tier: Tier,
    left: LockedSide,
    right: LockedSide,
}

#[derive(Deserialize)]
struct LockedSide {
    #[serde(flatten)]
    artifact: LockedArtifact,
    signature: Option<LockedArtifact>,
}

#[derive(Deserialize)]
struct LockedArtifact {
    url: String,
    size: u64,
    sha256: String,
}

struct CaseInput {
    case: Case,
    lock: Option<(LockedSide, LockedSide)>,
}

#[derive(Serialize)]
struct CaseResult<'a> {
    expected: &'a Expectation,
    #[serde(flatten)]
    outcome: Outcome,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Outcome {
    Matched { actual: Report },
    Mismatch { actual: Report },
    Error { error: String },
}

pub(super) fn run(args: Args) -> Result<()> {
    let root = args
        .cases
        .canonicalize()
        .with_context(|| format!("resolve case directory {}", args.cases.display()))?;
    let cases = match args.upstream_lock {
        Some(lock) => upstream_cases(&lock, args.upstream_tier.unwrap_or(Tier::Full))?,
        None => local_cases(&root)?,
    };
    ensure!(!cases.is_empty(), "no classification cases selected");
    let mut ids = BTreeSet::new();
    for input in &cases {
        let id = &input.case.expected.id;
        ensure!(
            !id.is_empty() && ids.insert(id),
            "empty or duplicate classification case ID: {id:?}"
        );
    }
    let output = output_path(&args.out)?;
    if output.starts_with(&root) {
        // Evidence must never add a file or directory to an artifact inventory.
        for input in &cases {
            for side in [&input.case.left, &input.case.right] {
                let side = root.join(side);
                let side = side.canonicalize().unwrap_or(side);
                ensure!(
                    !output.starts_with(&side),
                    "report directory is inside case artifact directory {}",
                    side.display()
                );
            }
        }
    }

    let report_path = output.join("classification.json");
    let mut results = Vec::with_capacity(cases.len());
    let mut failures = Vec::new();
    for input in &cases {
        let expected = &input.case.expected;
        let outcome = match compare_case(&args.diff_bin, &root, input) {
            Ok(actual) if actual.class == expected.class && actual.reason == expected.reason => {
                Outcome::Matched { actual }
            }
            Ok(actual) => {
                failures.push(format!(
                    "{}: expected {}/{}, got {}/{}",
                    expected.id, expected.class, expected.reason, actual.class, actual.reason
                ));
                Outcome::Mismatch { actual }
            }
            Err(error) => {
                failures.push(format!("{}: {error:#}", expected.id));
                Outcome::Error {
                    error: format!("{error:#}"),
                }
            }
        };
        results.push(CaseResult { expected, outcome });
    }
    fs::create_dir_all(&output)
        .with_context(|| format!("create report directory {}", output.display()))?;
    let mut report = tempfile::NamedTempFile::new_in(&output)?;
    {
        let mut file = BufWriter::new(report.as_file_mut());
        serde_json::to_writer_pretty(&mut file, &results)?;
        file.write_all(b"\n")?;
        file.flush()
            .with_context(|| format!("write report {}", report_path.display()))?;
    }
    report
        .persist(&report_path)
        .with_context(|| format!("persist report {}", report_path.display()))?;
    if !failures.is_empty() {
        bail!(
            "{} of {} classification cases failed ({}):\n{}",
            failures.len(),
            results.len(),
            report_path.display(),
            failures.join("\n")
        );
    }
    Ok(())
}

fn local_cases(root: &Path) -> Result<Vec<CaseInput>> {
    let json = root.join("cases.json");
    let toml = root.join("cases.toml");
    let path = match (json.try_exists()?, toml.try_exists()?) {
        (true, false) => json,
        (false, true) => toml,
        _ => bail!(
            "{} must contain exactly one of cases.json and cases.toml",
            root.display()
        ),
    };
    let manifest: Cases<Case> = read_cases(&path)?;
    Ok(manifest
        .case
        .into_iter()
        .map(|case| CaseInput { case, lock: None })
        .collect())
}

fn upstream_cases(path: &Path, tier: Tier) -> Result<Vec<CaseInput>> {
    let manifest: Cases<LockedCase> = read_cases(path)?;
    manifest
        .case
        .into_iter()
        .filter(|case| matches!(tier, Tier::Full) || matches!(case.tier, Tier::Pr))
        .map(|case| {
            let id = &case.expected.id;
            ensure!(
                !id.is_empty()
                    && id
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
                    && id != "."
                    && id != "..",
                "invalid upstream case ID {id:?}"
            );
            let left = Path::new(id).join("left");
            let right = Path::new(id).join("right");
            Ok(CaseInput {
                case: Case {
                    expected: case.expected,
                    left,
                    right,
                    limits: Limits::default(),
                },
                lock: Some((case.left, case.right)),
            })
        })
        .collect()
}

fn read_cases<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let parsed = if path
        .extension()
        .is_some_and(|extension| extension == "json")
    {
        serde_json::from_str(&text).map_err(anyhow::Error::from)
    } else {
        toml::from_str(&text).map_err(anyhow::Error::from)
    };
    parsed.with_context(|| format!("parse {}", path.display()))
}

fn side_path(root: &Path, relative: &Path) -> Result<PathBuf> {
    ensure!(
        !relative.as_os_str().is_empty()
            && relative
                .components()
                .all(|part| matches!(part, Component::Normal(_))),
        "expected relative case artifact directory, got {}",
        relative.display()
    );
    let path = root.join(relative);
    let resolved = path
        .canonicalize()
        .with_context(|| format!("resolve case artifact directory {}", path.display()))?;
    ensure!(
        resolved.starts_with(root),
        "case artifact directory escapes case root: {}",
        path.display()
    );
    Ok(resolved)
}

pub(super) fn output_path(path: &Path) -> Result<PathBuf> {
    // Canonicalize an existing ancestor so the check also works for fresh output directories.
    let path = std::path::absolute(path)?;
    for ancestor in path.ancestors() {
        if ancestor.try_exists()? {
            let suffix = path.strip_prefix(ancestor)?;
            ensure!(
                suffix
                    .components()
                    .all(|part| matches!(part, Component::Normal(_))),
                "report path must not traverse a nonexistent directory: {}",
                path.display()
            );
            return Ok(ancestor.canonicalize()?.join(suffix));
        }
    }
    bail!("no existing ancestor for report path {}", path.display());
}

fn compare_case(bin: &Path, root: &Path, input: &CaseInput) -> Result<Report> {
    let case = &input.case;
    let left = side_path(root, &case.left)?;
    let right = side_path(root, &case.right)?;
    diff::compare_checked(
        bin,
        Pair {
            left: &left,
            right: &right,
            format: case.expected.format,
            profile: &case.expected.profile,
            arch: &case.expected.arch,
            stage: &case.expected.stage,
            entries: case.limits.entries,
            expanded_bytes: case.limits.expanded_bytes,
        },
        |left_inventory, right_inventory| {
            if let Some((left_lock, right_lock)) = &input.lock {
                check_locked_side(&left, left_lock, left_inventory)?;
                check_locked_side(&right, right_lock, right_inventory)?;
            }
            Ok(())
        },
    )
}

fn check_locked_side(root: &Path, side: &LockedSide, inventory: &diff::Inventory) -> Result<()> {
    ensure!(
        inventory.len() == 1 + usize::from(side.signature.is_some()),
        "upstream inventory does not match lock: {}",
        root.display()
    );
    for artifact in std::iter::once(&side.artifact).chain(side.signature.as_ref()) {
        let url = reqwest::Url::parse(&artifact.url)
            .with_context(|| format!("invalid upstream URL {}", artifact.url))?;
        let name = url
            .path_segments()
            .and_then(|mut segments| segments.next_back())
            .filter(|name| !name.is_empty())
            .with_context(|| format!("upstream URL has no basename: {}", artifact.url))?;
        let original = inventory
            .get(&crate::checksum::lowercase_hex(name.as_bytes()))
            .with_context(|| format!("upstream file missing: {}", root.join(name).display()))?;
        ensure!(
            original.size == artifact.size && original.sha256 == artifact.sha256,
            "upstream file does not match lock: {}",
            root.join(name).display()
        );
    }
    Ok(())
}
