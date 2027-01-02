// SPDX-License-Identifier: Apache-2.0

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use super::{
    diff::{self, Fingerprint, Format, Pair},
    native::{self, Runtime},
};

const FORMATS: [Format; 4] = [Format::Rpm, Format::Deb, Format::Arch, Format::Apk];
const PACKAGE: &str = "ubs-denoise-probe";
const CLOCK_GAP: Duration = Duration::from_secs(2);

#[derive(Debug, clap::Args)]
pub(super) struct Args {
    #[arg(long)]
    plan: PathBuf,
    #[arg(long)]
    out: PathBuf,
    #[arg(long, default_value = "ubsc")]
    ubsc: PathBuf,
    #[arg(long)]
    diff_bin: Option<PathBuf>,
    /// Source fixture driver; defaults to materialize.sh beside the plan.
    #[arg(long)]
    materialize: Option<PathBuf>,
    #[arg(long, value_enum)]
    format: Option<Format>,
    /// Permit an actual rebuild on each configured disposable server target.
    #[arg(long)]
    server: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Perturbation {
    Baseline,
    Clock,
    Path,
    Locale,
    Order,
    Parallel,
    ServerRebuild,
}

impl Perturbation {
    const fn name(self) -> &'static str {
        match self {
            Self::Baseline => "baseline",
            Self::Clock => "clock",
            Self::Path => "path",
            Self::Locale => "locale",
            Self::Order => "order",
            Self::Parallel => "parallel",
            Self::ServerRebuild => "server_rebuild",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    perturbations: Vec<Perturbation>,
    #[serde(default)]
    local: BTreeMap<Format, Local>,
    #[serde(default)]
    server: BTreeMap<Format, Server>,
}

#[derive(Deserialize)]
struct Local {
    #[serde(flatten)]
    target: Target,
    #[serde(default)]
    offline: bool,
    backend: Option<Backend>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Backend {
    Podman,
    Kvm,
}

#[derive(Deserialize)]
struct Server {
    #[serde(flatten)]
    target: Target,
    #[serde(default = "server_wait")]
    wait_seconds: u64,
}

const fn server_wait() -> u64 {
    300
}

#[derive(Deserialize)]
struct Target {
    project: String,
    repository: String,
    arch: String,
    profile: String,
    apiurl: Option<String>,
    expected_epoch: Option<u64>,
}

impl Target {
    fn validate(&self) -> Result<()> {
        for part in [&self.project, &self.repository, &self.arch] {
            ensure!(
                !part.is_empty()
                    && !matches!(part.as_str(), "." | "..")
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.:+".contains(&b)),
                "invalid target component {part:?}"
            );
        }
        ensure!(
            !self.profile.is_empty(),
            "diagnostic profile must not be empty"
        );
        ensure!(
            self.expected_epoch != Some(0),
            "expected_epoch must be positive"
        );
        if let Some(apiurl) = &self.apiurl {
            let url = reqwest::Url::parse(apiurl)?;
            ensure!(
                matches!(url.scheme(), "http" | "https")
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none(),
                "apiurl must be HTTP(S) without credentials, query or fragment"
            );
        }
        Ok(())
    }
}

#[derive(Serialize)]
struct Matrix {
    schema: u8,
    local_baselines: BTreeMap<Format, Attempt>,
    server_baselines: BTreeMap<Format, Attempt>,
    rows: Vec<Row>,
}

#[derive(Serialize)]
struct Row {
    format: Format,
    perturbation: Perturbation,
    coverage: Coverage,
    reasons: Vec<String>,
    trial: Option<Attempt>,
    expected_epoch: Option<u64>,
    profile: Option<String>,
    diagnostic: Option<diff::Report>,
    native_field_differences: BTreeMap<String, FieldDifference>,
    residual: Option<String>,
}

#[derive(Serialize)]
struct FieldDifference {
    removed: Vec<String>,
    added: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Coverage {
    Executed,
    NotCovered,
}

#[derive(Default, Serialize)]
struct Attempt {
    commands: Vec<Receipt>,
    sources: BTreeMap<String, Fingerprint>,
    creation_order: Vec<String>,
    artifacts: Option<PathBuf>,
    originals: BTreeMap<String, Fingerprint>,
    epoch: Option<Epoch>,
    witness: BTreeMap<String, String>,
    native: Option<native::Observation>,
    job: Option<Job>,
    errors: Vec<String>,
}

#[derive(Serialize)]
struct Receipt {
    argv: Vec<String>,
    cwd: Option<PathBuf>,
    env: BTreeMap<String, Option<String>>,
    started_unix_ms: u128,
    exit_code: Option<i32>,
    stdout: PathBuf,
    stderr: PathBuf,
}

#[derive(PartialEq, Eq, Serialize)]
struct Epoch {
    value: Option<u64>,
    source: String,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
struct Job {
    id: Option<u64>,
    attempt: Option<u32>,
    bcnt: Option<u64>,
    source: String,
    versrel: String,
    started: u64,
    finished: u64,
    worker: Option<String>,
    reason: Option<String>,
    code: String,
}

struct Harness {
    ubsc: PathBuf,
    diff_bin: PathBuf,
    materialize: PathBuf,
    runtime: std::result::Result<Runtime, String>,
    affinity: std::result::Result<String, String>,
}

pub(super) fn run(args: Args) -> Result<()> {
    let plan: Plan = toml::from_str(&fs::read_to_string(&args.plan).context("read denoise plan")?)
        .context("parse denoise plan")?;
    let mut seen = BTreeSet::new();
    ensure!(
        !plan.perturbations.is_empty(),
        "no local perturbations configured"
    );
    for perturbation in &plan.perturbations {
        ensure!(
            !matches!(
                perturbation,
                Perturbation::Baseline | Perturbation::ServerRebuild
            ) && seen.insert(perturbation.name()),
            "invalid or repeated perturbation {}",
            perturbation.name()
        );
    }
    for target in plan
        .local
        .values()
        .map(|local| &local.target)
        .chain(plan.server.values().map(|server| &server.target))
    {
        target.validate()?;
    }
    for server in plan.server.values() {
        ensure!(
            (1..=3600).contains(&server.wait_seconds),
            "server wait_seconds must be 1–3600"
        );
    }

    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&args.out)?;
    ensure!(
        fs::read_dir(&args.out)?.next().is_none(),
        "--out must be empty"
    );
    let out = args.out.canonicalize()?;
    let materialize = args
        .materialize
        .unwrap_or_else(|| args.plan.with_file_name("materialize.sh"));
    let harness = Harness {
        ubsc: resolve_program(args.ubsc)?,
        diff_bin: resolve_program(
            args.diff_bin
                .or_else(|| std::env::var_os("UBS_PACKAGE_DIFF").map(PathBuf::from))
                .unwrap_or_else(|| "ubs-package-diff".into()),
        )?,
        materialize: std::path::absolute(materialize)?,
        runtime: Runtime::detect().map_err(|error| error.to_string()),
        affinity: first_cpu().map_err(|error| error.to_string()),
    };
    let mut matrix = Matrix {
        schema: 1,
        local_baselines: BTreeMap::new(),
        server_baselines: BTreeMap::new(),
        rows: Vec::new(),
    };
    for format in FORMATS
        .into_iter()
        .filter(|format| args.format.is_none_or(|only| *format == only))
    {
        let dir = out.join(format.name());
        fs::create_dir(&dir)?;
        let baseline = if let Some(target) = plan.local.get(&format) {
            harness.local_build(format, target, Perturbation::Baseline, &dir)?
        } else {
            Attempt::unavailable("local target not configured in plan")
        };
        matrix.local_baselines.insert(format, baseline);
        let baseline = matrix
            .local_baselines
            .get(&format)
            .context("missing matrix baseline")?;
        for &perturbation in &plan.perturbations {
            let mut trial = match plan.local.get(&format) {
                Some(local) => harness.local_build(format, local, perturbation, &dir)?,
                None => Attempt::unavailable("local target not configured in plan"),
            };
            assess_perturbation(baseline, &mut trial, perturbation);
            let target = plan.local.get(&format).map(|local| &local.target);
            // Persist attempts in chronological order even if a later format is interrupted.
            matrix
                .rows
                .push(harness.row(format, perturbation, baseline, trial, target));
            write_matrix(&out, &matrix)?;
        }
        matrix.rows.push(if args.server {
            if let Some(server) = plan.server.get(&format) {
                let root = dir.join("server");
                fs::create_dir(&root)?;
                let (base, trial) = harness.server_build(format, server, &root)?;
                let row = harness.row(
                    format,
                    Perturbation::ServerRebuild,
                    &base,
                    trial,
                    Some(&server.target),
                );
                matrix.server_baselines.insert(format, base);
                row
            } else {
                Row::unavailable(format, "server target not configured in plan")
            }
        } else {
            Row::unavailable(format, "server rebuild not requested (--server)")
        });
        write_matrix(&out, &matrix)?;
    }
    Ok(())
}

fn resolve_program(path: PathBuf) -> Result<PathBuf> {
    if path.components().count() > 1 || path.is_absolute() {
        Ok(std::path::absolute(path)?)
    } else {
        Ok(path)
    }
}

fn write_matrix(out: &Path, matrix: &Matrix) -> Result<()> {
    let temp = out.join(".run.json");
    let mut writer = std::io::BufWriter::new(fs::File::create(&temp)?);
    serde_json::to_writer_pretty(&mut writer, matrix)?;
    use std::io::Write as _;
    writer.write_all(b"\n")?;
    writer.flush()?;
    fs::rename(temp, out.join("run.json"))?;
    Ok(())
}

impl Attempt {
    fn unavailable(error: impl Into<String>) -> Self {
        Self {
            errors: vec![error.into()],
            ..Self::default()
        }
    }

    fn command(&mut self, command: &mut Command, dir: &Path, label: &str) -> Result<Output> {
        let stdout = dir.join(format!("{label}.stdout"));
        let stderr = dir.join(format!("{label}.stderr"));
        let started_unix_ms = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
        let mut receipt = Receipt {
            argv: std::iter::once(command.get_program())
                .chain(command.get_args())
                .map(|value| value.to_string_lossy().into_owned())
                .collect(),
            cwd: command.get_current_dir().map(Path::to_path_buf),
            env: command
                .get_envs()
                .map(|(key, value)| {
                    (
                        key.to_string_lossy().into_owned(),
                        value.map(|value| value.to_string_lossy().into_owned()),
                    )
                })
                .collect(),
            started_unix_ms,
            exit_code: None,
            stdout,
            stderr,
        };
        let output = command.stdin(Stdio::null()).output();
        if let Ok(output) = &output {
            receipt.exit_code = output.status.code();
            fs::write(&receipt.stdout, &output.stdout)?;
            fs::write(&receipt.stderr, &output.stderr)?;
        }
        self.commands.push(receipt);
        let output = output.with_context(|| format!("start {label}"))?;
        ensure!(
            output.status.success(),
            "{label} exited with {} (see command logs)",
            output.status
        );
        Ok(output)
    }

    fn built(
        &mut self,
        format: Format,
        artifacts: PathBuf,
        log: &[u8],
        harness: &Harness,
        dir: &Path,
    ) -> Result<()> {
        let inventory = diff::inventory(&artifacts)?;
        ensure!(!inventory.is_empty(), "no artifacts collected");
        self.originals = inventory;
        self.artifacts = Some(artifacts.clone());
        let log = String::from_utf8_lossy(log);
        self.epoch = parse_epoch(&log, format)
            .map_err(|error| self.errors.push(format!("{error:#}")))
            .ok();
        self.witness = witness(&log);
        let probe = (|| {
            let runtime = *harness
                .runtime
                .as_ref()
                .map_err(|error| anyhow::anyhow!("{error}"))?;
            let (image, mut command) = runtime.probe(format, &artifacts)?;
            let output = self.command(&mut command, dir, "native")?;
            native::parse(image, &output.stdout)
        })();
        match probe {
            Ok(observation) => self.native = Some(observation),
            Err(error) => self.errors.push(format!("native probe: {error:#}")),
        }
        Ok(())
    }
}

impl Row {
    fn unavailable(format: Format, reason: &str) -> Self {
        Self {
            format,
            perturbation: Perturbation::ServerRebuild,
            coverage: Coverage::NotCovered,
            reasons: vec![reason.into()],
            trial: None,
            expected_epoch: None,
            profile: None,
            diagnostic: None,
            native_field_differences: BTreeMap::new(),
            residual: None,
        }
    }
}

impl Harness {
    fn ubsc(&self, target: &Target) -> Command {
        let mut command = Command::new(&self.ubsc);
        if let Some(apiurl) = &target.apiurl {
            command.args(["-A", apiurl]);
        }
        command
    }

    fn local_build(
        &self,
        format: Format,
        local: &Local,
        perturbation: Perturbation,
        dir: &Path,
    ) -> Result<Attempt> {
        let step = dir.join(perturbation.name());
        fs::create_dir(&step)?;
        let mut attempt = Attempt::default();
        let outcome = (|| {
            let root = dir.join("local-root");
            let checkout = dir.join("checkout");
            let (root, checkout) = match perturbation {
                Perturbation::Path => {
                    (step.join("different-root"), step.join("different-checkout"))
                }
                Perturbation::Order => {
                    // Reverse creation in a fresh tree, then use the same host path as
                    // the baseline so directory relocation is not a second perturbation.
                    let fresh = step.join("fresh-checkout");
                    self.sources(format, true, &fresh, &mut attempt, &step)?;
                    if checkout.exists() {
                        fs::rename(&checkout, step.join("forward-checkout"))?;
                    }
                    fs::rename(fresh, &checkout)?;
                    (root, checkout)
                }
                _ => (root, checkout),
            };
            if !checkout.exists() {
                self.sources(format, false, &checkout, &mut attempt, &step)?;
            } else if attempt.sources.is_empty() {
                attempt.sources = diff::inventory(&checkout)?;
            }
            let target = &local.target;
            let mut command = if matches!(perturbation, Perturbation::Parallel) {
                let cpu = self
                    .affinity
                    .as_ref()
                    .map_err(|error| anyhow::anyhow!("{error}"))?;
                let mut command = Command::new("taskset");
                let ubsc = self.ubsc(target);
                command
                    .args(["-c", cpu])
                    .arg(ubsc.get_program())
                    .args(ubsc.get_args());
                command
            } else {
                self.ubsc(target)
            };
            let tz = if matches!(perturbation, Perturbation::Clock) {
                thread::sleep(CLOCK_GAP);
                "UTC+09"
            } else {
                "UTC"
            };
            let locale = if matches!(perturbation, Perturbation::Locale) {
                "C.UTF-8"
            } else {
                "C"
            };
            command
                .current_dir(checkout)
                .env("TZ", tz)
                .env("LANG", locale)
                .env("LC_ALL", locale)
                .env_remove("SOURCE_DATE_EPOCH")
                .args(["build", "--clean", "--root"])
                .arg(&root)
                .args(["--alternative-project", &target.project]);
            if let Some(backend) = local.backend {
                command.args([
                    "--backend",
                    match backend {
                        Backend::Podman => "podman",
                        Backend::Kvm => "kvm",
                    },
                ]);
            }
            if local.offline {
                command.arg("--offline");
            }
            command.args([target.repository.as_str(), &target.arch, recipe(format)]);
            let output = match attempt.command(&mut command, &step, "build") {
                Ok(output) => output,
                Err(error) => {
                    if let Ok(log) = fs::read_to_string(step.join("build.stderr")) {
                        attempt.epoch = parse_epoch(&log, format).ok();
                        attempt.witness = witness(&log);
                    }
                    return Err(error);
                }
            };
            let stdout = std::str::from_utf8(&output.stdout)?;
            let mut paths = stdout
                .lines()
                .filter_map(|line| line.strip_prefix("Published artifacts: "));
            let published = Path::new(
                paths
                    .next()
                    .context("ubsc did not report verified artifacts")?,
            )
            .canonicalize()?;
            ensure!(
                paths.next().is_none() && published.starts_with(&root),
                "unexpected ubsc artifact directory"
            );
            attempt.built(format, published, &output.stderr, self, &step)
        })();
        let forward = step.join("forward-checkout");
        if matches!(perturbation, Perturbation::Order) && forward.exists() {
            fs::rename(dir.join("checkout"), step.join("reverse-checkout"))?;
            fs::rename(forward, dir.join("checkout"))?;
        }
        if let Err(error) = outcome {
            attempt.errors.push(format!("{error:#}"));
        }
        Ok(attempt)
    }

    fn sources(
        &self,
        format: Format,
        reverse: bool,
        out: &Path,
        attempt: &mut Attempt,
        dir: &Path,
    ) -> Result<()> {
        let output = attempt.command(
            Command::new("bash")
                .arg(&self.materialize)
                .args(["source", format.name(), "base"])
                .arg(out)
                .arg(if reverse { "reverse" } else { "forward" }),
            dir,
            "materialize",
        )?;
        attempt.creation_order = std::str::from_utf8(&output.stdout)?
            .lines()
            .filter_map(|line| line.strip_prefix("created "))
            .map(str::to_owned)
            .collect();
        attempt.sources = diff::inventory(out)?;
        ensure!(!attempt.sources.is_empty(), "source fixture is empty");
        Ok(())
    }

    fn row(
        &self,
        format: Format,
        perturbation: Perturbation,
        baseline: &Attempt,
        trial: Attempt,
        target: Option<&Target>,
    ) -> Row {
        let mut row = Row {
            format,
            perturbation,
            coverage: Coverage::NotCovered,
            reasons: baseline
                .errors
                .iter()
                .map(|reason| format!("baseline: {reason}"))
                .chain(trial.errors.iter().map(|reason| format!("trial: {reason}")))
                .collect(),
            diagnostic: None,
            native_field_differences: BTreeMap::new(),
            residual: None,
            expected_epoch: target.and_then(|target| target.expected_epoch),
            profile: target.map(|target| target.profile.clone()),
            trial: None,
        };
        let Some(target) = target else {
            row.trial = Some(trial);
            return row;
        };
        for (side, attempt) in [("baseline", baseline), ("trial", &trial)] {
            match (target.expected_epoch, &attempt.epoch) {
                (Some(expected), Some(epoch)) if epoch.source == "explicit" && epoch.value == Some(expected) => {}
                (Some(expected), _) => row.reasons.push(format!(
                    "{side}: build log did not confirm explicit epoch {expected}; requires UBS-781 plumbing and a matching buildinfo/verified offline lock"
                )),
                (None, _) => row.reasons.push(format!("{side}: no independent expected_epoch configured")),
            }
        }
        if let (Some(left), Some(right)) = (&baseline.native, &trial.native) {
            let names: BTreeSet<_> = left.fields.keys().chain(right.fields.keys()).collect();
            for name in names {
                let before = left.fields.get(name);
                let after = right.fields.get(name);
                if before == after {
                    continue;
                }
                let before: BTreeSet<_> = before.into_iter().flatten().collect();
                let after: BTreeSet<_> = after.into_iter().flatten().collect();
                row.native_field_differences.insert(
                    name.clone(),
                    FieldDifference {
                        removed: before.difference(&after).copied().cloned().collect(),
                        added: after.difference(&before).copied().cloned().collect(),
                    },
                );
            }
        }
        if let (Some(left), Some(right)) = (&baseline.artifacts, &trial.artifacts) {
            match diff::compare(
                &self.diff_bin,
                Pair {
                    left,
                    right,
                    format,
                    profile: &target.profile,
                    arch: &target.arch,
                    stage: "build",
                    entries: None,
                    expanded_bytes: None,
                },
            ) {
                Ok(report) => {
                    let counter_sync = format == Format::Rpm
                        && report.reason == "identity_changed"
                        && matches!((&baseline.job, &trial.job), (Some(left), Some(right))
                            if matches!((left.bcnt, right.bcnt), (Some(a), Some(b)) if b > a)
                                && left.source == right.source && left.versrel != right.versrel
                                && left.id.zip(right.id).is_some_and(|(a, b)| a != b));
                    if report.class == "Unknown" {
                        row.reasons
                            .push(format!("diagnostic inconclusive: {}", report.reason));
                    }
                    if matches!(report.class.as_str(), "Changed" | "Unknown") {
                        row.residual = Some(if counter_sync {
                            "counter_sync_identity_change".into()
                        } else {
                            report.reason.clone()
                        });
                    }
                    row.diagnostic = Some(report);
                }
                Err(error) => row.reasons.push(format!("diagnostic: {error:#}")),
            }
        } else {
            row.reasons.push("missing artifact pair".into());
        }
        if row.reasons.is_empty() {
            row.coverage = Coverage::Executed;
        }
        row.trial = Some(trial);
        row
    }
}

impl Harness {
    fn server_build(
        &self,
        format: Format,
        server: &Server,
        root: &Path,
    ) -> Result<(Attempt, Attempt)> {
        let base_dir = root.join("baseline");
        let trial_dir = root.join("rebuild");
        fs::create_dir(&base_dir)?;
        fs::create_dir(&trial_dir)?;
        let mut base = Attempt::default();
        let mut trial = Attempt::default();
        let target = &server.target;
        let baseline = (|| {
            let history = self.history(target, &mut base, &base_dir, "history-before")?;
            let first = history
                .into_iter()
                .next()
                .context("server has no completed baseline job")?;
            self.capture_server(format, target, first, &mut base, &base_dir)
        })();
        if let Err(error) = baseline {
            base.errors.push(format!("{error:#}"));
            trial
                .errors
                .push("rebuild not submitted without a stable server baseline".into());
            return Ok((base, trial));
        }
        let result = (|| {
            let before = base.job.as_ref().context("missing server baseline job")?;
            self.require_server_idle(target, &mut trial, &trial_dir, "result-before-rebuild")?;
            ensure!(
                self.history(target, &mut trial, &trial_dir, "history-at-rebuild")?
                    .first()
                    .is_some_and(|job| same_job(job, before)),
                "server baseline job changed before the rebuild request"
            );
            trial.command(
                self.ubsc(target).args([
                    "rebuild",
                    target.project.as_str(),
                    PACKAGE,
                    &target.repository,
                    &target.arch,
                ]),
                &trial_dir,
                "rebuild",
            )?;
            let wait = Instant::now();
            let limit = Duration::from_secs(server.wait_seconds);
            let mut poll = 0;
            let after = loop {
                let jobs = self.history(
                    target,
                    &mut trial,
                    &trial_dir,
                    &format!("history-poll-{poll}"),
                )?;
                if jobs.first().is_some_and(|job| !same_job(job, before)) {
                    let [new, previous] = jobs.as_slice() else {
                        bail!("server did not retain both completed jobs");
                    };
                    ensure!(
                        same_job(previous, before),
                        "server completed additional jobs during the rebuild window"
                    );
                    ensure!(
                        new.code == "succeeded"
                            && new.reason.as_deref() == Some("rebuild")
                            && new.source == before.source
                            && new.started >= before.finished
                            && new.finished > before.finished,
                        "new server job is not a successful explicit rebuild of the baseline sources"
                    );
                    break jobs.into_iter().next().context("missing rebuilt job")?;
                }
                let remaining = limit.saturating_sub(wait.elapsed());
                ensure!(
                    !remaining.is_zero(),
                    "no new completed job after {} seconds",
                    server.wait_seconds
                );
                thread::sleep(remaining.min(Duration::from_secs(3)));
                poll += 1;
            };
            self.capture_server(format, target, after, &mut trial, &trial_dir)?;
            match (before.id, trial.job.as_ref().and_then(|job| job.id)) {
                (Some(left), Some(right)) if left != right => {}
                _ => trial
                    .errors
                    .push("distinct backend job identifiers were not proven".into()),
            }
            Ok::<_, anyhow::Error>(())
        })();
        if let Err(error) = result {
            trial.errors.push(format!("{error:#}"));
        }
        Ok((base, trial))
    }

    fn capture_server(
        &self,
        format: Format,
        target: &Target,
        mut job: Job,
        attempt: &mut Attempt,
        dir: &Path,
    ) -> Result<()> {
        ensure!(
            job.code == "succeeded",
            "latest server job was {}",
            job.code
        );
        self.require_server_idle(target, attempt, dir, "result-before-download")?;
        let binaries = dir.join("artifacts");
        let positional = [
            target.project.as_str(),
            PACKAGE,
            &target.repository,
            &target.arch,
        ];
        attempt.command(
            self.ubsc(target)
                .args(["getbinaries", "--sources", "--debuginfo", "--destdir"])
                .arg(&binaries)
                .args(positional),
            dir,
            "getbinaries",
        )?;
        let log = attempt.command(
            self.ubsc(target)
                .args(["buildlog", "--lastsucceeded"])
                .args(positional),
            dir,
            "buildlog",
        )?;
        self.require_server_idle(target, attempt, dir, "result-after-download")?;
        ensure!(
            self.history(target, attempt, dir, "history-after-download")?
                .first()
                .is_some_and(|observed| same_job(observed, &job)),
            "server job changed while downloading artifacts and log"
        );
        if let Err(error) = self.server_identity(target, attempt, dir, &mut job) {
            attempt
                .errors
                .push(format!("server job identity: {error:#}"));
        }
        attempt.job = Some(job);
        attempt.built(format, binaries, &log.stdout, self, dir)
    }

    fn history(
        &self,
        target: &Target,
        attempt: &mut Attempt,
        dir: &Path,
        label: &str,
    ) -> Result<Vec<Job>> {
        let path = format!(
            "/build/{}/{}/{}/_jobhistory?package={PACKAGE}&limit=2",
            target.project, target.repository, target.arch
        );
        let output = attempt.command(self.ubsc(target).args(["api", &path]), dir, label)?;
        let doc = roxmltree::Document::parse(std::str::from_utf8(&output.stdout)?)?;
        let root = doc.root_element();
        ensure!(
            root.has_tag_name("jobhistlist"),
            "invalid OBS job history response"
        );
        let mut jobs = root
            .children()
            .filter(|node| {
                node.has_tag_name("jobhist") && node.attribute("package") == Some(PACKAGE)
            })
            .map(|node| {
                let required = |key| {
                    node.attribute(key)
                        .filter(|text| !text.is_empty())
                        .with_context(|| format!("server job history lacks {key}"))
                };
                Ok(Job {
                    id: None,
                    attempt: None,
                    bcnt: node.attribute("bcnt").map(str::parse).transpose()?,
                    source: required("srcmd5")?.into(),
                    versrel: required("versrel")?.into(),
                    started: required("starttime")?.parse()?,
                    finished: required("endtime")?.parse()?,
                    worker: node.attribute("workerid").map(str::to_owned),
                    reason: node.attribute("reason").map(str::to_owned),
                    code: required("code")?.into(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        jobs.sort_unstable_by_key(|job| std::cmp::Reverse((job.finished, job.started)));
        Ok(jobs)
    }

    fn require_server_idle(
        &self,
        target: &Target,
        attempt: &mut Attempt,
        dir: &Path,
        label: &str,
    ) -> Result<()> {
        let path = format!("/build/{}/_result", target.project);
        let path = query(
            &path,
            &[
                ("repository", &target.repository),
                ("arch", &target.arch),
                ("package", PACKAGE),
            ],
        )?;
        let output = attempt.command(self.ubsc(target).args(["api", &path]), dir, label)?;
        let doc = roxmltree::Document::parse(std::str::from_utf8(&output.stdout)?)?;
        let mut statuses = doc
            .root_element()
            .children()
            .filter(|node| {
                node.has_tag_name("result")
                    && node.attribute("project") == Some(target.project.as_str())
                    && node.attribute("repository") == Some(target.repository.as_str())
                    && node.attribute("arch") == Some(target.arch.as_str())
            })
            .flat_map(|node| node.children())
            .filter(|node| {
                node.has_tag_name("status") && node.attribute("package") == Some(PACKAGE)
            });
        ensure!(
            statuses
                .next()
                .is_some_and(|node| node.attribute("code") == Some("succeeded"))
                && statuses.next().is_none(),
            "server target is not unambiguously succeeded"
        );
        Ok(())
    }

    fn server_identity(
        &self,
        target: &Target,
        attempt: &mut Attempt,
        dir: &Path,
        job: &mut Job,
    ) -> Result<()> {
        let path = format!("/ui-api/v1/projects/{}/job-history", target.project);
        let path = query(
            &path,
            &[
                ("repository", &target.repository),
                ("arch", &target.arch),
                ("limit", "100"),
            ],
        )?;
        let output = attempt.command(
            self.ubsc(target).args(["api", &path]),
            dir,
            "job-identities",
        )?;
        let history: Identities =
            serde_json::from_slice(&output.stdout).context("parse UBS job identity history")?;
        let bcnt = job
            .bcnt
            .context("OBS history does not report a build counter")?;
        let mut matches = history.items.into_iter().filter(|item| {
            item.package == PACKAGE
                && item.code == job.code
                && item.bcnt == bcnt
                && item.target.project == target.project
                && item.target.repository == target.repository
                && item.target.arch == target.arch
                && item.versrel == job.versrel
                && item.srcmd5 == job.source
                && item.worker == job.worker
                && item.started_at.as_deref().and_then(super::sample::unix_utc) == Some(job.started)
                && super::sample::unix_utc(&item.finished_at) == Some(job.finished)
        });
        let item = matches.next().context("no matching UBS job identity")?;
        ensure!(matches.next().is_none(), "ambiguous UBS job identity");
        job.id = Some(item.job_id);
        job.attempt = Some(item.attempt);
        Ok(())
    }
}

fn query(path: &str, pairs: &[(&str, &str)]) -> Result<String> {
    let mut url = reqwest::Url::parse(&format!("https://localhost{path}"))?;
    url.query_pairs_mut().extend_pairs(pairs.iter().copied());
    Ok(format!(
        "{}?{}",
        url.path(),
        url.query().context("missing query")?
    ))
}

fn same_job(left: &Job, right: &Job) -> bool {
    left.source == right.source
        && left.versrel == right.versrel
        && left.bcnt == right.bcnt
        && left.started == right.started
        && left.finished == right.finished
        && left.worker == right.worker
        && left.reason == right.reason
        && left.code == right.code
}

#[derive(Deserialize)]
struct Identities {
    items: Vec<Identity>,
}

#[derive(Deserialize)]
struct Identity {
    target: IdentityTarget,
    package: String,
    code: String,
    job_id: u64,
    attempt: u32,
    bcnt: u64,
    versrel: String,
    srcmd5: String,
    worker: Option<String>,
    started_at: Option<String>,
    finished_at: String,
}

#[derive(Deserialize)]
struct IdentityTarget {
    project: String,
    repository: String,
    arch: String,
}

const fn recipe(format: Format) -> &'static str {
    match format {
        Format::Rpm => "ubs-denoise-probe.spec",
        Format::Deb => "ubs-denoise-probe_1.0.dsc",
        Format::Arch => "PKGBUILD",
        Format::Apk => "APKBUILD",
    }
}

fn first_cpu() -> Result<String> {
    let status = fs::read_to_string("/proc/self/status").context("read host CPU affinity")?;
    let list = status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
        .context("host CPU affinity list absent")?
        .trim();
    ensure!(
        list.contains(['-', ',']),
        "at least two allowed host CPUs are needed"
    );
    let first = list
        .split(['-', ','])
        .next()
        .context("empty host CPU mask")?;
    Ok(first
        .parse::<u32>()
        .context("invalid host CPU mask")?
        .to_string())
}

fn tokens(line: &str) -> impl Iterator<Item = (&str, &str)> {
    line.split_whitespace()
        .filter_map(|part| part.split_once('='))
}

fn parse_epoch(log: &str, format: Format) -> Result<Epoch> {
    let expected = match format {
        Format::Deb => "debian",
        Format::Apk => "alpine",
        _ => format.name(),
    };
    let mut observation = None;
    for evidence in log.lines().filter_map(|line| {
        line.split_once("reproducibility policy=1 ")
            .map(|(_, record)| record)
    }) {
        let mut source = None;
        let mut epoch = None;
        let mut found_format = None;
        for (key, value) in tokens(evidence) {
            let field = match key {
                "source" => &mut source,
                "epoch" => &mut epoch,
                "format" => &mut found_format,
                _ => continue,
            };
            ensure!(
                field.replace(value).is_none(),
                "duplicate {key} in reproducibility evidence"
            );
        }
        ensure!(
            found_format == Some(expected),
            "unexpected reproducibility format"
        );
        let source = source.context("missing source in reproducibility evidence")?;
        let value = match (
            source,
            epoch.context("missing epoch in reproducibility evidence")?,
        ) {
            ("missing", "missing") => None,
            ("explicit", value) => {
                let value = value.parse().context("invalid explicit build epoch")?;
                ensure!(value != 0, "explicit epoch must be positive");
                Some(value)
            }
            _ => bail!("invalid reproducibility epoch/source combination"),
        };
        let next = Epoch {
            value,
            source: source.into(),
        };
        if let Some(previous) = &observation {
            ensure!(
                previous == &next,
                "conflicting epoch/source evidence in log"
            );
        } else {
            observation = Some(next);
        }
    }
    observation.context("missing authoritative reproducibility epoch/source evidence")
}

fn witness(log: &str) -> BTreeMap<String, String> {
    log.lines()
        .filter_map(|line| line.split_once("denoise-probe ").map(|(_, line)| line))
        .flat_map(tokens)
        .map(|(key, value)| (key.into(), value.into()))
        .collect()
}

fn assess_perturbation(base: &Attempt, trial: &mut Attempt, perturbation: Perturbation) {
    if base.artifacts.is_none() || trial.artifacts.is_none() {
        return;
    }
    if !base
        .sources
        .iter()
        .map(|(name, fingerprint)| (name, &fingerprint.sha256))
        .eq(trial
            .sources
            .iter()
            .map(|(name, fingerprint)| (name, &fingerprint.sha256)))
    {
        trial
            .errors
            .push("source bytes did not stay constant".into());
    }
    let changed = |field| match (base.witness.get(field), trial.witness.get(field)) {
        (Some(left), Some(right)) => left != right,
        _ => false,
    };
    let reason = match perturbation {
        Perturbation::Clock if !changed("zone") => {
            Some("clock gap injected, but recipe did not observe a different UTC offset")
        }
        Perturbation::Locale if !changed("locale") || !changed("charmap") => {
            Some("host locale changed, but recipe did not prove a different effective locale")
        }
        Perturbation::Order
            if base.creation_order.len() < 2
                || !base
                    .creation_order
                    .iter()
                    .rev()
                    .eq(trial.creation_order.iter()) =>
        {
            Some("source creation order was not proven to be reversed")
        }
        Perturbation::Parallel if !changed("jobs") && !changed("affinity") => Some(
            "taskset constrained the host launcher, but recipe did not observe a change in jobs or CPU affinity",
        ),
        _ => None,
    };
    if let Some(reason) = reason {
        trial.errors.push(reason.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_without_authoritative_source_is_not_evidence() {
        let no_source = "[0.1s] reproducibility policy=1 format=debian epoch=1767225600";
        let explicit =
            "[0.1s] reproducibility policy=1 format=debian epoch=1767225600 source=explicit";
        let missing = "[0.1s] reproducibility policy=1 format=debian epoch=missing source=missing";
        assert!(parse_epoch(no_source, Format::Deb).is_err());
        assert!(parse_epoch(&format!("{explicit}\n{no_source}"), Format::Deb).is_err());
        assert!(parse_epoch(&format!("{explicit}\n{missing}"), Format::Deb).is_err());
        assert_eq!(
            parse_epoch(explicit, Format::Deb).unwrap().value,
            Some(1767225600)
        );
        assert_eq!(parse_epoch(missing, Format::Deb).unwrap().value, None);
    }
}
