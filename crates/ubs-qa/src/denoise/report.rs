// SPDX-License-Identifier: Apache-2.0

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{BufWriter, Write as _},
    os::unix::fs::DirBuilderExt as _,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::Serialize;

use super::{
    classify::output_path,
    diff::{self, Format, Pair},
    sample::{Job, Package, Reason, Snapshot, Target},
};
use crate::checksum::lowercase_hex;

const META_CHANGE: &str = "meta change";
const SOURCE_CHANGE: &str = "source change";
const NOTE: &str =
    "Sample hits are not saved jobs. This report gives no estimate of jobs that could be saved.";
const IDENTITY_NOTE: &str = "OBS history does not expose durable job IDs or attempt numbers. A unique match against UBS job identity history supplies them when available. Unidentified observations are not counted as jobs.";
const CONTROL_NOTE: &str = "Exact pairs are controls, not noise hits. Unknown limit_* outcomes are resource-limit observations, not passes or failures. Changed/identity_changed can include existing build-counter changes.";

/// Diagnose adjacent snapshots offline and report observed downstream jobs.
#[derive(clap::Args)]
pub(super) struct Args {
    #[arg(long)]
    diff_bin: PathBuf,
    #[arg(long)]
    out: PathBuf,
    /// At least two snapshot directories, in any order.
    #[arg(required = true, num_args = 2..)]
    snapshots: Vec<PathBuf>,
}

#[derive(Serialize)]
struct Report<'a> {
    schema: &'static str,
    notes: [&'static str; 3],
    groups: Vec<Group<'a>>,
    samples: &'a [Sample],
    skipped_pairs: Vec<Skipped>,
    downstream: DownstreamReport,
}

#[derive(Serialize)]
struct Group<'a> {
    format: Format,
    class: &'a str,
    reason: &'a str,
    samples: usize,
    downstream_jobs: Counts,
}

#[derive(Serialize)]
struct Sample {
    target: Target,
    window: Window,
    format: Format,
    producer: String,
    before: Job,
    after: Job,
    scheduling_reason: Option<String>,
    source_change: bool,
    diagnosis: diff::Report,
}

#[derive(Clone, Copy, Serialize)]
struct Window {
    before_start: u64,
    before_end: u64,
    after_start: u64,
    after_end: u64,
}

#[derive(Serialize)]
struct Skipped {
    target: Target,
    window: Window,
    package: String,
    reason: &'static str,
}

#[derive(Clone, Copy, Default, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
enum Attribution {
    #[default]
    InsufficientEvidence,
    Attributed,
    CoTriggered,
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
enum SampleKind {
    ContainerOnly,
    ExactControl,
    Changed,
    UnknownDiagnostic,
}

#[derive(Serialize)]
struct ProducerEvidence {
    kind: SampleKind,
    format: Format,
    class: String,
    reason: String,
}

#[derive(Default, Serialize)]
struct Counts {
    attributed: usize,
    co_triggered: usize,
    insufficient_evidence: usize,
}

impl Counts {
    fn add(&mut self, attribution: Attribution) {
        match attribution {
            Attribution::Attributed => self.attributed += 1,
            Attribution::CoTriggered => self.co_triggered += 1,
            Attribution::InsufficientEvidence => self.insufficient_evidence += 1,
        }
    }
}

#[derive(Serialize)]
struct DownstreamReport {
    unique_jobs: Counts,
    jobs: Vec<JobEvidence>,
    unidentified_observations: Vec<Observation>,
}

#[derive(Serialize)]
struct JobEvidence {
    endpoint: String,
    job_id: u64,
    attempts: BTreeSet<Option<u32>>,
    attribution: Attribution,
    observations: Vec<Observation>,
}

#[derive(Serialize)]
struct Observation {
    target: Target,
    window: Window,
    package: String,
    attempt: Option<u32>,
    ready_at: Option<u64>,
    finished_at: Option<u64>,
    history_reason: Option<String>,
    reason_explain: Option<String>,
    reason_time: Option<u64>,
    reason_http_status: Option<u16>,
    identity_http_status: u16,
    keys: BTreeSet<String>,
    producers: BTreeMap<String, ProducerEvidence>,
    attribution: Attribution,
    issue: Option<&'static str>,
}

struct Loaded {
    root: PathBuf,
    snapshot: Snapshot,
}

pub(super) fn run(args: Args) -> Result<()> {
    let out = output_path(&args.out)?;
    let mut inputs = args
        .snapshots
        .into_iter()
        .map(|root| {
            let root = root
                .canonicalize()
                .with_context(|| format!("open snapshot {}", root.display()))?;
            ensure!(
                !out.starts_with(&root),
                "report output must be outside input snapshot {}",
                root.display()
            );
            let snapshot = Snapshot::load(&root)
                .with_context(|| format!("load snapshot {}", root.display()))?;
            Ok(Loaded { root, snapshot })
        })
        .collect::<Result<Vec<_>>>()?;
    ensure!(
        !out.try_exists()?,
        "report output already exists: {}",
        out.display()
    );
    inputs.sort_by(|a, b| {
        (
            &a.snapshot.target,
            a.snapshot.started_at,
            a.snapshot.ended_at,
        )
            .cmp(&(
                &b.snapshot.target,
                b.snapshot.started_at,
                b.snapshot.ended_at,
            ))
    });

    let mut samples = Vec::new();
    let mut skipped_pairs = Vec::new();
    let mut downstream = Downstream::default();
    let mut intervals = 0;
    for adjacent in inputs.windows(2) {
        let [left, right] = adjacent else {
            unreachable!("two snapshots per interval")
        };
        if left.snapshot.target != right.snapshot.target {
            continue;
        }
        ensure!(
            left.snapshot.format == right.snapshot.format
                && left.snapshot.profile == right.snapshot.profile,
            "incompatible format/profile for {} {} {}",
            left.snapshot.target.project,
            left.snapshot.target.repository,
            left.snapshot.target.arch
        );
        intervals += 1;
        let window = Window {
            before_start: left.snapshot.started_at,
            before_end: left.snapshot.ended_at,
            after_start: right.snapshot.started_at,
            after_end: right.snapshot.ended_at,
        };
        let start = samples.len();
        compare_interval(
            left,
            right,
            window,
            &args.diff_bin,
            &mut samples,
            &mut skipped_pairs,
        )?;
        downstream.observe(&left.snapshot, &right.snapshot, window, &samples[start..]);
    }
    ensure!(
        intervals > 0,
        "need adjacent snapshots for at least one target"
    );
    let mut groups = BTreeMap::new();
    for sample in &samples {
        *groups
            .entry((
                sample.format,
                sample.diagnosis.class.as_str(),
                sample.diagnosis.reason.as_str(),
            ))
            .or_insert(0) += 1;
    }
    let downstream = downstream.finish();
    let mut group_counts = BTreeMap::<_, Counts>::new();
    for job in &downstream.jobs {
        let mut matched_groups: BTreeMap<_, Attribution> = BTreeMap::new();
        for observation in &job.observations {
            for proof in observation.producers.values() {
                let category = if observation.attribution == Attribution::InsufficientEvidence {
                    Attribution::InsufficientEvidence
                } else {
                    job.attribution
                };
                matched_groups
                    .entry((proof.format, proof.class.as_str(), proof.reason.as_str()))
                    .and_modify(|old| *old = (*old).max(category))
                    .or_insert(category);
            }
        }
        for (key, attribution) in matched_groups {
            group_counts.entry(key).or_default().add(attribution);
        }
    }
    let report = Report {
        schema: "ubs.qa.denoise.report/v1",
        notes: [NOTE, IDENTITY_NOTE, CONTROL_NOTE],
        groups: groups
            .into_iter()
            .map(|((format, class, reason), samples)| Group {
                format,
                class,
                reason,
                samples,
                downstream_jobs: group_counts
                    .remove(&(format, class, reason))
                    .unwrap_or_default(),
            })
            .collect(),
        samples: &samples,
        skipped_pairs,
        downstream,
    };
    fs::create_dir_all(out.parent().context("report output has no parent")?)?;
    fs::DirBuilder::new().mode(0o700).create(&out)?;
    serde_json::to_writer_pretty(fs::File::create_new(out.join("report.json"))?, &report)?;
    markdown(&report, &out.join("report.md"))
}

fn latest_success<'a>(history: &'a [Job], package: &str) -> Option<&'a Job> {
    history
        .iter()
        .rfind(|job| job.package == package && job.code == "succeeded")
}

fn stable_success(snapshot: &Snapshot, job: &Job) -> bool {
    latest_success(&snapshot.history_before, &job.package)
        .is_some_and(|before| job.same_observation(before))
        && job.finished_at.is_some_and(|at| at <= snapshot.started_at)
}

fn aligned_reason<'a>(package: Option<&'a Package>, job: &Job) -> Option<&'a Reason> {
    let reason = package?.reason.as_ref()?;
    if reason.time.is_some()
        && reason.time == job.ready_at
        && reason
            .explain
            .as_deref()
            .is_some_and(|text| job.reason.as_deref().is_none_or(|history| text == history))
    {
        return Some(reason);
    }
    None
}

fn compare_interval(
    left: &Loaded,
    right: &Loaded,
    window: Window,
    bin: &Path,
    samples: &mut Vec<Sample>,
    skipped: &mut Vec<Skipped>,
) -> Result<()> {
    let old = &left.snapshot;
    let new = &right.snapshot;
    let previous: BTreeMap<_, _> = old
        .history
        .iter()
        .filter(|job| job.code == "succeeded")
        .map(|job| (job.package.as_str(), job))
        .collect();
    let current: BTreeMap<_, _> = new
        .history
        .iter()
        .filter(|job| job.code == "succeeded")
        .map(|job| (job.package.as_str(), job))
        .collect();
    for (name, after) in current {
        let Some(&before) = previous.get(name) else {
            continue;
        };
        if before.same_observation(after)
            || before.job_id.zip(after.job_id).is_some_and(|(a, b)| a == b)
        {
            continue;
        }
        let files = old.packages.get(name).zip(new.packages.get(name));
        let issue = if !stable_success(old, before)
            || !stable_success(new, after)
            || !matches!(before.finished_at.zip(after.finished_at), Some((a,b)) if a < b)
        {
            Some("successful_history_not_stable")
        } else if !files.is_some_and(|(a, b)| {
            [a, b].into_iter().all(|package| {
                package.stable_listing
                    && package.result_code == "succeeded"
                    && package.result_code_after.as_deref() == Some("succeeded")
            }) && (!a.artifacts.is_empty() || !b.artifacts.is_empty())
        }) {
            Some("artifact_capture_not_stable")
        } else {
            None
        };
        if let Some(reason) = issue {
            skipped.push(Skipped {
                target: new.target.clone(),
                window,
                package: name.to_owned(),
                reason,
            });
            continue;
        }
        let (a, b) = files.context("paired artifacts missing")?;
        let a_root = a.originals(&left.root);
        let b_root = b.originals(&right.root);
        let diagnosis = diff::compare_checked(
            bin,
            Pair {
                left: &a_root,
                right: &b_root,
                format: new.format,
                profile: &new.profile,
                arch: &new.target.arch,
                stage: "build",
                entries: None,
                expanded_bytes: None,
            },
            |left, right| {
                verify_capture(a, &a_root, left)?;
                verify_capture(b, &b_root, right)
            },
        )
        .with_context(|| format!("diagnose {name}"))?;
        let scheduling_reason = after
            .reason
            .clone()
            .or_else(|| aligned_reason(Some(b), after).and_then(|reason| reason.explain.clone()));
        let source_change = scheduling_reason.as_deref() == Some(SOURCE_CHANGE)
            || before
                .srcmd5
                .as_ref()
                .zip(after.srcmd5.as_ref())
                .is_some_and(|(before, after)| before != after);
        samples.push(Sample {
            target: new.target.clone(),
            window,
            format: new.format,
            producer: name.to_owned(),
            before: before.clone(),
            after: after.clone(),
            scheduling_reason,
            source_change,
            diagnosis,
        });
    }
    Ok(())
}

fn verify_capture(package: &Package, root: &Path, actual: &diff::Inventory) -> Result<()> {
    ensure!(
        actual.len() == package.artifacts.len(),
        "snapshot artifact count drift in {}",
        root.display()
    );
    for (name, expected) in &package.artifacts {
        let observed = actual
            .get(&lowercase_hex(name.as_bytes()))
            .with_context(|| format!("missing original {}", root.join(name).display()))?;
        ensure!(
            observed.size == expected.size && observed.sha256 == expected.sha256,
            "snapshot artifact drift: {}",
            root.join(name).display()
        );
    }
    Ok(())
}

type Owners<'a> = BTreeMap<&'a str, BTreeSet<&'a str>>;

fn producers(snapshot: &Snapshot) -> Owners<'_> {
    let mut owners = Owners::new();
    for (producer, package) in &snapshot.packages {
        if !package.stable_listing {
            continue;
        }
        for filename in package.artifacts.keys() {
            if let Some(name) = binary_name(snapshot.format, filename) {
                for key in [filename.as_str(), name] {
                    owners.entry(key).or_default().insert(producer);
                }
            }
        }
    }
    owners
}

fn binary_name(format: Format, filename: &str) -> Option<&str> {
    // Reason keys use binary package names, not source package names. Match
    // only native binary filename forms; sidecars cannot own dependency keys.
    let name = match format {
        Format::Rpm => {
            let stem = filename.strip_suffix(".rpm")?;
            let (nvr, arch) = stem.rsplit_once('.')?;
            if matches!(arch, "src" | "nosrc") {
                return None;
            }
            nvr.rsplitn(3, '-').nth(2)?
        }
        Format::Deb => {
            let stem = [".deb", ".ddeb", ".udeb"]
                .into_iter()
                .find_map(|suffix| filename.strip_suffix(suffix))?;
            let (name, rest) = stem.split_once('_')?;
            rest.split_once('_')?;
            name
        }
        Format::Arch => {
            let (stem, compression) = filename.rsplit_once(".pkg.tar")?;
            if !matches!(
                compression,
                "" | ".gz" | ".bz2" | ".xz" | ".zst" | ".lrz" | ".lzo" | ".Z" | ".lz4" | ".lz"
            ) {
                return None;
            }
            stem.rsplitn(4, '-').nth(3)?
        }
        Format::Apk => {
            let stem = filename.strip_suffix(".apk")?;
            let (versioned, revision) = stem.rsplit_once("-r")?;
            if revision.is_empty() || !revision.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let (name, version) = versioned.rsplit_once('-')?;
            if !version.as_bytes().first()?.is_ascii_digit() {
                return None;
            }
            name
        }
    };
    (!name.is_empty()).then_some(name)
}

#[derive(Default)]
struct Downstream {
    jobs: BTreeMap<(String, u64), Vec<Observation>>,
    unidentified: Vec<Observation>,
}

impl Downstream {
    fn observe(&mut self, left: &Snapshot, right: &Snapshot, window: Window, samples: &[Sample]) {
        let candidates: BTreeMap<_, _> = samples
            .iter()
            .filter_map(|sample| {
                let kind = match sample.diagnosis.class.as_str() {
                    "ContainerOnly" => SampleKind::ContainerOnly,
                    "Exact" => SampleKind::ExactControl,
                    "Changed" => SampleKind::Changed,
                    "Unknown" => SampleKind::UnknownDiagnostic,
                    _ => return None,
                };
                Some((sample.producer.as_str(), (sample, kind)))
            })
            .collect();
        if candidates.is_empty() {
            return;
        }
        let old_owners = producers(left);
        let new_owners = producers(right);
        for job in &right.history {
            if job
                .reason
                .as_deref()
                .is_some_and(|reason| reason != META_CHANGE)
                || (job.started_at.is_none()
                    && !matches!(job.code.as_str(), "succeeded" | "unchanged"))
                || job
                    .finished_at
                    .is_some_and(|finished| finished <= window.before_start)
                || left.history.iter().any(|old| job.same_observation(old))
            {
                continue;
            }
            let eligible: BTreeMap<_, _> = candidates
                .iter()
                .filter(|(name, (sample, _))| {
                    **name != job.package
                        && job.finished_at.zip(sample.after.finished_at).is_none_or(
                            |(finished, producer_finished)| producer_finished <= finished,
                        )
                })
                .map(|(&name, &candidate)| (name, candidate))
                .collect();
            if eligible.is_empty() {
                continue;
            }
            let package = right.packages.get(&job.package);
            let reason = package.and_then(|capture| capture.reason.as_ref());
            let aligned = aligned_reason(package, job);
            if aligned
                .and_then(|reason| reason.explain.as_deref())
                .is_some_and(|text| text != META_CHANGE)
            {
                continue;
            }
            let matched = aligned
                .filter(|reason| !reason.changes.is_empty())
                .map(|reason| match_keys(reason, &eligible, &old_owners, &new_owners));
            if matched
                .as_ref()
                .is_some_and(|matched| matched.producers.is_empty() && !matched.ambiguous)
            {
                continue;
            }
            let issue = match (&matched, aligned) {
                (_, _) if reason.is_none() => Some("reason_missing"),
                (_, None) => Some("reason_not_bound_to_job"),
                (None, _) => Some("dependency_keys_missing"),
                (Some(matched), _) if matched.ambiguous => Some("dependency_owner_ambiguous_or_key_invalid"),
                _ if !matches!(job.ready_at.zip(job.finished_at), Some((ready, finished))
                    if window.before_end < ready && ready <= finished && finished <= window.after_start)
                    || !right.history_before.iter().any(|before| job.same_observation(before))
                    || (right.history_before.len() >= right.history_limit as usize
                        && right.history_before.first().and_then(|row| row.finished_at).is_none_or(|first| first >= window.before_end))
                    => Some("job_window_not_covered"),
                (Some(matched), _) if matched.producers.keys().any(|name| {
                    let sample = eligible[*name].0;
                    !matches!(sample.after.finished_at.zip(job.ready_at), Some((producer, ready)) if window.before_end < producer && producer <= ready)
                }) => Some("producer_not_settled_before_downstream_ready"),
                (Some(matched), _) if matched.producers.keys().any(|name| eligible[*name].0.after.job_id.is_none())
                    => Some("producer_job_id_unavailable"),
                _ if job.job_id.is_none() => Some("job_id_unavailable"),
                _ => None,
            };
            let attribution = if issue.is_some() {
                Attribution::InsufficientEvidence
            } else if matched
                .as_ref()
                .is_some_and(|result| result.other_cause || result.producers.len() > 1)
            {
                Attribution::CoTriggered
            } else {
                Attribution::Attributed
            };
            let producers = match matched {
                Some(matched) if !matched.producers.is_empty() => matched.producers,
                _ => eligible
                    .iter()
                    .map(|(&name, &(_, kind))| (name, kind))
                    .collect(),
            };
            let observation = Observation {
                target: right.target.clone(),
                window,
                package: job.package.clone(),
                attempt: job.attempt,
                ready_at: job.ready_at,
                finished_at: job.finished_at,
                history_reason: job.reason.clone(),
                reason_explain: reason.and_then(|r| r.explain.clone()),
                reason_time: reason.and_then(|r| r.time),
                reason_http_status: package.map(|package| package.reason_http_status),
                identity_http_status: right.identity_http_status,
                keys: reason
                    .into_iter()
                    .flat_map(|r| r.changes.iter().map(|change| change.key.clone()))
                    .collect(),
                producers: producers
                    .into_iter()
                    .map(|(name, kind)| {
                        let sample = eligible[name].0;
                        (
                            name.to_owned(),
                            ProducerEvidence {
                                kind,
                                format: sample.format,
                                class: sample.diagnosis.class.clone(),
                                reason: sample.diagnosis.reason.clone(),
                            },
                        )
                    })
                    .collect(),
                attribution,
                issue,
            };
            if let Some(job_id) = job.job_id {
                self.jobs
                    .entry((right.target.endpoint.clone(), job_id))
                    .or_default()
                    .push(observation);
            } else {
                self.unidentified.push(observation);
            }
        }
    }

    fn finish(self) -> DownstreamReport {
        let mut unique_jobs = Counts::default();
        let mut jobs = Vec::new();
        for ((endpoint, job_id), observations) in self.jobs {
            // A later/current reason can fail to bind to an older observation.
            // Keep that observation, but do not downgrade a covered observation
            // of the same job. Distinct proven triggers are a global co-trigger.
            let mut attribution = observations
                .iter()
                .map(|observation| observation.attribution)
                .max()
                .unwrap_or_default();
            let proven: BTreeSet<_> = observations
                .iter()
                .filter(|observation| observation.attribution != Attribution::InsufficientEvidence)
                .flat_map(|observation| {
                    observation
                        .producers
                        .keys()
                        .map(|name| (&observation.target, name))
                })
                .collect();
            if proven.len() > 1 {
                attribution = Attribution::CoTriggered;
            }
            unique_jobs.add(attribution);
            let attempts = observations
                .iter()
                .map(|observation| observation.attempt)
                .collect();
            jobs.push(JobEvidence {
                endpoint,
                job_id,
                attempts,
                attribution,
                observations,
            });
        }
        DownstreamReport {
            unique_jobs,
            jobs,
            unidentified_observations: self.unidentified,
        }
    }
}

#[derive(Default)]
struct Match<'a> {
    producers: BTreeMap<&'a str, SampleKind>,
    ambiguous: bool,
    other_cause: bool,
}

fn match_keys<'a>(
    reason: &Reason,
    eligible: &BTreeMap<&'a str, (&Sample, SampleKind)>,
    old: &Owners<'_>,
    new: &Owners<'_>,
) -> Match<'a> {
    let mut result = Match::default();
    for change in &reason.changes {
        // The UBS scheduler records its direct object checksum separately
        // under this prefix. It is not an additional dependency path.
        let key = change
            .key
            .strip_prefix("ubs-rebuild-sha256:")
            .unwrap_or(&change.key);
        let segments: Vec<_> = key.split('/').collect();
        let (before, after) = match change.change.as_str() {
            "added" => (false, true),
            "removed" => (true, false),
            "md5sum" => (true, true),
            _ => {
                result.ambiguous = true;
                continue;
            }
        };
        if segments.iter().any(|segment| segment.is_empty()) {
            result.ambiguous = true;
            continue;
        }
        result.other_cause |= segments.len() > 1;
        for segment in segments {
            let owners: BTreeSet<_> = [
                before.then(|| old.get(segment)).flatten(),
                after.then(|| new.get(segment)).flatten(),
            ]
            .into_iter()
            .flatten()
            .flatten()
            .copied()
            .collect();
            if owners.len() > 1 {
                result.ambiguous = true;
            }
            let mut matched = false;
            for owner in owners {
                if let Some((&producer, &(_, kind))) = eligible.get_key_value(owner) {
                    result.producers.insert(producer, kind);
                    matched = true;
                }
            }
            result.other_cause |= !matched;
        }
    }
    result
}

fn markdown(report: &Report<'_>, path: &Path) -> Result<()> {
    let mut out = BufWriter::new(fs::File::create_new(path)?);
    writeln!(out, "# Denoise sampling report\n")?;
    for note in report.notes {
        writeln!(out, "{note}\n")?;
    }
    writeln!(
        out,
        "## Paired build observations\n\nA job can appear in more than one group. The global counts below deduplicate across all groups.\n\n| Format | Class | Reason | Samples | Attributed | Co-triggered | Insufficient evidence |\n| --- | --- | --- | ---: | ---: | ---: | ---: |"
    )?;
    for row in &report.groups {
        writeln!(
            out,
            "| {} | {} | {} | {} | {} | {} | {} |",
            row.format.name(),
            row.class,
            row.reason,
            row.samples,
            row.downstream_jobs.attributed,
            row.downstream_jobs.co_triggered,
            row.downstream_jobs.insufficient_evidence
        )?;
    }
    let counts = &report.downstream.unique_jobs;
    writeln!(
        out,
        "\n## Downstream observations (globally unique identified jobs)\n\n- attributed: {}\n- co_triggered: {}\n- insufficient_evidence: {}\n",
        counts.attributed, counts.co_triggered, counts.insufficient_evidence
    )?;
    writeln!(
        out,
        "Observations without a job ID are listed separately in `report.json` and are not included in these counts. Per-pair scheduling reasons, skipped pairs, attempt evidence and Exact controls are also in `report.json`."
    )?;
    out.flush()?;
    Ok(())
}
