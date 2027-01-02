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
use ubs_model::xml::BuildInfo;
use ubs_proto::{
    builder::v1::{
        self as wire, IsolationClass, Outcome, Phase, ServerIdentity, StopReason, envelope::Body,
    },
    worker::v1::{CancelMode, JobOutcome, ResourceGrant},
};
use ubs_storage_client::{v1::MAX_RESULT_FILES, worker::DataPlaneError};

use super::{
    BuildClock, BuildDrain, BuildPlan, BuildResult, VmType, args, log, native_inputs,
    observations::Observations,
    result_metadata::{Metadata, ObsStatistics},
};
use crate::{
    Runtime,
    config::WorkerConfig,
    inputs::{self, PreparedInputs},
    provider::PackageProvider,
    resources::{MIB, disk},
    slot::DrainCause,
};

const BLOCK: u64 = 4096;
const STAGING_RESERVE: u64 = 2 * MIB;
const PROFILE: &str = "ubs-rootless-podman";
const BOOTSTRAP: &str = "ubs-rootless-podman-bootstrap-v1";
const GENERATED: &str = "_generated_buildreqs";
const GENERATED_MAX_BYTES: usize = 100_000;
const PROVIDER: &str = "podman";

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
    ensure!(
        config.admits_package(format) && config.podman_package_image(format).is_some(),
        "recipe format has no admitted rootless Podman tooling image"
    );
    Ok(plan)
}

pub(crate) fn validate_disk_budget(slot_bytes: u64, max_log_bytes: u64) -> Result<()> {
    input_pool(slot_bytes)?;
    output_budget(slot_bytes, max_log_bytes)?;
    Ok(())
}

// Staged inputs, the frozen object file, results and the writable root can
// coexist. These are software limits, not limits on filesystem writes.
fn staging_share(slot_bytes: u64) -> u64 {
    slot_bytes / 4
}

fn input_pool(slot_bytes: u64) -> Result<u64> {
    staging_share(slot_bytes)
        .checked_sub(STAGING_RESERVE)
        .filter(|&bytes| bytes >= 2 * BLOCK)
        .context("Podman disk budget cannot hold staged inputs and frozen objects")
}

#[derive(Clone)]
pub(crate) struct SlotInput {
    pub(crate) path: PathBuf,
    pub(crate) stage_cap: u64,
    object_pool: u64,
}

impl SlotInput {
    pub(crate) fn new(workspace: &Path, slot_bytes: u64) -> Result<Self> {
        let object_pool = input_pool(slot_bytes)?;
        Ok(Self {
            path: workspace.join("input/job"),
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
    pub(crate) grant: ResourceGrant,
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
        let mut samples = Observations::default();
        let result = build(&attempt, &signal, &mut samples);
        (attempt, result, samples.into_telemetry())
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
        Ok((_, Err(error), telemetry)) => {
            let retain = error.is::<ReapError>();
            let (reason, outcome) = if retain {
                ("podman_reap", JobOutcome::Badhost)
            } else if error.is::<HostFailure>() {
                ("podman_host", JobOutcome::Badhost)
            } else if let Some(error) = error.downcast_ref::<io::Error>() {
                if disk::exhausted(error) {
                    ("podman_disk_full", JobOutcome::Failed)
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
            let mut result = fail(&root, identity, reason, error, outcome, retain).await;
            result.telemetry = telemetry;
            result
        }
        Ok((attempt, Ok((mut result, recipe)), telemetry)) => {
            result.telemetry = telemetry;
            if let Some(recipe) = recipe
                && *stop.borrow() == CancelMode::Unspecified
                && stop.has_changed().is_ok()
                && let Err(error) = write_metadata(&attempt, &recipe, clock, &mut result).await
            {
                let mut failed = fail(
                    &root,
                    identity,
                    "podman_metadata",
                    error,
                    JobOutcome::Badhost,
                    false,
                )
                .await;
                failed.telemetry = result.telemetry;
                failed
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

fn build(
    attempt: &Attempt,
    cancellation: &Cancellation,
    samples: &mut Observations,
) -> Result<(BuildResult, Option<String>)> {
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
    let slot_bytes = attempt
        .runtime
        .resources
        .podman_slot_disk()
        .context(HostFailure("missing Podman fixed disk class"))?;
    let limits = limits(config, &attempt.info, attempt.grant, slot_bytes)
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
    let mut log = log::ProviderLog::start(&attempt.root, plan.format(), PROVIDER)
        .context(HostFailure("starting Podman build log"))?;
    let mut startup_diagnosis = None;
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
            super::record_package_budget(launch.run_id, launch.budget);
            let (connection, diagnosis) = podman
                .launch_package(attempt.slot, image, &objects_path, launch)
                .context(HostFailure("starting qualified rootless Podman boundary"))?;
            startup_diagnosis = Some(diagnosis);
            Ok(connection)
        },
        |event| {
            log.record(event, cancellation);
            match event {
                Body::Sample(sample) => {
                    samples.record(sample);
                }
                Body::PhaseStarted(event) if event.phase() == Phase::Prepare => {
                    started = true;
                }
                _ => {}
            }
        },
    );
    let log_result = log.finish();
    let run = if let Some(diagnosis) = startup_diagnosis.filter(|_| !started) {
        // The trusted runner checks isolation and capacity before entering
        // Prepare, where it first unpacks or executes assignment inputs.
        let run = run.context(HostFailure("rootless Podman runner startup failed"))?;
        let outcome = run.report.outcome();
        if let Some(error) = startup_capacity_error(outcome, diagnosis.get().map(String::as_str)) {
            tracing::warn!(
                ?outcome,
                error = %format_args!("{error:#}"),
                "rootless Podman runner refused isolation or capacity"
            );
            return Err(error);
        }
        run
    } else {
        run?
    };
    let mut log = log_result.context(HostFailure("writing Podman build log"))?;
    let span = if run.report.outcome() == Outcome::Success
        || !run.report.unmet_dynamic_requirements.is_empty()
    {
        let (span, line) = log::artifacts(plan.format(), PROVIDER);
        if let Err(error) = log.write_all(line.as_bytes()) {
            tracing::warn!(%error, "could not write artifact collection start marker");
            None
        } else {
            Some(span)
        }
    } else {
        None
    };
    let result = collect(run, &plan, &profile.architecture, &attempt.root);
    if let Some(span) = span
        && let Err(error) = log.write_all(span.finish(result.is_ok(), None, None).as_bytes())
    {
        tracing::warn!(%error, "could not write artifact collection end marker");
    }
    let result = result?;
    let recipe = (result.outcome == JobOutcome::Succeeded).then(|| plan.name.to_owned());
    Ok((result, recipe))
}

fn startup_capacity_error(outcome: Outcome, diagnosis: Option<&str>) -> Option<anyhow::Error> {
    if outcome != Outcome::Capacity {
        return None;
    }
    let error = anyhow::Error::new(HostFailure(
        "rootless Podman runner refused isolation or capacity",
    ));
    Some(match diagnosis {
        Some(reason) => error.context(reason.to_owned()),
        None => error,
    })
}

async fn write_metadata(
    attempt: &Attempt,
    recipe: &str,
    clock: BuildClock,
    result: &mut BuildResult,
) -> Result<()> {
    let worker = &attempt.runtime.config.worker;
    let statistics = ObsStatistics::from_sample(result.telemetry.as_ref());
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
    .write(&attempt.root, result, &statistics)
    .await
}

fn limits(
    config: &WorkerConfig,
    info: &BuildInfo,
    grant: ResourceGrant,
    slot_bytes: u64,
) -> Result<wire::BuildLimits> {
    let charged = grant.charged.context("missing Podman resource charge")?;
    ensure!(
        charged.disk_bytes == slot_bytes,
        "Podman grant does not match the fixed disk class"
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
    let (max_output_bytes, max_output_files) = output_budget(slot_bytes, max_log_bytes)?;
    Ok(wire::BuildLimits {
        budget: Some(wire::build_limits::Budget::Grant(wire::ResourceGrant {
            charged: Some(wire::ResourceVector {
                cpu_millis: charged.cpu_millis,
                memory_bytes: charged.memory_bytes,
                disk_bytes: slot_bytes - 2 * staging_share(slot_bytes),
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

fn output_budget(slot_bytes: u64, max_log_bytes: u64) -> Result<(u64, u32)> {
    let available = staging_share(slot_bytes)
        .checked_sub(max_log_bytes)
        .and_then(|bytes| bytes.checked_sub(STAGING_RESERVE))
        .context("Podman disk budget cannot cover the log and result staging")?;
    // Reserve one block of rounding slack per artifact and four upload
    // entries for the worker-owned log, meta, environment, and statistics.
    let files = ((MAX_RESULT_FILES - 4) as u64).min(available / (2 * BLOCK));
    let content = available - files * BLOCK;
    ensure!(
        files != 0 && content >= GENERATED_MAX_BYTES as u64,
        "Podman disk budget cannot hold package results"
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn podman_capacity_error_keeps_host_failure_and_reports_the_runner_reason() -> Result<()> {
        let reason = "open /sys/fs/cgroup/cpu.max: No such file or directory";
        let error = startup_capacity_error(Outcome::Capacity, Some(reason))
            .context("capacity should be classified as a host failure")?;
        assert!(error.is::<HostFailure>());
        assert!(format!("{error:#}").contains(reason));

        let error = startup_capacity_error(Outcome::Capacity, None)
            .context("capacity should be classified even without stderr")?;
        assert!(error.is::<HostFailure>());
        assert_eq!(
            error.to_string(),
            "rootless Podman runner refused isolation or capacity"
        );
        assert!(startup_capacity_error(Outcome::Canceled, Some(reason)).is_none());
        Ok(())
    }
}
