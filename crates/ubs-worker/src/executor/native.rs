//! Native KVM is chosen before admission; this executor never publishes a result.

pub(crate) mod boot;

use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    os::unix::fs::DirBuilderExt as _,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use md5::{Digest, Md5};
use tokio::sync::watch;
use ubs_builder::{
    core::TrustedProfile,
    driver::{Cancellation, RunRequest, RunResult},
    kvm::{self, VmBudget},
};
use ubs_model::{types::PackageFormat, xml::BuildInfo};
use ubs_proto::{
    builder::v1::{self as wire, Outcome, Phase, StopReason, envelope::Body},
    worker::v1::{BootFailure, CancelMode, JobOutcome, ResourceGrant, ResourceTelemetry},
};

use super::{
    BuildClock, BuildDrain, BuildPlan, BuildResult, log, native_inputs,
    observations::Observations,
    pesign::{Mode, RECIPE as PESIGN_SPEC, is_passthrough_rpm, repackage_filter},
    result_metadata::{Metadata, ObsStatistics},
};
use crate::{
    Runtime,
    cache::digest_eq,
    config::{NativeKvm, WorkerConfig},
    inputs::{PreparedInputs, PreparedSource},
    resources::MIB,
    slot::DrainCause,
};

const FORMATS: [(wire::RecipeFormat, PackageFormat); 4] = [
    (wire::RecipeFormat::Rpm, PackageFormat::Rpm),
    (wire::RecipeFormat::Debian, PackageFormat::Deb),
    (wire::RecipeFormat::Arch, PackageFormat::Arch),
    (wire::RecipeFormat::Alpine, PackageFormat::Apk),
];
pub(crate) const EXECUTION_DIR: &str = ".execution";
const GENERATED: &str = "_generated_buildreqs";
const GENERATED_MAX_BYTES: usize = 100_000;
const HANDSHAKE_MS: u64 = 30_000;
const HEARTBEAT_MS: u64 = 15_000;
const PROVIDER: &str = "kvm";

#[derive(Debug, thiserror::Error)]
#[error("creating native KVM job cgroup")]
struct CgroupSetup;

pub(super) fn supports_format(arch: &str, format: wire::RecipeFormat) -> bool {
    (arch == "x86_64" && FORMATS.iter().any(|(kind, _)| *kind == format))
        || (arch == "aarch64" && format == wire::RecipeFormat::Rpm)
}

pub(crate) struct Profiles(Vec<(wire::RecipeFormat, TrustedProfile)>);

impl Profiles {
    pub(crate) fn formats(&self) -> impl Iterator<Item = wire::RecipeFormat> + '_ {
        self.0.iter().map(|(format, _)| *format)
    }

    fn get(&self, format: wire::RecipeFormat) -> Option<&TrustedProfile> {
        self.0
            .iter()
            .find_map(|(kind, profile)| (*kind == format).then_some(profile))
    }

    fn for_host(arch: &str, admits: impl Fn(PackageFormat) -> bool) -> Result<Self> {
        let profiles = FORMATS
            .iter()
            .filter(|(format, package)| supports_format(arch, *format) && admits(*package))
            .map(|&(format, _)| {
                let profile = kvm::trusted_profile_for(format)
                    .with_context(|| format!("native KVM profile unavailable for {format:?}"))?;
                ensure!(
                    profile.architecture == arch,
                    "native KVM profile does not match this worker architecture"
                );
                Ok((format, profile))
            })
            .collect::<Result<_>>()?;
        Ok(Self(profiles))
    }
}

pub(crate) fn load(config: &WorkerConfig) -> Result<Option<Profiles>> {
    if config.vm_type() != super::VmType::Kvm || config.package().is_none() {
        return Ok(None);
    }
    ensure!(
        config.worker.hostarch == std::env::consts::ARCH,
        "native KVM profile does not match this worker architecture"
    );
    let profiles = Profiles::for_host(&config.worker.hostarch, |format| {
        config.admits_package(format)
    })?;
    ensure!(
        profiles.formats().next().is_some(),
        "no admitted Package format supports this KVM host"
    );
    kvm::check_host()?;
    Ok(Some(profiles))
}

pub(crate) fn input_stage_cap(config: &NativeKvm) -> u64 {
    u64::from(config.input) * MIB
}

pub(crate) fn memory_overhead(config: &WorkerConfig, native: &NativeKvm) -> u64 {
    host_memory_overhead(config, native) + u64::from(native.guest_reserved) * MIB
}

fn host_memory_overhead(config: &WorkerConfig, native: &NativeKvm) -> u64 {
    u64::from(config.vm().overhead) * MIB + boot::memory_reservation(input_stage_cap(native))
}

pub(crate) struct Attempt {
    pub(crate) runtime: Arc<Runtime>,
    pub(crate) root: PathBuf,
    pub(crate) info: BuildInfo,
    pub(crate) mode: Mode,
    pub(crate) inputs: PreparedInputs,
    pub(crate) identity: wire::ServerIdentity,
    pub(crate) grant: ResourceGrant,
    pub(crate) slot: u32,
}

pub(crate) async fn execute(
    attempt: Attempt,
    clock: BuildClock,
    mut stop: watch::Receiver<CancelMode>,
) -> BuildResult {
    let cancellation = Arc::new(Cancellation::default());
    if let Some(reason) = stop_reason(*stop.borrow_and_update()) {
        cancellation.stop(reason);
    }
    let signal = Arc::clone(&cancellation);
    let runtime = Arc::clone(&attempt.runtime);
    let root = attempt.root.clone();
    let slot = attempt.slot;
    let identity = attempt.identity;
    let mut task = tokio::task::spawn_blocking(move || {
        let mut observed = Observed::default();
        let result = build(&attempt, &signal, &mut observed);
        (attempt, result, observed)
    });
    let joined = loop {
        tokio::select! {
            biased;
            changed = stop.changed() => {
                let mode = *stop.borrow_and_update();
                if let Some(reason) = stop_reason(mode) {
                    cancellation.stop(reason);
                    break task.await;
                }
                if changed.is_err() {
                    cancellation.stop(StopReason::LeaseExpired);
                    break task.await;
                }
            }
            result = &mut task => break result,
        }
    };
    let mut result = match joined {
        Ok((mut attempt, build, observed)) => {
            let resource_failure = observed.resource_failure();
            let telemetry = observed.guest.into_telemetry();
            let mut result = match build {
                Ok((report, format)) => {
                    if let Some(settlement) =
                        rejected_report(&report, resource_failure, observed.guest_started)
                    {
                        let outcome = Outcome::try_from(report.report.outcome);
                        failure(
                            &root,
                            identity,
                            Some(&attempt.info),
                            anyhow::anyhow!("native KVM report: {outcome:?}"),
                            settlement,
                        )
                        .await
                    } else {
                        match collect_logged(
                            &mut attempt,
                            report,
                            clock,
                            telemetry.as_ref(),
                            format,
                        )
                        .await
                        {
                            Ok(result) => result,
                            Err(error) => {
                                let settlement = boot::classify(&error);
                                failure(&root, identity, Some(&attempt.info), error, settlement)
                                    .await
                            }
                        }
                    }
                }
                Err(error) => {
                    let mut settlement = boot::classify(&error);
                    if observed.log_failed {
                        settlement.outcome = JobOutcome::Badhost;
                        settlement.stage = None;
                        settlement.authority = Some("host");
                    } else if let Some(resource_failure) = resource_failure {
                        settlement.outcome = JobOutcome::Failed;
                        settlement.stage = None;
                        settlement.authority = resource_failure.authority;
                    }
                    failure(&root, identity, Some(&attempt.info), error, settlement).await
                }
            };
            result.telemetry = telemetry;
            result
        }
        Err(error) => {
            failure(
                &root,
                identity,
                None,
                error.into(),
                boot::Settlement {
                    retain_reason: Some("worker_task"),
                    ..boot::Settlement::plain(JobOutcome::Badhost)
                },
            )
            .await
        }
    };
    if let Some(groups) = &runtime.cgroups
        && let Err(error) = groups.cleanup(slot, runtime.config.build.kill_grace).await
    {
        result.drain = Some(BuildDrain::RetainRoot(DrainCause::with_error(
            "cgroup_cleanup",
            error,
        )));
    }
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

async fn failure(
    root: &Path,
    identity: wire::ServerIdentity,
    info: Option<&BuildInfo>,
    error: anyhow::Error,
    settlement: boot::Settlement,
) -> BuildResult {
    let stage = settlement.stage;
    let boot_phase = boot::phase(&error);
    let diagnostic = format!("native KVM {stage:?}: {error:#}");
    let end = diagnostic.floor_char_boundary(8192);
    tracing::warn!(
        job_id = identity.job_id,
        attempt = identity.attempt,
        lease_generation = identity.lease_generation,
        target_project = info.and_then(|info| info.project.as_ref()).map(|project| project.as_str()),
        target_repository = info.and_then(|info| info.repository.as_ref()).map(|repository| repository.as_str()),
        target_arch = info.and_then(|info| info.arch.as_ref()).map(|arch| arch.as_str()),
        ?boot_phase,
        ?stage,
        authority = settlement.authority,
        outcome = ?settlement.outcome,
        drain = settlement.retain_reason.is_some(),
        "native KVM attempt failed"
    );
    if let Err(log_error) = log::note(root, &diagnostic[..end]).await {
        tracing::warn!(%log_error, "could not write native KVM diagnostic");
    }
    let drain = match settlement.retain_reason {
        Some(reason) => Some(BuildDrain::RetainRoot(DrainCause::with_error(
            reason, error,
        ))),
        None if settlement.outcome == JobOutcome::Badhost => {
            let reason = if error.is::<CgroupSetup>() {
                "cgroup_setup"
            } else {
                "native_badhost"
            };
            Some(BuildDrain::ClearRoot(DrainCause::with_error(reason, error)))
        }
        None => None,
    };
    BuildResult {
        drain,
        boot_failure: stage,
        ..BuildResult::empty(settlement.outcome)
    }
}

fn rejected_report(
    run: &RunResult,
    resource_failure: Option<boot::Settlement>,
    guest_started: bool,
) -> Option<boot::Settlement> {
    let outcome = Outcome::try_from(run.report.outcome).ok()?;
    match outcome {
        // A guest report alone is not independent evidence of a host fault
        // or sizing error. Streamed job-cgroup samples are distinct from it.
        Outcome::InfrastructureFailure => {
            resource_failure.or(Some(boot::Settlement::project(BootFailure::Session)))
        }
        Outcome::Capacity | Outcome::Timeout if !guest_started => {
            resource_failure.or(Some(boot::Settlement::project(BootFailure::Session)))
        }
        _ => None,
    }
}

fn build(
    attempt: &Attempt,
    cancellation: &Cancellation,
    observed: &mut Observed,
) -> Result<(RunResult, wire::RecipeFormat)> {
    let runtime = &attempt.runtime;
    let config = &runtime.config;
    let native = config
        .native_kvm()
        .context("missing native KVM configuration")?;
    let plan = BuildPlan::with_mode(&attempt.info, attempt.mode)?;
    let profile = runtime
        .native_kvm
        .as_ref()
        .and_then(|profiles| profiles.get(plan.format()))
        .context("missing trusted native KVM profile for the recipe format")?;
    let run_id = format!(
        "{}.{}.{}",
        attempt.identity.job_id, attempt.identity.attempt, attempt.identity.lease_generation
    );
    let (limits, vm) = limits(config, native, &attempt.info, attempt.grant)?;
    let execution = attempt.root.join(EXECUTION_DIR);
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&execution)
        .context("creating private native execution directory")?;
    let input_bytes = input_stage_cap(native);
    let staged = attempt.inputs.native_staged_bytes;
    let object_budget = boot::object_budget(input_bytes, staged)?;
    let packed = native_inputs::build(
        &attempt.root,
        &plan,
        &attempt.inputs,
        (&run_id, attempt.identity, cancellation),
        profile,
        limits,
        object_budget,
    )?;
    let remaining = boot::input_remaining(
        input_bytes,
        staged,
        packed.objects.as_file().metadata()?.len(),
    )
    .context("native object disk exceeds the admitted input budget")?;
    // vm.memory_bytes already includes the guest-side boot reservation.
    let host_memory = vm
        .memory_bytes
        .checked_add(host_memory_overhead(config, native))
        .context("native cgroup limit exceeds admitted memory")?;
    let format = plan.format();
    let mut log = log::ProviderLog::start(&attempt.root, format, PROVIDER).inspect_err(|_| {
        observed.log_failed = true;
    })?;
    let result = (|| {
        let group = runtime
            .cgroups
            .as_ref()
            .context(CgroupSetup)?
            .create(
                attempt.slot,
                Some(attempt.grant.cpu_limit_millis),
                Some(host_memory),
            )
            .context(CgroupSetup)?;
        let request = RunRequest {
            run_id: &run_id,
            start: packed.start,
            objects: packed.objects.as_file(),
            profile,
            staging: &attempt.root,
            cancellation,
        };
        let qemu_oom_before = Cell::new(None);
        let group_path = Some(group.path());
        let result = kvm::execute_selected_in_cgroup(
            profile,
            vm,
            &execution,
            group_path,
            request,
            |objects, spec| {
                let selected = boot::select(spec, objects, remaining, cancellation, group_path)?;
                boot::record(&run_id, spec, &selected);
                super::record_package_budget(&run_id, spec.budget());
                qemu_oom_before.set(group.oom_kills());
                Ok(selected)
            },
            |body| {
                observed.record_event(body);
                log.record(body, cancellation);
            },
        );
        // Host accounting is kept separate from the guest measurements.
        if let Some(peak) = read_counter(&group.path().join("memory.peak")) {
            metrics::gauge!("ubs_worker_native_qemu_memory_peak_bytes").set(peak as f64);
        }
        observed.host_oom = qemu_oom_before
            .get()
            .zip(group.oom_kills())
            .and_then(|(before, after)| after.checked_sub(before))
            .is_some_and(|count| count > 0);
        result
    })();
    let log_result = log.finish();
    observed.log_failed = log_result.is_err();
    let result = result?;
    log_result.context("writing native KVM log")?;
    Ok((result, format))
}

fn read_counter(path: &Path) -> Option<u64> {
    std::fs::read_to_string(path)
        .ok()?
        .trim_ascii()
        .parse()
        .ok()
}

pub(crate) fn fs_allowance(native: &NativeKvm, max_log: u64) -> Option<u64> {
    let reservation = u64::from(native.filesystem) * MIB;
    let metadata = u64::from(native.max_output_files) * 4096 + 2 * MIB;
    reservation
        .checked_sub(max_log)?
        .checked_sub(metadata)
        .filter(|&bytes| bytes >= MIB)
}

/// Derive the guest and VM limits from the admitted resources.
fn limits(
    config: &WorkerConfig,
    native: &NativeKvm,
    info: &BuildInfo,
    grant: ResourceGrant,
) -> Result<(wire::BuildLimits, VmBudget)> {
    use wire::build_limits::Budget;
    let build = &config.build;
    let charged = grant
        .charged
        .context("missing native KVM grant resources")?;
    let max_log_bytes = info
        .logsizelimit
        .filter(|&size| size != 0)
        .map_or(build.logsizelimit, |size| size.min(build.logsizelimit));
    let idle = info
        .logidlelimit
        .filter(|&seconds| seconds != 0)
        .map_or(build.logidlelimit, |seconds| {
            Duration::from_secs(seconds).min(build.logidlelimit)
        });
    let root_bytes = charged
        .disk_bytes
        .checked_add(
            fs_allowance(native, max_log_bytes).context("missing native filesystem allowance")?,
        )
        .context("native root image exceeds disk accounting")?;
    let memory_bytes = charged
        .memory_bytes
        .checked_add(u64::from(native.guest_reserved) * MIB)
        .context("native guest memory exceeds accounting")?;
    let limits = wire::BuildLimits {
        budget: Some(Budget::Grant(wire::ResourceGrant {
            charged: Some(wire::ResourceVector {
                cpu_millis: charged.cpu_millis,
                memory_bytes: charged.memory_bytes,
                disk_bytes: charged.disk_bytes,
            }),
            jobs: grant.jobs,
            cpu_limit_millis: grant.cpu_limit_millis,
        })),
        wall_timeout_ms: u64::try_from(build.timeout.as_millis())?.max(1),
        log_idle_timeout_ms: u64::try_from(idle.as_millis())?.max(1),
        max_log_bytes,
        max_output_bytes: u64::from(native.output) * MIB,
        max_output_files: native.max_output_files,
        handshake_timeout_ms: HANDSHAKE_MS,
        heartbeat_timeout_ms: HEARTBEAT_MS,
    };
    Ok((
        limits,
        VmBudget {
            memory_bytes,
            root_bytes,
            jobs: grant.jobs,
        },
    ))
}

async fn collect_logged(
    attempt: &mut Attempt,
    run: RunResult,
    clock: BuildClock,
    telemetry: Option<&ResourceTelemetry>,
    format: wire::RecipeFormat,
) -> Result<BuildResult> {
    let span = if run.report.outcome() == Outcome::Success
        || !run.report.unmet_dynamic_requirements.is_empty()
    {
        let (span, line) = log::artifacts(format, PROVIDER);
        if let Err(error) = log::append_log(&attempt.root, line.as_bytes()).await {
            tracing::warn!(%error, "could not write artifact collection start marker");
            None
        } else {
            Some(span)
        }
    } else {
        None
    };
    let result = collect(attempt, run, clock, telemetry).await;
    if let Some(span) = span {
        let line = span.finish(result.is_ok(), None, None);
        if let Err(error) = log::append_log(&attempt.root, line.as_bytes()).await {
            tracing::warn!(%error, "could not write artifact collection end marker");
        }
    }
    result
}

async fn collect(
    attempt: &mut Attempt,
    run: RunResult,
    clock: BuildClock,
    telemetry: Option<&ResourceTelemetry>,
) -> Result<BuildResult> {
    let report = run.report;
    ensure!(
        !attempt.mode.is_followup() || report.unmet_dynamic_requirements.is_empty(),
        "native pesign followup cannot retry dynamic build requirements"
    );
    let outcome = match Outcome::try_from(report.outcome)? {
        Outcome::Success => JobOutcome::Succeeded,
        Outcome::RecipeFailure
        | Outcome::Canceled
        | Outcome::Timeout
        | Outcome::InfrastructureFailure
        | Outcome::Capacity => JobOutcome::Failed,
        // A guest declaration isn't an OBS same-result comparison.
        Outcome::Unchanged | Outcome::Unspecified => anyhow::bail!("unverified native outcome"),
    };
    let mut result = BuildResult::empty(outcome);
    if outcome == JobOutcome::Succeeded {
        let plan = BuildPlan::with_mode(&attempt.info, attempt.mode)?;
        let format = plan.format();
        let arch = attempt.runtime.config.worker.hostarch.clone();
        let manifest = report
            .manifest
            .context("missing verified result manifest")?;
        let dir = run.artifacts.context("missing verified result staging")?;
        let expected = attempt.inputs.pesign_rpms.take();
        let sources = expected
            .as_ref()
            .map(|_| std::mem::take(&mut attempt.inputs.sources));
        let followup = attempt.mode.is_followup();
        let handoff = attempt.inputs.recipe.needs_project_certificate;
        let (dir, manifest) = tokio::task::spawn_blocking(move || {
            if followup || handoff {
                ubs_builder::runtime::verify_pesign_artifacts(
                    dir.path(),
                    &manifest,
                    &arch,
                    followup,
                )?;
            } else {
                ubs_builder::runtime::verify_artifacts(dir.path(), &manifest, format, &arch)?;
            }
            if followup {
                verify_followup_rpms(
                    &manifest,
                    &expected.context("missing verified pesign input RPM list")?,
                    &sources.context("missing verified pesign sources")?,
                )?;
            }
            Ok::<_, anyhow::Error>((dir.keep(), manifest))
        })
        .await??;
        for file in manifest.files {
            result
                .files
                .insert(file.relative_name.clone(), dir.join(file.relative_name));
        }
        metadata(
            &plan,
            &attempt.inputs,
            (
                &attempt.runtime.config.worker.hostarch,
                &attempt.runtime.config.worker.id,
            ),
            attempt.identity.job_id,
            clock,
        )?
        .write(
            &attempt.root,
            &mut result,
            &ObsStatistics::from_sample(telemetry),
        )
        .await?;
    } else if outcome == JobOutcome::Failed && !report.unmet_dynamic_requirements.is_empty() {
        let bytes = generated(&report.unmet_dynamic_requirements)?;
        let digest: [u8; 16] = Md5::digest(&bytes).into();
        if attempt.info.genbuildreqs.as_ref().is_none_or(|pin| {
            u128::from_str_radix(pin.as_str(), 16).ok() != Some(u128::from_be_bytes(digest))
        }) {
            let path = attempt.root.join(GENERATED);
            let mut file = tokio::fs::File::create_new(&path).await?;
            tokio::io::AsyncWriteExt::write_all(&mut file, &bytes).await?;
            result.files.insert(GENERATED.to_owned(), path);
            result.outcome = JobOutcome::Genbuildreqs;
        }
    }
    Ok(result)
}

fn verify_followup_rpms(
    manifest: &wire::Manifest,
    expected: &BTreeSet<String>,
    sources: &[PreparedSource],
) -> Result<()> {
    // The builder verifier has already rejected duplicate names and checked
    // RPM identities. The receiver validated the manifest SHA-256 over the bytes.
    ensure!(
        manifest.files.len() == expected.len()
            && manifest
                .files
                .iter()
                .all(|file| expected.contains(&file.relative_name)),
        "native pesign output RPM list differs from the verified handoff"
    );
    let recipe = sources
        .iter()
        .find(|source| source.name == PESIGN_SPEC)
        .context("missing verified PESIGN recipe")?;
    let filter = repackage_filter(recipe)?;
    let originals: BTreeMap<_, _> = sources
        .iter()
        .filter(|source| expected.contains(&source.name))
        .map(|source| (source.name.as_str(), source.sha256.as_str()))
        .collect();
    let mut rebuilt = false;
    for entry in &manifest.files {
        let name = entry.relative_name.as_str();
        let pin = originals
            .get(name)
            .context("missing verified PESIGN RPM digest")?;
        let passthrough = is_passthrough_rpm(name, &filter);
        ensure!(
            digest_eq(&entry.sha256, pin) == passthrough,
            "PESIGN passthrough changed or rebuilt RPM was not changed: {name}"
        );
        rebuilt |= !passthrough;
    }
    ensure!(rebuilt, "missing rebuilt PESIGN binary RPMs");
    Ok(())
}

fn metadata<'a>(
    plan: &BuildPlan<'a>,
    inputs: &'a PreparedInputs,
    (hostarch, workerid): (&'a str, &'a str),
    jobid: u64,
    clock: BuildClock,
) -> Result<Metadata<'a>> {
    Ok(Metadata {
        info: plan.info,
        config: plan
            .info
            .config
            .as_deref()
            .context("missing build configuration")?,
        dependencies: &inputs.dependencies,
        hostarch,
        workerid,
        jobid,
        recipe: plan.name,
        clock,
    })
}

fn generated(requirements: &[String]) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    for value in requirements {
        ensure!(
            !value.trim_ascii().is_empty()
                && value.bytes().all(|byte| (b' '..=b'~').contains(&byte))
                && bytes
                    .len()
                    .checked_add(value.len())
                    .is_some_and(|size| size < GENERATED_MAX_BYTES),
            "invalid native dynamic build requirements"
        );
        bytes.extend_from_slice(value.as_bytes());
        bytes.push(b'\n');
    }
    Ok(bytes)
}

#[derive(Default)]
struct Observed {
    log_failed: bool,
    host_oom: bool,
    guest: Observations,
    guest_started: bool,
}

impl Observed {
    fn record_event(&mut self, body: &Body) {
        match body {
            Body::PhaseStarted(event) if event.phase() == Phase::Prepare => {
                self.guest_started = true;
            }
            Body::Sample(sample) => {
                self.guest.record(sample);
            }
            _ => {}
        }
    }

    fn resource_failure(&self) -> Option<boot::Settlement> {
        let authority = if self.guest.oom_kill_observed() {
            "guest"
        } else if self.host_oom {
            "host"
        } else {
            return None;
        };
        Some(boot::Settlement::plain(JobOutcome::Failed).attributed_to(authority))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    fn native_formats_only_cover_loaded_host_profiles() -> Result<()> {
        let profiles = Profiles::for_host(std::env::consts::ARCH, |_| true)?;
        let mut expected = vec![wire::RecipeFormat::Rpm];
        if cfg!(target_arch = "x86_64") {
            expected.extend([
                wire::RecipeFormat::Debian,
                wire::RecipeFormat::Arch,
                wire::RecipeFormat::Alpine,
            ]);
        }
        assert_eq!(profiles.formats().collect::<Vec<_>>(), expected);
        Ok(())
    }

    #[test]
    fn package_admission_filters_native_offer_and_recipe_lookup() -> Result<()> {
        let profiles = Profiles::for_host(std::env::consts::ARCH, |format| {
            format == PackageFormat::Rpm
        })?;
        assert_eq!(
            profiles.formats().collect::<Vec<_>>(),
            [wire::RecipeFormat::Rpm]
        );
        assert!(profiles.get(wire::RecipeFormat::Debian).is_none());
        Ok(())
    }

    #[test]
    fn followup_rejects_wrong_inventory_or_rpm_digests() -> Result<()> {
        use sha2::Sha256;

        const MAIN: &str = "demo-1+git-1.x86_64.rpm";
        const SRC: &str = "demo-1+git-1.src.rpm";
        const EXEMPT: &str = "demo-11git-1.x86_64.rpm";
        let expected = BTreeSet::from([MAIN.into(), SRC.into(), EXEMPT.into()]);
        let root = tempfile::tempdir()?;
        let source = |name: &str, bytes: &[u8]| PreparedSource {
            name: name.into(),
            path: root.path().join(name),
            size: bytes.len() as u64,
            md5: String::new(),
            sha256: hex::encode(Sha256::digest(bytes)),
        };
        let recipe = b"rpms_filter=demo-1+git-1.x86_64.rpm\n";
        let sources = [
            source(PESIGN_SPEC, recipe),
            source(MAIN, b"original"),
            source(SRC, b"source"),
            source(EXEMPT, b"exempt"),
        ];
        std::fs::write(&sources[0].path, recipe)?;
        let manifest = |entries: &[(&str, &[u8])]| wire::Manifest {
            files: entries
                .iter()
                .map(|(name, bytes)| wire::FileEntry {
                    relative_name: (*name).to_owned(),
                    sha256: Sha256::digest(bytes).to_vec(),
                    ..Default::default()
                })
                .collect(),
        };
        let valid: [(&str, &[u8]); 3] = [(MAIN, b"signed"), (SRC, b"source"), (EXEMPT, b"exempt")];
        verify_followup_rpms(&manifest(&valid), &expected, &sources)?;
        assert!(verify_followup_rpms(&manifest(&valid[..2]), &expected, &sources).is_err());
        let mut extra = valid.to_vec();
        extra.push(("extra-1-1.noarch.rpm", b"extra"));
        assert!(verify_followup_rpms(&manifest(&extra), &expected, &sources).is_err());
        for (index, bytes) in [
            (0, b"original".as_slice()),
            (1, b"altered"),
            (2, b"altered"),
        ] {
            let mut invalid = valid;
            invalid[index].1 = bytes;
            let error = verify_followup_rpms(&manifest(&invalid), &expected, &sources)
                .expect_err("original binary or modified passthrough RPM");
            assert!(error.to_string().contains(invalid[index].0), "{error:#}");
        }
        Ok(())
    }

    #[test]
    fn native_generated_requirements_are_a_bounded_list_of_expressions() -> Result<()> {
        assert_eq!(
            generated(&["pkgconfig(foo) >= 1".into(), "bar".into()])?,
            b"pkgconfig(foo) >= 1\nbar\n"
        );
        assert!(generated(&["a\nb".into()]).is_err());
        assert!(generated(&[" ".into()]).is_err());
        assert_eq!(
            generated(&["x".repeat(GENERATED_MAX_BYTES - 1)])?.len(),
            GENERATED_MAX_BYTES
        );
        assert!(generated(&["x".repeat(GENERATED_MAX_BYTES)]).is_err());
        Ok(())
    }

    #[test]
    fn report_claims_do_not_substitute_for_streamed_job_measurements() {
        let run = RunResult {
            report: wire::BuildReport {
                outcome: Outcome::Capacity.into(),
                observations: vec![wire::Sample {
                    oom_kills: Some(5),
                    ..Default::default()
                }],
                ..Default::default()
            },
            artifacts: None,
        };
        let mut observed = Observed::default();
        observed.record_event(&Body::Log(wire::Log {
            data: b"Out of memory: Killed process; No space left on device".to_vec(),
            ..Default::default()
        }));
        let rejected =
            rejected_report(&run, observed.resource_failure(), false).expect("session failure");
        assert_eq!(rejected.outcome, JobOutcome::Failed);
        assert_eq!(rejected.stage, Some(BootFailure::Session));
        assert!(observed.guest.into_telemetry().is_none());
    }

    #[test]
    fn only_guest_job_kill_deltas_are_reported_even_when_host_disagrees() {
        for (host_oom, guest_kills, authority, expected) in [
            (true, Some(0), Some("host"), None),
            (true, None, Some("host"), None),
            (false, None, None, None),
            (false, Some(2), Some("guest"), Some(2)),
            (true, Some(2), Some("guest"), Some(2)),
        ] {
            let mut observed = Observed {
                host_oom,
                ..Observed::default()
            };
            observed.record_event(&Body::Sample(wire::Sample {
                oom_kills: guest_kills,
                oom_events: Some(5),
                memory_peak_bytes: Some(128),
                root_used_peak_bytes: Some(256),
                ..Default::default()
            }));
            assert_eq!(
                observed.resource_failure().and_then(|s| s.authority),
                authority
            );
            let sample = observed.guest.into_telemetry().expect("guest sample");
            assert_eq!(sample.oom_kills, expected);
            assert_eq!(sample.memory_peak_bytes, Some(128));
            assert_eq!(sample.disk_peak_bytes, Some(256));
        }
    }

    #[test]
    fn capacity_failure_after_prepare_is_a_workload_failure_not_a_boot_failure() {
        let run = RunResult {
            report: wire::BuildReport {
                outcome: Outcome::Capacity.into(),
                ..Default::default()
            },
            artifacts: None,
        };
        assert!(rejected_report(&run, None, true).is_none());
    }
}
