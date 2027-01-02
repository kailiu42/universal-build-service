//! One durable controller execution per assigned attempt.

use std::{
    collections::HashSet,
    io,
    path::Path,
    str,
    time::{Duration, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use prost::Message as _;
use serde_json::{Value, json};
use tokio::{
    fs,
    io::AsyncWriteExt as _,
    sync::{mpsc, watch},
    time::{self, Instant},
};
use ubs_builder::{
    core::recipe_format,
    log_phase::{Label, Phase, format_name},
};
use ubs_kube::PodLogs;
use ubs_proto::{
    capability::CapabilityToken,
    dataplane::validate_result_name,
    worker::v1::{
        BeginUploadRequest, BeginUploadResponse, CancelMode, JobOutcome, ResolveInputsRequest,
        ResolveInputsResponse, ResourceTelemetry, ResultFile,
    },
};
use ubs_storage_client::v1::MAX_RESULT_FILES;

use crate::{
    pod,
    slot::{DrainCause, Event, Failure, Job},
};

use super::{
    Controller, JobSpec, Observation, Outcome, POLL, PhaseState, has_owner, job_name, manifest,
    monitor, name, phase_state,
    state::{self, DISCARD, Progress, QUARANTINE, REJECT, RESULT},
    uid,
};

pub(super) const PULL_SECONDS: u64 = 300;
pub(super) const SCHEDULE_SECONDS: u64 = 600;
const LOG_POLL: Duration = Duration::from_millis(250);
pub(super) const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(15);
const INPUTS: &str = "inputs.pb";
const FETCH: usize = 0;
const BUILD: usize = 1;
const TRANSFER: usize = 2;
const PACKAGE_PHASES: &[&str] = &["fetch", "build", "transfer"];

pub(crate) enum Completion {
    Report(Report),
    Unschedulable,
    Discard,
    Quarantined,
}

#[derive(prost::Message)]
pub(crate) struct Report {
    #[prost(int32, tag = "1")]
    pub(crate) outcome: i32,
    #[prost(message, repeated, tag = "2")]
    pub(crate) files: Vec<ResultFile>,
    #[prost(message, optional, boxed, tag = "3")]
    pub(crate) telemetry: Option<Box<ResourceTelemetry>>,
}

impl Report {
    pub(crate) fn failure(outcome: JobOutcome) -> Self {
        Self {
            outcome: outcome.into(),
            files: Vec::new(),
            telemetry: None,
        }
    }

    fn publishable(&self) -> bool {
        matches!(
            JobOutcome::try_from(self.outcome),
            Ok(JobOutcome::Succeeded | JobOutcome::Genbuildreqs | JobOutcome::Unchanged)
        )
    }
}

enum Decision {
    Wait,
    Report(JobOutcome),
    Manifest,
    Reject,
    NodeFailure,
}

fn decide(outcome: Outcome, progress: &mut Progress, now: u64) -> Decision {
    if outcome != Outcome::Unschedulable {
        progress.wait_since = None;
    }
    if outcome != Outcome::ImagePull {
        progress.pull_since = None;
    }
    match outcome {
        Outcome::Running => Decision::Wait,
        Outcome::Succeeded => Decision::Manifest,
        Outcome::OomKilled { phase: BUILD } | Outcome::DiskLimit | Outcome::DeadlineExceeded => {
            Decision::Report(JobOutcome::Failed)
        }
        Outcome::Exited {
            phase: FETCH | TRANSFER,
            code: pod::PHASE_FAILED_EXIT_CODE,
        } => Decision::Report(JobOutcome::Failed),
        Outcome::Exited { .. } | Outcome::OomKilled { .. } | Outcome::Failed => {
            Decision::Report(JobOutcome::Badhost)
        }
        Outcome::NodeFailure => Decision::NodeFailure,
        Outcome::Unschedulable
            if now.saturating_sub(*progress.wait_since.get_or_insert(now)) >= SCHEDULE_SECONDS =>
        {
            if progress.started {
                Decision::Report(JobOutcome::Badhost)
            } else {
                Decision::Reject
            }
        }
        Outcome::ImagePull
            if now.saturating_sub(*progress.pull_since.get_or_insert(now)) >= PULL_SECONDS =>
        {
            Decision::NodeFailure
        }
        Outcome::Unschedulable | Outcome::ImagePull => Decision::Wait,
    }
}

fn cancellation(mode: CancelMode) -> Option<Completion> {
    match mode {
        CancelMode::Unspecified => None,
        CancelMode::Discard => Some(Completion::Discard),
        CancelMode::Badhost => Some(Completion::Report(Report::failure(JobOutcome::Badhost))),
        _ => Some(Completion::Report(Report::failure(JobOutcome::Failed))),
    }
}

async fn cancelled(cancel: &mut watch::Receiver<CancelMode>) -> Completion {
    if let Some(completion) = cancel
        .wait_for(|mode| *mode != CancelMode::Unspecified)
        .await
        .ok()
        .and_then(|mode| cancellation(*mode))
    {
        return completion;
    }
    // Shutdown drops the session sender without cancelling the Pod.
    std::future::pending().await
}

impl Controller {
    pub(crate) async fn execute(
        &self,
        job: &Job,
        xml: &[u8],
        events: &mpsc::UnboundedSender<Event>,
    ) -> Completion {
        self.execute_with_clock(job, xml, events, state::now, LOG_POLL)
            .await
    }

    pub(super) async fn execute_with_clock(
        &self,
        job: &Job,
        xml: &[u8],
        events: &mpsc::UnboundedSender<Event>,
        clock: impl Fn() -> u64 + Send + Sync,
        poll_interval: Duration,
    ) -> Completion {
        let mut progress = Progress::default();
        let attempt = async {
            if let Some(completion) = cancellation(*job.cancel.borrow()) {
                return Ok(completion);
            }
            if state::read_optional(&job.root, DISCARD)?.is_some()
                || state::read_optional(&job.root, QUARANTINE)?.is_some()
            {
                return Ok(Completion::Discard);
            }
            if state::read_optional(&job.root, REJECT)?.is_some() {
                return Ok(Completion::Unschedulable);
            }
            if let Some(result) = state::read_optional(&job.root, RESULT)? {
                let report = Report::decode(result.as_slice())?;
                if report.publishable() {
                    ensure!(
                        state::JobIdentity::load(&job.root)?.is_some_and(|identity| {
                            identity.removed && identity.uid.is_some() && identity.pod_uid.is_some()
                        }),
                        "publishable Kubernetes result lacks completed Job identity"
                    );
                }
                return Ok(Completion::Report(report));
            }
            progress = Progress::load(&job.root)?;
            self.run(job, xml, events, &mut progress, &clock, poll_interval)
                .await
        };
        let mut completed = match attempt.await {
            Ok(result) => result,
            Err(error) => {
                tracing::warn!(job_id = job.id, %error, "Kubernetes execution did not complete");
                let _ = recovery_note(job, "Kubernetes execution did not complete").await;
                Completion::Report(Report::failure(JobOutcome::Badhost))
            }
        };
        if let Completion::Report(report) = &mut completed
            && report.telemetry.is_none()
        {
            report.telemetry = progress.sample().map(Box::new);
        }
        let current = job_name(job.id, job.attempt);
        if let Err(error) = self.cancel_job(&job.root, &current).await {
            job.drain_host(events, DrainCause::with_error("kube_cleanup", error));
            // Keep the cleanup intent but prevent any recovered completion
            // from publishing, even if retirement succeeds after restart.
            if let Err(error) = persist_completion(&job.root, &Completion::Quarantined) {
                tracing::warn!(job_id = job.id, %error, "cannot persist Kubernetes quarantine");
            }
            return Completion::Quarantined;
        }
        if matches!(&completed, Completion::Report(report) if report.publishable())
            && (job.current_lease().is_none() || *job.cancel.borrow() != CancelMode::Unspecified)
        {
            completed = Completion::Discard;
        }
        if let Err(error) = persist_completion(&job.root, &completed) {
            job.drain_host(
                events,
                DrainCause::with_error("completion_persistence", error),
            );
            return Completion::Report(Report::failure(JobOutcome::Badhost));
        }
        completed
    }

    async fn run(
        &self,
        job: &Job,
        xml: &[u8],
        events: &mpsc::UnboundedSender<Event>,
        progress: &mut Progress,
        clock: &(impl Fn() -> u64 + Sync),
        poll_interval: Duration,
    ) -> Result<Completion> {
        let grant = job
            .grant
            .as_ref()
            .context("missing Kubernetes resource grant")?;
        let charged = grant
            .charged
            .context("missing Kubernetes charged resources")?;
        let config = &job.runtime.config;
        let build = &config.build;
        let mut log = BuildLogs::open(&job.root, progress, build.logsizelimit).await?;
        let Ok(info) = crate::pod::parse_buildinfo(xml) else {
            return log
                .report(job, progress, JobOutcome::Failed, "invalid buildinfo")
                .await;
        };
        let Ok(plan) = crate::executor::args::validate_pod_for_arch(&config.worker.hostarch, &info)
        else {
            return log
                .report(
                    job,
                    progress,
                    JobOutcome::Failed,
                    "invalid or unsupported buildinfo",
                )
                .await;
        };
        if !config.admits_package(plan.package_format()) {
            return log
                .report(
                    job,
                    progress,
                    JobOutcome::Failed,
                    "package format is not admitted",
                )
                .await;
        }
        log.format = format_name(recipe_format(plan.name).context("missing native recipe format")?);
        let meta = match crate::executor::meta::render(&info) {
            Ok(meta) => meta,
            Err(_) => {
                return log
                    .report(job, progress, JobOutcome::Failed, "invalid buildinfo")
                    .await;
            }
        };
        state::atomic(&job.root, ".build.meta", meta.as_bytes())?;
        if progress.deadline == 0 {
            progress.began = clock();
            progress.deadline = progress
                .began
                .saturating_add(build.timeout.as_secs().max(1));
            progress.last_log = progress.began;
            progress.save(&job.root)?;
        }
        let execution: Result<Completion> = async {
            if job.current_lease().is_none() {
                return Ok(Completion::Discard);
            }
            let remaining = progress.deadline.saturating_sub(clock());
            if remaining == 0 {
                return log.report(job, progress, JobOutcome::Failed, "Kubernetes build timed out").await;
            }
            let current = job_name(job.id, job.attempt);
            let disk_bytes = charged
                .disk_bytes
                .checked_add(self.cfg.disk_overhead_bytes())
                .filter(|bytes| i64::try_from(*bytes).is_ok())
                .context("Kubernetes storage grant exceeds a signed byte quantity")?;
            let spec = JobSpec {
                name: &current,
                image: &self.cfg.image,
                phases: &[],
                temporary_volumes: &[],
                charged_cpu_millis: charged.cpu_millis,
                cpu_limit_millis: grant.cpu_limit_millis,
                memory_bytes: charged.memory_bytes,
                disk_bytes,
                deadline_seconds: remaining,
            };
            if let Some(completion) = cancellation(*job.cancel.borrow()) {
                return Ok(completion);
            }
            ensure!(
                !(progress.started || progress.transfer_started)
                    || state::JobIdentity::load(&job.root)?
                        .is_some_and(|id| id.uid.is_some() && id.pod_uid.is_some()),
                "started Kubernetes execution has no durable Job and Pod UIDs"
            );
            log.phase_start(progress, PackagePhase::Provider).await?;
            log.checkpoint(&job.root, progress).await?;
            // Do not drop a POST in flight on cancellation: finish recording
            // its UID before issuing foreground deletion.
            let object = self
                .create_job(&job.root, &spec, |cfg, spec| {
                    let lease = job
                        .current_lease()
                        .context("Kubernetes Job creation requires a live lease")?;
                    ensure!(
                        Instant::now() < lease.deadline
                            && *job.cancel.borrow() == CancelMode::Unspecified,
                        "Kubernetes Job creation was cancelled"
                    );
                    Ok(manifest::package_job(cfg, spec, charged.disk_bytes))
                })
                .await;
            if let Some(completion) = cancellation(*job.cancel.borrow()) {
                return Ok(completion);
            }
            if job.current_lease().is_none() {
                return Ok(Completion::Discard);
            }
            let object = object?;
            let job_uid = uid(&object)?;
            let mut cancel = job.cancel.clone();
            let monitor = async {
                if job.current_lease().is_none() {
                    return Ok(Completion::Discard);
                }
                if monitor::deadline_exceeded(&object) {
                    return log.report(job, progress, JobOutcome::Failed, "Kubernetes build timed out")
                        .await;
                }
                {
                    let resolved = match input_manifest(job).await {
                        Ok(resolved) => resolved,
                        Err(Failure::Fenced) => return Ok(Completion::Discard),
                        Err(_) => {
                            return log.report(
                                job,
                                progress,
                                JobOutcome::Badhost,
                                "cannot resolve Kubernetes build inputs",
                            )
                            .await;
                        }
                    };
                    let (trusted_origins, storage_ca) = config.pod_storage()?;
                    let input = pod::Payload {
                        buildinfo: xml.to_vec(),
                        inputs: resolved.encode_to_vec(),
                        trusted_origins,
                        storage_ca,
                        jobs: grant.jobs,
                        job_id: job.id,
                        worker_id: config.worker.id.clone(),
                        native: pod::NativeInput {
                            attempt: job.attempt,
                            grant: grant.encode_to_vec(),
                            wall_timeout_ms: u64::try_from(build.timeout.as_millis())
                                .unwrap_or(u64::MAX)
                                .min(remaining.saturating_mul(1000))
                                .max(1),
                            max_log_bytes: build.logsizelimit,
                            input_bytes: self.cfg.input_bytes(),
                            output_bytes: self.cfg.output_bytes(),
                        },
                    };
                    let input_object =
                        if let Some(object) = self.get("configmaps", &current).await? {
                            object
                        } else {
                            let encoded = match input.encode() {
                                Ok(encoded) => encoded,
                                Err(_) => {
                                    return log.report(
                                        job,
                                        progress,
                                        JobOutcome::Failed,
                                        "Kubernetes build inputs exceed the ConfigMap limit",
                                    )
                                    .await;
                                }
                            };
                            self.companion(
                                "configmaps",
                                &current,
                                job_uid,
                                "ConfigMap",
                                "binaryData",
                                json!({"input.gz": STANDARD.encode(encoded)}),
                            )
                            .await?
                        };
                    validate_input(&input_object, job_uid, input, progress)?;
                }
                let mut projected = None;
                let mut attempted_final_snapshot = false;
                loop {
                    if job.current_lease().is_none() {
                        return Ok(Completion::Discard);
                    }
                    let now = clock();
                    if now >= progress.deadline {
                        return log.report(job, progress, JobOutcome::Failed, "Kubernetes build timed out")
                            .await;
                    }
                    let (pod_object, status) =
                        match self.observe_job(&job.root, &object, PACKAGE_PHASES).await? {
                            Observation::Missing => {
                                return log.report(
                                    job,
                                    progress,
                                    JobOutcome::Badhost,
                                    "Kubernetes Job disappeared",
                                )
                                .await;
                            }
                            Observation::DeadlineExceeded => {
                                return log.report(
                                    job,
                                    progress,
                                    JobOutcome::Failed,
                                    "Kubernetes build timed out",
                                )
                                .await;
                            }
                            Observation::WaitingForPod => {
                                if progress.started || progress.transfer_started {
                                    return log.report(
                                        job,
                                        progress,
                                        JobOutcome::Badhost,
                                        "Kubernetes Pod disappeared",
                                    )
                                    .await;
                                }
                                let waiting_since = *progress.wait_since.get_or_insert(now);
                                if now.saturating_sub(waiting_since) >= SCHEDULE_SECONDS {
                                    return log.report(
                                        job,
                                        progress,
                                        JobOutcome::Badhost,
                                        "Kubernetes Job did not create a Pod",
                                    )
                                    .await;
                                }
                                progress.save(&job.root)?;
                                time::sleep(POLL).await;
                                continue;
                            }
                            Observation::Pod(pod_object, status) => (pod_object, status),
                        };
                    let pod_name = name(&pod_object)?;
                    let transfer = phase_state(&pod_object, PACKAGE_PHASES, TRANSFER);
                    let fetch = phase_state(&pod_object, PACKAGE_PHASES, FETCH);
                    // A storage fence also takes precedence over a node failure.
                    if fetch.exit_code == Some(pod::PHASE_FENCED_EXIT_CODE)
                        || transfer.exit_code == Some(pod::PHASE_FENCED_EXIT_CODE)
                    {
                        return Ok(Completion::Discard);
                    }
                    if job.current_lease().is_none() {
                        return Ok(Completion::Discard);
                    }
                    if fetch.started
                        || fetch.exit_code.is_some()
                        || status.outcome == (Outcome::OomKilled { phase: FETCH })
                    {
                        log.phase_end(
                            progress,
                            PackagePhase::Provider,
                            PhaseEnd {
                                success: true,
                                duration: Some(Duration::from_secs(clock().saturating_sub(progress.began))),
                                ..PhaseEnd::FAILED
                            },
                        )
                        .await?;
                    }
                    log.observe_phase(progress, &pod_object, PackagePhase::Fetch, &fetch, status.outcome)
                        .await?;
                    let ticket = job.cap.borrow().clone();
                    if projected.as_ref().is_none_or(|(previous, enabled)| {
                        previous != &ticket || *enabled != progress.transfer_started
                    }) {
                        match self
                            .project(job, &current, job_uid, &ticket, progress.transfer_started)
                            .await
                        {
                            Ok(true) => projected = Some((ticket, progress.transfer_started)),
                            Ok(false) => {}
                            Err(Failure::Fenced) => return Ok(Completion::Discard),
                            Err(Failure::Retry) => {}
                            Err(Failure::Outcome(outcome)) => {
                                return log.report(
                                    job,
                                    progress,
                                    outcome,
                                    "could not project Kubernetes job ticket",
                                )
                                .await;
                            }
                        }
                    }
                    if status.scheduled && !progress.started {
                        progress.started = true;
                        progress.last_log = now;
                        log.checkpoint(&job.root, progress).await?;
                        let _ = events.send(Event::Started(job.slot, job.id, job.attempt));
                    }
                    progress.transfer_started |= transfer.started;
                    let build_state = phase_state(&pod_object, PACKAGE_PHASES, BUILD);
                    let build_terminated = progress.transfer_started || build_state.terminated;
                    let decision = decide(status.outcome, progress, now);
                    match decision {
                        Decision::Wait if build_terminated => {
                            if !std::mem::replace(&mut attempted_final_snapshot, true) {
                                log.finish(self, pod_name, progress).await?;
                            }
                        }
                        Decision::Wait if build_state.started && !attempted_final_snapshot => {
                            log.follow(self, pod_name, progress).await?;
                        }
                        Decision::Report(_) | Decision::Manifest | Decision::NodeFailure
                            if build_state.started || build_terminated || progress.source_offset != 0 =>
                        {
                            log.finish(self, pod_name, progress).await?;
                        }
                        _ => {}
                    }
                    if progress.log_finalized || !matches!(decision, Decision::Wait) {
                        log.observe_phase(
                            progress, &pod_object, PackagePhase::Transfer, &transfer, status.outcome,
                        )
                        .await?;
                        if progress.package_log_phases & PackagePhase::Transfer.start_bit() != 0 {
                            // Never insert a recovered build snapshot after transfer records.
                            progress.log_finalized = true;
                        }
                    }
                    if !matches!(decision, Decision::Wait | Decision::Manifest) {
                        log.close_unfinished(progress).await?;
                    }
                    log.checkpoint(&job.root, progress).await?;
                    match decision {
                        Decision::Wait => {
                            if progress.log_bytes >= build.logsizelimit
                                || (!attempted_final_snapshot
                                    && progress.started
                                    && now.saturating_sub(progress.last_log)
                                        >= build.logidlelimit.as_secs().max(1))
                            {
                                return log.report(
                                    job,
                                    progress,
                                    JobOutcome::Failed,
                                    "Kubernetes build log limit reached",
                                )
                                .await;
                            }
                        }
                        Decision::Reject => return Ok(Completion::Unschedulable),
                        Decision::Report(outcome) => {
                            match status.outcome {
                                Outcome::Exited {
                                    phase: BUILD,
                                    code: pod::NATIVE_ISOLATION_EXIT_CODE,
                                } => {
                                    return log.report(
                                        job,
                                        progress,
                                        outcome,
                                        "Kubernetes build sandbox verification failed",
                                    )
                                    .await;
                                }
                                Outcome::Exited { .. }
                                | Outcome::OomKilled { .. }
                                | Outcome::Failed
                                    if outcome == JobOutcome::Badhost =>
                                {
                                    return log.report(
                                        job,
                                        progress,
                                        outcome,
                                        "Kubernetes build phase infrastructure failed",
                                    )
                                    .await;
                                }
                                Outcome::Exited { .. } => {
                                    return log.report(
                                        job,
                                        progress,
                                        outcome,
                                        "Kubernetes build phase failed",
                                    )
                                    .await;
                                }
                                _ => {}
                            }
                            let telemetry = match status.outcome {
                                Outcome::OomKilled { phase: BUILD } => {
                                    let mut sample = progress.sample().unwrap_or_default();
                                    sample.oom_kills = sample.oom_kills.max(Some(1));
                                    Some(sample)
                                }
                                Outcome::DiskLimit => {
                                    let mut sample = progress.sample().unwrap_or_default();
                                    sample.disk_evictions = Some(1);
                                    Some(sample)
                                }
                                _ => None,
                            };
                            return Ok(Completion::Report(Report {
                                outcome: outcome.into(),
                                files: Vec::new(),
                                telemetry: telemetry.map(Box::new),
                            }));
                        }
                        Decision::Manifest => {
                            if progress.log_bytes >= build.logsizelimit {
                                return log.report(
                                    job,
                                    progress,
                                    JobOutcome::Failed,
                                    "Kubernetes build log limit reached",
                                )
                                .await;
                            }
                            let result = self.result(pod_name).await?;
                            let files = checked_manifest(result.outcome, result.files)?;
                            let telemetry = result.telemetry.or_else(|| progress.sample());
                            if matches!(
                                result.outcome,
                                JobOutcome::Succeeded
                                    | JobOutcome::Genbuildreqs
                                    | JobOutcome::Unchanged
                            ) {
                                let resolved = input_manifest(job).await.map_err(|_| {
                                    anyhow::anyhow!(
                                        "missing trusted Kubernetes build input provenance"
                                    )
                                })?;
                                let ctx = pod::MetadataContext {
                                    hostarch: &config.worker.hostarch,
                                    worker_id: &config.worker.id,
                                    job_id: job.id,
                                    outcome: result.outcome,
                                    started: UNIX_EPOCH + Duration::from_secs(progress.began),
                                    telemetry: telemetry.as_ref(),
                                };
                                match fs::remove_dir_all(job.root.join(pod::METADATA_DIR)).await {
                                    Ok(()) => {}
                                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                                    Err(error) => return Err(error.into()),
                                }
                                for path in pod::render_metadata(&job.root, &plan, &resolved, ctx)
                                    .await?
                                    .into_values()
                                {
                                    fs::File::open(path).await?.sync_all().await?;
                                }
                                // Pod logs are read by name. Confirm the admitted
                                // Pod UID still owns that name after reading them.
                                if !matches!(
                                    self.observe_job(&job.root, &object, PACKAGE_PHASES).await?,
                                    Observation::Pod(_, state) if state.outcome == Outcome::Succeeded
                                ) {
                                    return Ok(Completion::Discard);
                                }
                            }
                            if job.current_lease().is_none() {
                                return Ok(Completion::Discard);
                            }
                            return Ok(Completion::Report(Report {
                                outcome: result.outcome.into(),
                                files,
                                telemetry: telemetry.map(Box::new),
                            }));
                        }
                        Decision::NodeFailure => {
                            return log.report(
                            job, progress, JobOutcome::Badhost,
                            "Kubernetes node failed; a dispatcher retry requires a fresh attempt",
                        ).await;
                        }
                    }
                    time::sleep(poll_interval).await;
                }
            };
            tokio::select! {
                biased;
                completion = cancelled(&mut cancel) => Ok(completion),
                result = monitor => result,
            }
        }
        .await;
        let reported_stop = matches!(&execution, Ok(Completion::Report(_)))
            && matches!(*job.cancel.borrow(), CancelMode::Kill | CancelMode::Badhost);
        if (execution.is_err() || reported_stop)
            && log.log.metadata().await?.len() == progress.log_bytes
        {
            log.close_unfinished(progress).await?;
            log.checkpoint(&job.root, progress).await?;
        }
        execution
    }

    pub(super) async fn companion(
        &self,
        kind: &str,
        name: &str,
        owner: &str,
        api_kind: &str,
        key: &str,
        data: Value,
    ) -> Result<Value> {
        let mut body = json!({
            "apiVersion":"v1", "kind":api_kind,
            "metadata":{"name":name, "labels":manifest::labels(&self.cfg),
                "ownerReferences":[{
                    "apiVersion":"batch/v1","kind":"Job","name":name,"uid":owner,"blockOwnerDeletion":true
                }]},
            (key): data,
        });
        if kind == "configmaps" {
            body["immutable"] = json!(true);
        }
        let object = self.create(kind, name, &body).await?;
        ensure!(
            has_owner(&object, owner),
            "Kubernetes companion has wrong Job owner"
        );
        Ok(object)
    }

    pub(super) async fn project(
        &self,
        job: &Job,
        name: &str,
        owner: &str,
        ticket: &CapabilityToken,
        transfer_started: bool,
    ) -> Result<bool, Failure> {
        let upload = Self::authorize_projection(job).await?;
        self.write_projection(job, name, owner, ticket, upload, transfer_started)
            .await
    }

    pub(super) async fn authorize_projection(job: &Job) -> Result<BeginUploadResponse, Failure> {
        let lease = job.current_lease().ok_or(Failure::Fenced)?;
        let mut cancel = job.cancel.clone();
        tokio::select! {
            biased;
            _ = cancelled(&mut cancel) => Err(Failure::Fenced),
            _ = time::sleep_until(lease.deadline) => Err(Failure::Retry),
            response = job.rpc(
                |_| Ok(BeginUploadRequest { job_id: job.id, attempt: job.attempt }),
                |mut client, request| async move { client.begin_upload(request).await },
            ) => response,
        }
    }

    pub(super) async fn write_projection(
        &self,
        job: &Job,
        name: &str,
        owner: &str,
        ticket: &CapabilityToken,
        upload: BeginUploadResponse,
        transfer_started: bool,
    ) -> Result<bool, Failure> {
        let connection = job.current_lease().ok_or(Failure::Retry)?;
        if *job.cap.borrow() != *ticket {
            return Ok(false);
        }
        let upload = if transfer_started {
            STANDARD.encode(STANDARD.encode(upload.encode_to_vec()))
        } else {
            String::new()
        };
        let data = json!({
            "token": STANDARD.encode(ticket.as_str()),
            "upload": upload,
        });
        let existing = self.get("secrets", name).await;
        if job.current_lease() != Some(connection) || *job.cap.borrow() != *ticket {
            return Ok(false);
        }
        match existing {
            Ok(Some(secret)) if has_owner(&secret, owner) => {
                let patch = json!({"metadata":{"resourceVersion":secret["metadata"]["resourceVersion"]},"data":data});
                self.client
                    .merge_patch(&self.resource("secrets", name), &patch)
                    .await
                    .map_err(|_| Failure::Retry)?;
            }
            Ok(Some(_)) => return Err(Failure::Outcome(JobOutcome::Badhost)),
            Ok(None) => {
                self.companion("secrets", name, owner, "Secret", "data", data)
                    .await
                    .map_err(|_| Failure::Retry)?;
            }
            Err(_) => return Err(Failure::Retry),
        }
        Ok(true)
    }

    async fn result(&self, pod_name: &str) -> Result<pod::Manifest> {
        time::timeout(SNAPSHOT_TIMEOUT, async {
            let mut logs = self
                .client
                .snapshot_pod_logs(&self.cfg.namespace, pod_name, "transfer")
                .await?;
            let mut frame = Vec::new();
            let mut result = None;
            while let Some(chunk) = logs.chunk().await? {
                for part in chunk.as_ref().split_inclusive(|byte| *byte == b'\n') {
                    if let Some(text) = line(&mut frame, part)? {
                        if let Some(manifest) = pod::Manifest::decode(text)? {
                            if let Some(previous) = &result {
                                ensure!(
                                    *previous == manifest,
                                    "conflicting Kubernetes artifact manifests"
                                );
                            } else {
                                result = Some(manifest);
                            }
                        }
                        frame.clear();
                    }
                }
            }
            result.context("missing Kubernetes artifact manifest")
        })
        .await
        .context("timed out reading Kubernetes artifact manifest")?
    }
}

fn validate_input(
    object: &Value,
    job_uid: &str,
    mut expected: pod::Payload,
    progress: &Progress,
) -> Result<()> {
    ensure!(
        has_owner(object, job_uid) && object["immutable"] == true,
        "Kubernetes job input is not an immutable companion of the Job"
    );
    let encoded = object["binaryData"]["input.gz"]
        .as_str()
        .context("missing Kubernetes job input payload")?;
    let actual = pod::Payload::decode(&STANDARD.decode(encoded)?)?;
    // This budget was fixed when the input was first projected. On recovery
    // the remaining time can only be shorter; the Job's deadline still applies.
    ensure!(
        actual.native.wall_timeout_ms
            <= progress
                .deadline
                .saturating_sub(progress.began)
                .saturating_mul(1000)
                .max(1),
        "Kubernetes job input exceeds the original wall timeout"
    );
    expected.native.wall_timeout_ms = actual.native.wall_timeout_ms;
    ensure!(
        actual == expected,
        "Kubernetes job input does not match its assignment"
    );
    Ok(())
}

async fn input_manifest(job: &Job) -> Result<ResolveInputsResponse, Failure> {
    if let Some(bytes) = state::read_optional(&job.root, INPUTS)
        .map_err(|_| Failure::Outcome(JobOutcome::Badhost))?
    {
        return ResolveInputsResponse::decode(bytes.as_slice())
            .map_err(|_| Failure::Outcome(JobOutcome::Badhost));
    }
    let response = job
        .rpc(
            |_| {
                Ok(ResolveInputsRequest {
                    job_id: job.id,
                    attempt: job.attempt,
                })
            },
            |mut client, request| async move { client.resolve_inputs(request).await },
        )
        .await?;
    state::atomic(&job.root, INPUTS, &response.encode_to_vec())
        .map_err(|_| Failure::Outcome(JobOutcome::Badhost))?;
    Ok(response)
}

async fn recovery_note(job: &Job, note: &str) -> Result<()> {
    let file = fs::OpenOptions::new()
        .append(true)
        .open(job.root.join(".build.log"))
        .await?;
    let mut progress = Progress::default();
    progress.log_bytes = file.metadata().await?.len();
    let mut log = BuildLogs::new(file, job.runtime.config.build.logsizelimit);
    log.note(&mut progress, note).await?;
    log.log.sync_data().await?;
    Ok(())
}

fn persist_completion(root: &std::path::Path, result: &Completion) -> Result<()> {
    match result {
        Completion::Report(report) => state::atomic(root, RESULT, &report.encode_to_vec()),
        Completion::Unschedulable => state::atomic(root, REJECT, b""),
        Completion::Discard => state::atomic(root, DISCARD, b""),
        Completion::Quarantined => state::atomic(root, QUARANTINE, b""),
    }
}

fn checked_manifest(outcome: JobOutcome, files: Vec<ResultFile>) -> Result<Vec<ResultFile>> {
    let publishes = matches!(
        outcome,
        JobOutcome::Succeeded | JobOutcome::Genbuildreqs | JobOutcome::Unchanged
    );
    ensure!(
        (publishes || files.is_empty()) && files.len() <= MAX_RESULT_FILES - 4,
        "invalid Kubernetes artifact count"
    );
    let mut names = HashSet::with_capacity(files.len());
    for file in &files {
        ensure!(
            validate_result_name(&file.name).is_ok()
                && !matches!(
                    file.name.as_str(),
                    "logfile" | "meta" | "_buildenv" | "_statistics"
                )
                && names.insert(file.name.as_str())
                && valid_hex(&file.sha256, 64)
                && valid_hex(&file.md5, 32),
            "invalid Kubernetes artifact manifest"
        );
    }
    Ok(files)
}

fn valid_hex(value: &str, length: usize) -> bool {
    value.len() == length && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn line<'a>(frame: &'a mut Vec<u8>, part: &[u8]) -> Result<Option<&'a str>> {
    ensure!(
        frame.len().saturating_add(part.len()) <= pod::MAX_FRAME_BYTES,
        "oversize Kubernetes execution frame"
    );
    frame.extend_from_slice(part);
    if part.ends_with(b"\n") {
        Ok(Some(str::from_utf8(frame)?.trim_end_matches(['\r', '\n'])))
    } else {
        Ok(None)
    }
}

#[derive(Clone, Copy)]
enum PackagePhase {
    Provider,
    Fetch,
    Transfer,
}

impl PackagePhase {
    const ALL: [Self; 3] = [Self::Provider, Self::Fetch, Self::Transfer];

    fn label(self, format: &'static str) -> Label {
        let (phase, message) = match self {
            Self::Provider => (Phase::ProviderPrepare, "Prepare the Kubernetes build Pod"),
            Self::Fetch => (Phase::InputsFetch, "Fetch and stage native build inputs"),
            Self::Transfer => (
                Phase::ArtifactsCollect,
                "Check and stage artifacts for transfer",
            ),
        };
        Label {
            phase,
            source: "ubs-worker",
            format,
            provider: Some("kubernetes"),
            command: None,
            message,
        }
    }

    const fn start_bit(self) -> u8 {
        1 << (2 * self as u8)
    }

    const fn end_bit(self) -> u8 {
        self.start_bit() << 1
    }
}

struct PhaseEnd {
    success: bool,
    duration: Option<Duration>,
    exit_code: Option<i32>,
    signal: Option<i32>,
}

impl PhaseEnd {
    const FAILED: Self = Self {
        success: false,
        duration: None,
        exit_code: None,
        signal: None,
    };
}

struct BuildLogs {
    log: fs::File,
    limit: u64,
    format: &'static str,
    stream: Option<PodLogs>,
    frame: Vec<u8>,
}

impl BuildLogs {
    fn new(log: fs::File, limit: u64) -> Self {
        Self {
            log,
            limit,
            format: "unknown",
            stream: None,
            frame: Vec::new(),
        }
    }

    async fn open(root: &Path, progress: &Progress, limit: u64) -> Result<Self> {
        let log = fs::OpenOptions::new()
            .append(true)
            .open(root.join(".build.log"))
            .await?;
        log.set_len(progress.log_bytes).await?;
        Ok(Self::new(log, limit))
    }

    async fn checkpoint(&self, root: &Path, progress: &Progress) -> Result<()> {
        // A recovering controller rolls uncommitted bytes back to log_bytes.
        // Persist the marker bits together with that length and the raw cursor.
        self.log.sync_data().await?;
        progress.save(root)
    }

    async fn phase_start(&mut self, progress: &mut Progress, phase: PackagePhase) -> Result<()> {
        if progress.package_log_phases & phase.start_bit() != 0
            || (!matches!(phase, PackagePhase::Transfer) && progress.source_offset != 0)
        {
            // On recovery of an older attempt, never insert a missing prefix
            // after raw builder output already committed to the log.
            return Ok(());
        }
        let (_, record) = phase.label(self.format).start();
        if self.append_record(progress, &record).await? {
            progress.package_log_phases |= phase.start_bit();
        }
        Ok(())
    }

    async fn phase_end(
        &mut self,
        progress: &mut Progress,
        phase: PackagePhase,
        end: PhaseEnd,
    ) -> Result<()> {
        let mask = phase.start_bit() | phase.end_bit();
        if progress.package_log_phases & mask != phase.start_bit() {
            return Ok(());
        }
        let record = phase.label(self.format).finish_after(
            end.success,
            end.duration,
            end.exit_code,
            end.signal,
        );
        self.append_record(progress, &record).await?;
        progress.package_log_phases |= phase.end_bit();
        Ok(())
    }

    async fn observe_phase(
        &mut self,
        progress: &mut Progress,
        pod: &Value,
        phase: PackagePhase,
        state: &PhaseState,
        outcome: Outcome,
    ) -> Result<()> {
        if progress.package_log_phases & phase.end_bit() != 0 {
            return Ok(());
        }
        let index = match phase {
            PackagePhase::Fetch => FETCH,
            PackagePhase::Transfer => TRANSFER,
            PackagePhase::Provider => unreachable!("provider is not a container"),
        };
        let oom = outcome == (Outcome::OomKilled { phase: index });
        let (duration, signal) = if state.terminated {
            monitor::container_measurements(pod, PACKAGE_PHASES, index)
        } else {
            (None, None)
        };
        if state.started || state.exit_code.is_some() || signal.is_some() || oom {
            self.phase_start(progress, phase).await?;
        }
        if state.terminated || oom {
            self.phase_end(
                progress,
                phase,
                PhaseEnd {
                    success: state.exit_code == Some(0) && !oom,
                    duration,
                    exit_code: state.exit_code,
                    signal,
                },
            )
            .await?;
        }
        Ok(())
    }

    async fn close_unfinished(&mut self, progress: &mut Progress) -> Result<()> {
        if progress.transfer_started {
            // A transfer is known to have run even if a final build snapshot
            // was unavailable before the attempt was interrupted.
            progress.log_finalized = true;
            self.phase_start(progress, PackagePhase::Transfer).await?;
        }
        for phase in PackagePhase::ALL {
            self.phase_end(progress, phase, PhaseEnd::FAILED).await?;
        }
        Ok(())
    }

    async fn note(&mut self, progress: &mut Progress, note: &str) -> Result<()> {
        self.append(progress, b"\nubs-worker: ").await?;
        self.append(progress, note.as_bytes()).await?;
        self.append(progress, b"\n").await?;
        Ok(())
    }

    async fn report(
        &mut self,
        job: &Job,
        progress: &mut Progress,
        outcome: JobOutcome,
        note: &str,
    ) -> Result<Completion> {
        self.close_unfinished(progress).await?;
        self.note(progress, note).await?;
        self.checkpoint(&job.root, progress).await?;
        Ok(Completion::Report(Report::failure(outcome)))
    }

    async fn follow(
        &mut self,
        controller: &Controller,
        pod_name: &str,
        progress: &mut Progress,
    ) -> Result<()> {
        if progress.log_finalized {
            return Ok(());
        }
        if self.stream.is_none() {
            self.stream = controller
                .client
                .follow_pod_logs(&controller.cfg.namespace, pod_name, "build")
                .await
                .ok();
        }
        self.drain_follow(progress).await
    }

    async fn drain_follow(&mut self, progress: &mut Progress) -> Result<()> {
        let deadline = Instant::now() + LOG_POLL;
        while progress.log_bytes < self.limit
            && let Some(stream) = &mut self.stream
        {
            match time::timeout_at(deadline, stream.chunk()).await {
                Ok(Ok(Some(chunk))) => {
                    self.chunk(chunk.as_ref(), progress).await?;
                }
                Ok(_) => {
                    self.stream = None;
                    self.frame.clear();
                }
                Err(_) => break,
            }
        }
        Ok(())
    }

    async fn finish(
        &mut self,
        controller: &Controller,
        pod_name: &str,
        progress: &mut Progress,
    ) -> Result<()> {
        if progress.log_finalized {
            return Ok(());
        }
        // The live stream can still carry bytes from an older, rotated log.
        self.drain_follow(progress).await?;
        self.stream = None;
        self.frame.clear();
        let Ok(mut stream) = controller
            .client
            .snapshot_pod_logs(&controller.cfg.namespace, pod_name, "build")
            .await
        else {
            return Ok(());
        };
        let deadline = Instant::now() + SNAPSHOT_TIMEOUT;
        let complete = loop {
            if progress.log_bytes >= self.limit {
                break true;
            }
            match time::timeout_at(deadline, stream.chunk()).await {
                Ok(Ok(Some(chunk))) => self.chunk(chunk.as_ref(), progress).await?,
                Ok(Ok(None)) => break true,
                Ok(Err(_)) | Err(_) => break false,
            }
        };
        progress.log_finalized = complete;
        Ok(())
    }

    async fn chunk(&mut self, chunk: &[u8], progress: &mut Progress) -> Result<()> {
        for part in chunk.split_inclusive(|byte| *byte == b'\n') {
            if let Some(text) = line(&mut self.frame, part)? {
                let log = pod::BuildLog::decode(text)?;
                let sample = pod::BuildSample::decode(text)?;
                self.frame.clear();
                if let Some(log) = log {
                    let end = log
                        .offset
                        .checked_add(log.bytes.len() as u64)
                        .context("log offset overflow")?;
                    if end <= progress.source_offset {
                        continue;
                    }
                    if log.offset > progress.source_offset {
                        self.append(progress, b"\n[worker] Kubernetes build log has a gap\n")
                            .await?;
                    }
                    let from = progress.source_offset.saturating_sub(log.offset) as usize;
                    self.append(progress, &log.bytes[from..]).await?;
                    progress.source_offset = end;
                    progress.last_log = state::now();
                }
                if let Some(sample) = sample {
                    progress.record_sample(sample.offset, &sample.telemetry);
                }
            }
        }
        Ok(())
    }

    async fn append(&mut self, progress: &mut Progress, bytes: &[u8]) -> io::Result<()> {
        let remaining =
            usize::try_from(self.limit.saturating_sub(progress.log_bytes)).unwrap_or(usize::MAX);
        let bytes = &bytes[..bytes.len().min(remaining)];
        if !bytes.is_empty() {
            self.log.write_all(bytes).await?;
            progress.log_bytes += bytes.len() as u64;
        }
        Ok(())
    }

    async fn append_record(&mut self, progress: &mut Progress, record: &str) -> io::Result<bool> {
        if record.len() as u64 > self.limit.saturating_sub(progress.log_bytes) {
            return Ok(false);
        }
        self.append(progress, record.as_bytes()).await?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_frame(offset: u64, bytes: &[u8]) -> String {
        format!("UBS_WORKER_LOG_V1 {offset} {}\n", STANDARD.encode(bytes))
    }

    #[tokio::test]
    async fn package_log_recovers_phase_records_and_replays_only_unseen_raw_bytes() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join(".build.log");
        fs::File::create(&path).await?;
        let mut progress = Progress::default();
        let mut log = BuildLogs::open(root.path(), &progress, 4_096).await?;
        log.phase_start(&mut progress, PackagePhase::Provider)
            .await?;
        log.phase_end(&mut progress, PackagePhase::Provider, PhaseEnd::FAILED)
            .await?;
        log.chunk(raw_frame(0, b"abc").as_bytes(), &mut progress)
            .await?;
        log.checkpoint(root.path(), &progress).await?;
        // Uncommitted bytes can reach the file before the durable checkpoint.
        log.chunk(raw_frame(3, b"uncommitted").as_bytes(), &mut progress)
            .await?;
        log.log.sync_data().await?;
        drop(log);

        let mut progress = Progress::load(root.path())?;
        let mut log = BuildLogs::open(root.path(), &progress, 4_096).await?;
        log.phase_start(&mut progress, PackagePhase::Provider)
            .await?;
        log.phase_end(&mut progress, PackagePhase::Provider, PhaseEnd::FAILED)
            .await?;
        log.chunk(raw_frame(0, b"abc").as_bytes(), &mut progress)
            .await?;
        log.chunk(raw_frame(2, b"c\xffx").as_bytes(), &mut progress)
            .await?;
        log.phase_start(&mut progress, PackagePhase::Transfer)
            .await?;
        log.checkpoint(root.path(), &progress).await?;
        drop(log);

        let mut progress = Progress::load(root.path())?;
        let mut log = BuildLogs::open(root.path(), &progress, 4_096).await?;
        log.phase_start(&mut progress, PackagePhase::Transfer)
            .await?;
        log.phase_end(&mut progress, PackagePhase::Transfer, PhaseEnd::FAILED)
            .await?;
        log.checkpoint(root.path(), &progress).await?;
        let archived = fs::read(path).await?;
        assert_eq!(progress.source_offset, 5);
        assert!(archived.windows(5).any(|bytes| bytes == b"abc\xffx"));
        let archived = String::from_utf8_lossy(&archived);
        assert!(!archived.contains("uncommitted"));
        assert_eq!(archived.matches("phase=provider_prepare").count(), 2);
        assert_eq!(archived.matches("phase=artifacts_collect").count(), 2);
        Ok(())
    }

    #[tokio::test]
    async fn package_log_gap_and_terminal_notes_cannot_exceed_cap() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join(".build.log");
        fs::File::create(&path).await?;
        let mut progress = Progress::default();
        let mut log = BuildLogs::open(root.path(), &progress, 8).await?;
        log.chunk(raw_frame(20, b"payload").as_bytes(), &mut progress)
            .await?;
        log.phase_start(&mut progress, PackagePhase::Transfer)
            .await?;
        log.note(&mut progress, "Kubernetes build log limit reached")
            .await?;
        log.checkpoint(root.path(), &progress).await?;
        assert_eq!(fs::read(path).await?.as_slice(), b"\n[worker");
        assert_eq!(progress.source_offset, 27);
        assert_eq!(progress.package_log_phases, 0);
        Ok(())
    }

    #[test]
    fn only_pending_pods_are_rejected_after_the_schedule_deadline() {
        let mut progress = Progress::default();
        assert!(matches!(
            decide(Outcome::Unschedulable, &mut progress, 1),
            Decision::Wait
        ));
        assert!(matches!(
            decide(Outcome::Unschedulable, &mut progress, 601),
            Decision::Reject
        ));
        progress.started = true;
        assert!(matches!(
            decide(Outcome::Unschedulable, &mut progress, 602),
            Decision::Report(JobOutcome::Badhost)
        ));
        assert!(matches!(
            decide(Outcome::ImagePull, &mut progress, 602),
            Decision::Wait
        ));
        assert!(matches!(
            decide(Outcome::ImagePull, &mut progress, 902),
            Decision::NodeFailure
        ));
    }

    #[test]
    fn transfer_manifest_cannot_replace_trusted_metadata_or_repeat_a_package() {
        let file = |name: &str| ResultFile {
            name: name.into(),
            sha256: "0".repeat(64),
            md5: "0".repeat(32),
            size: 1,
        };
        for reserved in ["logfile", "meta", "_buildenv", "_statistics", "../bad"] {
            assert!(
                checked_manifest(JobOutcome::Succeeded, vec![file(reserved)]).is_err(),
                "{reserved}"
            );
        }
        assert!(
            checked_manifest(JobOutcome::Succeeded, vec![file("a.rpm"), file("a.rpm")]).is_err()
        );
        assert!(checked_manifest(JobOutcome::Succeeded, vec![file("a.rpm")]).is_ok());
    }
}
