//! Run a frozen Package assignment in a qualified rootless container.

use std::{
    fs::{File, Permissions},
    io::{self, Write as _},
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context as _, Result, bail, ensure};
use md5::{Digest as _, Md5};
use sha2::Sha256;
use tokio::sync::watch;
use ubs_builder::{
    container::execute_container,
    core::TrustedProfile,
    driver::{Cancellation, ReapError, RunRequest, RunResult},
    runtime::verify_artifacts,
};
use ubs_buildrecipe::prjconf::{self, RepositoryFormat};
use ubs_model::{types::PackageFormat, xml::BuildInfo};
use ubs_proto::{
    builder::v1::{
        self as wire, IsolationClass, Outcome, Phase, ServerIdentity, StopReason, envelope::Body,
    },
    worker::v1::{CancelMode, JobOutcome, ResourceGrant, ResourceTelemetry},
};
use ubs_storage_client::{v1::MAX_RESULT_FILES, worker::DataPlaneError};

use super::{
    BuildClock, BuildDrain, BuildPlan, BuildResult, VmType, args, log, native_inputs,
    result_metadata::{Metadata, ObsStatistics},
};
use crate::{
    Runtime,
    config::WorkerConfig,
    inputs::{self, PreparedInputs},
    provider::PackageProvider,
    resources::MIB,
    slot::DrainCause,
};

const BLOCK: u64 = 4096;
const STAGING_RESERVE: u64 = 2 * MIB;
const INPUT_CONTROL_INODES: u64 = 6;
const OUTPUT_CONTROL_INODES: u64 = 10;
const PROFILE: &str = "ubs-rootless-podman";
const BOOTSTRAP: &str = "ubs-rootless-podman-bootstrap-v1";
const GENERATED: &str = "_generated_buildreqs";
const GENERATED_MAX_BYTES: usize = 100_000;

pub(super) fn validate<'a>(
    config: &WorkerConfig,
    info: &'a BuildInfo,
    pesign_admitted: bool,
) -> Result<BuildPlan<'a>> {
    ensure!(
        config.vm_type() == VmType::Podman,
        "expected rootless Podman execution"
    );
    ensure!(
        !pesign_admitted,
        "rootless Podman does not authorize PESIGN"
    );
    let arch = &config.worker.hostarch;
    let plan = args::validate_pod_for_arch(arch, info)?;
    let format = plan.package_format();
    let expected = match format {
        PackageFormat::Rpm => RepositoryFormat::Rpm,
        PackageFormat::Deb => RepositoryFormat::Debian,
        PackageFormat::Arch => RepositoryFormat::Arch,
        PackageFormat::Apk => RepositoryFormat::Apk,
    };
    let repository = if plan.config.recipe_type == "deb" {
        prjconf::effective_format(&prjconf::read_ubs_config(
            arch.as_bytes(),
            info.config.as_deref().unwrap_or_default().as_bytes(),
        ))
    } else {
        prjconf::effective_format(&plan.config)
    }
    .map_err(anyhow::Error::msg)?;
    ensure!(
        repository == expected,
        "project repository format conflicts with rootless Podman recipe"
    );
    ensure!(
        config.admits_package(format) && config.podman_package_image(format).is_some(),
        "recipe format has no admitted rootless Podman tooling image"
    );
    Ok(plan)
}

pub(crate) fn validate_quotas(config: &WorkerConfig) -> Result<()> {
    let settings = config
        .podman()
        .context("missing rootless Podman settings")?;
    input_pool(settings.input.bytes, settings.input.inodes)?;
    output_budget(
        settings.output.bytes,
        settings.output.inodes,
        config.build.logsizelimit,
    )?;
    Ok(())
}

fn input_pool(bytes: u64, inodes: u64) -> Result<u64> {
    ensure!(
        inodes >= INPUT_CONTROL_INODES,
        "rootless Podman input quota cannot hold the staging tree and objects"
    );
    bytes
        .checked_sub(STAGING_RESERVE)
        .filter(|&bytes| bytes >= 2 * BLOCK)
        .context("rootless Podman input quota cannot hold staged inputs and frozen objects")
}

#[derive(Clone)]
pub(crate) struct SlotInput {
    pub(crate) path: PathBuf,
    pub(crate) stage_cap: u64,
    object_pool: u64,
}

impl SlotInput {
    pub(crate) fn new(config: &WorkerConfig, slot: u32) -> Result<Self> {
        let settings = config
            .podman()
            .context("missing rootless Podman settings")?;
        let object_pool = input_pool(settings.input.bytes, settings.input.inodes)?;
        Ok(Self {
            path: settings.slot_root(slot).join("input/job"),
            // Downloads and the frozen object table coexist during packing.
            stage_cap: object_pool / 2,
            object_pool,
        })
    }
}

pub(crate) struct Attempt {
    pub(crate) runtime: Arc<Runtime>,
    pub(crate) root: PathBuf,
    pub(crate) input: SlotInput,
    pub(crate) info: BuildInfo,
    pub(crate) inputs: PreparedInputs,
    pub(crate) identity: ServerIdentity,
    pub(crate) grant: Option<ResourceGrant>,
    pub(crate) slot: u32,
}

pub(crate) async fn execute(
    attempt: Attempt,
    clock: BuildClock,
    mut stop: watch::Receiver<CancelMode>,
) -> BuildResult {
    let mode = *stop.borrow_and_update();
    if mode != CancelMode::Unspecified || stop.has_changed().is_err() {
        return BuildResult::empty(JobOutcome::Failed);
    }
    let cancellation = Arc::new(Cancellation::default());
    let signal = Arc::clone(&cancellation);
    let root = attempt.root.clone();
    let identity = attempt.identity;
    let mut task = tokio::task::spawn_blocking(move || {
        let result = build(&attempt, &signal);
        (attempt, result)
    });
    let joined = tokio::select! {
        biased;
        reason = async {
            stop.wait_for(|mode| *mode != CancelMode::Unspecified)
                .await
                .ok()
                .and_then(|mode| stop_reason(*mode))
                .unwrap_or(StopReason::LeaseExpired)
        } => {
            cancellation.stop(reason);
            task.await
        }
        result = &mut task => result,
    };
    let result = match joined {
        Err(error) => {
            fail(
                &root,
                identity,
                "podman_worker_task",
                error.into(),
                JobOutcome::Badhost,
                true,
            )
            .await
        }
        Ok((_, Err(error))) => {
            let retain = error.is::<ReapError>();
            let (reason, outcome) = if retain {
                ("podman_reap", JobOutcome::Badhost)
            } else if error.is::<HostFailure>() {
                ("podman_host", JobOutcome::Badhost)
            } else if let Some(error) = error.downcast_ref::<io::Error>() {
                if quota_exhausted(error) {
                    ("podman_quota", JobOutcome::Failed)
                } else {
                    ("podman_host", JobOutcome::Badhost)
                }
            } else if let Some(error) = error.downcast_ref::<DataPlaneError>() {
                (
                    "podman_input",
                    inputs::classify(error).unwrap_or(JobOutcome::Failed),
                )
            } else {
                ("podman_build", JobOutcome::Failed)
            };
            fail(&root, identity, reason, error, outcome, retain).await
        }
        Ok((attempt, Ok((mut result, recipe)))) => {
            if let Some(recipe) = recipe
                && *stop.borrow() == CancelMode::Unspecified
                && stop.has_changed().is_ok()
                && let Err(error) = write_metadata(&attempt, &recipe, clock, &mut result).await
            {
                fail(
                    &root,
                    identity,
                    "podman_metadata",
                    error,
                    JobOutcome::Badhost,
                    false,
                )
                .await
            } else {
                result
            }
        }
    };
    if *stop.borrow() != CancelMode::Unspecified || stop.has_changed().is_err() {
        return BuildResult {
            drain: result.drain,
            ..BuildResult::empty(JobOutcome::Failed)
        };
    }
    result
}

fn stop_reason(mode: CancelMode) -> Option<StopReason> {
    match mode {
        CancelMode::Unspecified => None,
        CancelMode::Discard => Some(StopReason::LeaseExpired),
        CancelMode::Kill | CancelMode::Badhost => Some(StopReason::Canceled),
    }
}

pub(crate) fn quota_exhausted(error: &io::Error) -> bool {
    error.raw_os_error() == Some(rustix::io::Errno::DQUOT.raw_os_error())
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct HostFailure(&'static str);

async fn fail(
    root: &Path,
    identity: ServerIdentity,
    reason: &'static str,
    error: anyhow::Error,
    outcome: JobOutcome,
    retain: bool,
) -> BuildResult {
    tracing::warn!(
        job_id = identity.job_id,
        attempt = identity.attempt,
        lease_generation = identity.lease_generation,
        reason,
        ?outcome,
        retain,
        "rootless Podman attempt failed"
    );
    let diagnostic = format!("rootless Podman attempt failed ({reason})");
    let log_error = log::note(root, &diagnostic).await.err();
    let outcome = if log_error.is_some() {
        JobOutcome::Badhost
    } else {
        outcome
    };
    let drain = if retain {
        Some(BuildDrain::RetainRoot(DrainCause::with_error(
            reason, error,
        )))
    } else if let Some(error) = log_error {
        Some(BuildDrain::ClearRoot(DrainCause::with_error(
            "build_log_persistence",
            error,
        )))
    } else if outcome == JobOutcome::Badhost {
        Some(BuildDrain::ClearRoot(DrainCause::with_error(reason, error)))
    } else {
        None
    };
    BuildResult {
        drain,
        ..BuildResult::empty(outcome)
    }
}

fn build(attempt: &Attempt, cancellation: &Cancellation) -> Result<(BuildResult, Option<String>)> {
    let config = &attempt.runtime.config;
    let plan = BuildPlan::with_mode(&attempt.info, super::pesign::Mode::Normal)?;
    let PackageProvider::Podman(podman) = attempt
        .runtime
        .package_provider()
        .context(HostFailure("missing qualified Podman provider"))?
    else {
        return Err(HostFailure("expected qualified Podman provider").into());
    };
    let image = config
        .podman_package_image(plan.package_format())
        .context(HostFailure("missing qualified Podman tooling image"))?;
    let limits = limits(config, &attempt.info, attempt.grant)
        .context(HostFailure("invalid Podman runner limits"))?;
    let profile = TrustedProfile {
        id: PROFILE.to_owned(),
        bootstrap_id: BOOTSTRAP.to_owned(),
        bootstrap_sha256: Sha256::digest(BOOTSTRAP).into(),
        isolation: IsolationClass::Container,
        architecture: config.worker.hostarch.clone(),
    };
    let identity = attempt.identity;
    let run_id = format!(
        "{}.{}.{}",
        identity.job_id, identity.attempt, identity.lease_generation
    );
    let object_budget = attempt
        .input
        .object_pool
        .checked_sub(attempt.inputs.native_staged_bytes)
        .context("staged Podman inputs exceed their byte budget")?;
    let object_budget = object_budget / BLOCK * BLOCK;
    let packed = native_inputs::build(
        &attempt.input.path,
        &plan,
        &attempt.inputs,
        (&run_id, identity, cancellation),
        &profile,
        limits,
        object_budget,
    )?;
    // The packer has closed the writer and reopened this FD read-only.
    // The private input directory protects the host path; the auto-mapped
    // runner needs read permission on the file itself.
    packed
        .objects
        .as_file()
        .set_permissions(Permissions::from_mode(0o444))?;
    // Keep the pathname even if the supervisor unwinds; only verified
    // boundary teardown allows slot cleanup to remove it.
    let (objects, objects_path) = packed
        .objects
        .keep()
        .context(HostFailure("retaining frozen Podman object file"))?;
    let mut log =
        log::open_append(&attempt.root).context(HostFailure("opening Podman build log"))?;
    let mut log_error = None;
    let mut telemetry = None;
    let mut launched = false;
    let mut started = false;
    let run = execute_container(
        RunRequest {
            run_id: &run_id,
            start: packed.start,
            objects: &objects,
            profile: &profile,
            staging: &attempt.root,
            cancellation,
        },
        |launch| {
            let connection = podman
                .launch_package(attempt.slot, image, &objects_path, launch)
                .context(HostFailure("starting qualified rootless Podman boundary"))?;
            launched = true;
            Ok(connection)
        },
        |event| match event {
            Body::Log(entry) if log_error.is_none() => {
                if let Err(error) = log.write_all(&entry.data) {
                    log_error = Some(error);
                    cancellation.stop(StopReason::Canceled);
                }
            }
            Body::Sample(sample) => record_sample(
                telemetry.get_or_insert_with(ResourceTelemetry::default),
                sample,
            ),
            Body::PhaseStarted(event) if event.phase == Phase::Prepare as i32 => {
                started = true;
            }
            _ => {}
        },
    );
    let run = if launched && !started {
        // The trusted runner checks isolation and capacity before entering
        // Prepare, where it first unpacks or executes assignment inputs.
        let run = run.context(HostFailure("rootless Podman runner startup failed"))?;
        if run.report.outcome() == Outcome::Capacity {
            return Err(HostFailure("rootless Podman runner refused isolation or capacity").into());
        }
        run
    } else {
        run?
    };
    if let Some(error) = log_error {
        return Err(error).context(HostFailure("writing Podman build log"));
    }
    let mut result = collect(run, &plan, &profile.architecture, &attempt.root)?;
    result.telemetry = telemetry;
    let recipe = (result.outcome == JobOutcome::Succeeded).then(|| plan.name.to_owned());
    Ok((result, recipe))
}

async fn write_metadata(
    attempt: &Attempt,
    recipe: &str,
    clock: BuildClock,
    result: &mut BuildResult,
) -> Result<()> {
    let worker = &attempt.runtime.config.worker;
    Metadata {
        info: &attempt.info,
        config: attempt
            .info
            .config
            .as_deref()
            .context("missing build configuration")?,
        dependencies: &attempt.inputs.dependencies,
        hostarch: &worker.hostarch,
        workerid: &worker.id,
        jobid: attempt.identity.job_id,
        recipe,
        clock,
    }
    .write(&attempt.root, result, &ObsStatistics::default())
    .await
}

fn limits(
    config: &WorkerConfig,
    info: &BuildInfo,
    grant: Option<ResourceGrant>,
) -> Result<wire::BuildLimits> {
    let settings = config
        .podman()
        .context("missing rootless Podman settings")?;
    let grant = grant.context("rootless Podman requires an admitted resource grant")?;
    let charged = grant.charged.context("missing Podman resource charge")?;
    ensure!(
        charged.disk_bytes == settings.total_bytes()?,
        "Podman grant does not match full slot quota geometry"
    );
    let build = &config.build;
    let max_log_bytes = info
        .logsizelimit
        .filter(|&bytes| bytes != 0)
        .map_or(build.logsizelimit, |bytes| bytes.min(build.logsizelimit));
    let idle = info
        .logidlelimit
        .filter(|&seconds| seconds != 0)
        .map_or(build.logidlelimit, |seconds| {
            Duration::from_secs(seconds).min(build.logidlelimit)
        });
    let (max_output_bytes, max_output_files) =
        output_budget(settings.output.bytes, settings.output.inodes, max_log_bytes)?;
    Ok(wire::BuildLimits {
        budget: Some(wire::build_limits::Budget::Grant(wire::ResourceGrant {
            charged: Some(wire::ResourceVector {
                cpu_millis: charged.cpu_millis,
                memory_bytes: charged.memory_bytes,
                // Only the exclusive writable buildroot is inside the runner.
                disk_bytes: settings.root.bytes,
            }),
            jobs: grant.jobs,
            cpu_limit_millis: grant.cpu_limit_millis,
        })),
        wall_timeout_ms: u64::try_from(build.timeout.as_millis())?.max(1),
        log_idle_timeout_ms: u64::try_from(idle.as_millis())?.max(1),
        max_log_bytes,
        max_output_bytes,
        max_output_files,
        handshake_timeout_ms: 30_000,
        heartbeat_timeout_ms: 15_000,
    })
}

fn output_budget(bytes: u64, inodes: u64, max_log_bytes: u64) -> Result<(u64, u32)> {
    let available = bytes
        .checked_sub(max_log_bytes)
        .and_then(|bytes| bytes.checked_sub(STAGING_RESERVE))
        .context("Podman output quota cannot cover the log and result staging")?;
    // Reserve one block of rounding slack per artifact and four upload
    // entries for the worker-owned log, meta, environment, and statistics.
    let files = inodes
        .saturating_sub(OUTPUT_CONTROL_INODES)
        .min((MAX_RESULT_FILES - 4) as u64)
        .min(available / (2 * BLOCK));
    let content = available - files * BLOCK;
    ensure!(
        files != 0 && content >= GENERATED_MAX_BYTES as u64,
        "Podman output quota cannot hold package results"
    );
    Ok((content, u32::try_from(files)?))
}

fn collect(run: RunResult, plan: &BuildPlan<'_>, arch: &str, output: &Path) -> Result<BuildResult> {
    let report = run.report;
    let outcome = match Outcome::try_from(report.outcome)? {
        Outcome::Success => JobOutcome::Succeeded,
        Outcome::RecipeFailure
        | Outcome::Canceled
        | Outcome::Timeout
        | Outcome::InfrastructureFailure
        | Outcome::Capacity => JobOutcome::Failed,
        Outcome::Unchanged | Outcome::Unspecified => bail!("unverified Podman build outcome"),
    };
    let mut result = BuildResult::empty(outcome);
    if outcome == JobOutcome::Succeeded {
        let manifest = report
            .manifest
            .context("missing verified Podman result manifest")?;
        let artifacts = run
            .artifacts
            .context("missing verified Podman result staging")?;
        verify_artifacts(artifacts.path(), &manifest, plan.format(), arch)?;
        let dir = artifacts.keep();
        for file in manifest.files {
            let path = dir.join(&file.relative_name);
            result.files.insert(file.relative_name, path);
        }
    } else if !report.unmet_dynamic_requirements.is_empty() {
        let requirements = report.unmet_dynamic_requirements;
        let size = requirements.iter().try_fold(0_usize, |total, line| {
            ensure!(
                !line.trim_ascii().is_empty()
                    && line.bytes().all(|byte| (b' '..=b'~').contains(&byte)),
                "invalid Podman dynamic build requirement"
            );
            total
                .checked_add(line.len() + 1)
                .filter(|&size| size <= GENERATED_MAX_BYTES)
                .context("Podman dynamic build requirements exceed their size limit")
        })?;
        let mut bytes = Vec::with_capacity(size);
        for line in requirements {
            bytes.extend_from_slice(line.as_bytes());
            bytes.push(b'\n');
        }
        let digest: [u8; 16] = Md5::digest(&bytes).into();
        if plan.info.genbuildreqs.as_ref().is_none_or(|pin| {
            u128::from_str_radix(pin.as_str(), 16).ok() != Some(u128::from_be_bytes(digest))
        }) {
            let path = output.join(GENERATED);
            File::create_new(&path)?.write_all(&bytes)?;
            result.files.insert(GENERATED.to_owned(), path);
            result.outcome = JobOutcome::Genbuildreqs;
        }
    }
    Ok(result)
}

fn record_sample(telemetry: &mut ResourceTelemetry, sample: &wire::Sample) {
    telemetry.memory_peak_bytes = telemetry.memory_peak_bytes.max(sample.memory_peak_bytes);
    telemetry.working_set_peak_bytes = telemetry
        .working_set_peak_bytes
        .max(sample.memory_working_set_bytes);
    telemetry.disk_peak_bytes = telemetry.disk_peak_bytes.max(sample.root_used_peak_bytes);
    telemetry.sample_count = Some(telemetry.sample_count.unwrap_or_default().saturating_add(1));
}
