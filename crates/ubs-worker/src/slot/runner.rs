use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::Context as _;
use tokio::{
    fs,
    sync::{mpsc, watch},
    time::{sleep, timeout},
};
use tonic::Code;
use tracing::field::{self, Value};
use ubs_model::xml::{self, BuildInfo};
use ubs_proto::builder::v1::{BuildLane, ServerIdentity};
use ubs_proto::worker::v1::{
    CancelMode, JobFinished, JobOutcome, ProjectCertificateGetRequest, ProjectPublicKeyGetRequest,
    ResolveInputsRequest, ResourceTelemetry, ResultFile,
};

use super::{
    DrainCause, Failure, Job, Progress, RpcFailure,
    state::{Effect, Event, Publication},
};
use crate::{
    executor::{
        self, BuildClock, BuildDrain, BuildPlan, BuildResult, native, pesign::Mode, podman,
    },
    inputs, kube, logs,
    project_certificate::ProjectCertificate,
    project_public_key::ProjectPublicKey,
    provider::PackageProvider,
    resources::Execution,
    upload::{self, ResultKind},
};

const RETRY: Duration = Duration::from_millis(250);
const PREPARE_RETRIES: u32 = 4;
const MAX_PUBLICATION_DELAY: Duration = Duration::from_secs(10);
struct Superseded;

pub(super) enum Disposition {
    Finished(JobOutcome, Result<(), Uncommitted>),
    Unschedulable,
    InvalidGrant,
    Quarantined,
}

impl Disposition {
    pub(super) fn not_committed(outcome: JobOutcome, reason: &'static str) -> Self {
        Self::Finished(outcome, Err(Uncommitted::local(reason)))
    }
}

pub(super) struct Uncommitted {
    lease_id: Option<u64>,
    phase: &'static str,
    reason: &'static str,
    mismatched_count: Option<usize>,
}

impl Uncommitted {
    pub(super) fn local(reason: &'static str) -> Self {
        Self::new("publication", reason, None)
    }

    fn new(phase: &'static str, reason: &'static str, lease_id: Option<u64>) -> Self {
        Self {
            lease_id,
            phase,
            reason,
            mismatched_count: None,
        }
    }

    pub(super) fn warn(&self, report: &JobFinished) {
        tracing::warn!(
            job_id = report.job_id,
            attempt = report.attempt,
            lease_id = lease_field(&self.lease_id),
            phase = self.phase,
            reason = self.reason,
            outcome = report.outcome().as_str_name(),
            committed = false,
            mismatched_count = self.mismatched_count,
            "job result not committed"
        );
    }
}

fn lease_field(lease_id: &Option<u64>) -> &dyn Value {
    match lease_id {
        Some(id) => id,
        None => &"none",
    }
}

/// Only fixed diagnostic text and typed status values may reach either log.
struct PrepareError {
    phase: &'static str,
    reason: &'static str,
    outcome: Option<JobOutcome>,
    http_status: Option<u16>,
    grpc_code: Option<Code>,
    retries: Option<u32>,
}

impl PrepareError {
    fn new(phase: &'static str, reason: &'static str, outcome: Option<JobOutcome>) -> Self {
        Self {
            phase,
            reason,
            outcome,
            http_status: None,
            grpc_code: None,
            retries: None,
        }
    }

    fn input(error: &inputs::InputError) -> Self {
        let (reason, http_status) = error.diagnostic();
        Self {
            http_status,
            ..Self::new("input_staging", reason, error.outcome())
        }
    }

    fn rpc(phase: &'static str, reason: &'static str, error: RpcFailure, retries: u32) -> Self {
        let outcome = match error.failure {
            Failure::Fenced => None,
            Failure::Retry => Some(JobOutcome::Badhost),
            Failure::Outcome(outcome) => Some(outcome),
        };
        Self {
            grpc_code: error.grpc_code,
            retries: Some(retries),
            ..Self::new(phase, reason, outcome)
        }
    }

    async fn report(
        self,
        root: &Path,
        job_id: u64,
        attempt: u32,
        mode: Mode,
    ) -> Result<BuildResult, Superseded> {
        let mode = if mode.is_followup() {
            "followup"
        } else {
            "normal"
        };
        tracing::warn!(
            job_id,
            attempt,
            mode,
            phase = self.phase,
            outcome = self
                .outcome
                .map_or("fenced", |outcome| outcome.as_str_name()),
            reason = self.reason,
            http_status = self.http_status,
            grpc_code = self.grpc_code.map(field::debug),
            retries = self.retries,
            "input preparation failed"
        );
        let mut result = BuildResult::empty(self.outcome.ok_or(Superseded)?);
        let reason = self.reason;
        let note = match (self.http_status, self.grpc_code) {
            (Some(status), _) => format!("input preparation failed: {reason} (HTTP {status})"),
            (_, Some(code)) => format!("input preparation failed: {reason} (gRPC {code:?})"),
            _ => format!("input preparation failed: {reason}"),
        };
        if executor::note(root, &note).await.is_err() {
            tracing::warn!(
                job_id,
                attempt,
                mode,
                phase = self.phase,
                outcome = JobOutcome::Badhost.as_str_name(),
                reason = "cannot append build diagnostic",
                "input preparation diagnostic not written"
            );
            result.outcome = JobOutcome::Badhost;
        }
        Ok(result)
    }
}

impl Job {
    pub(super) async fn run(
        &self,
        xml: Vec<u8>,
        stop: watch::Sender<CancelMode>,
        events: mpsc::UnboundedSender<super::Event>,
    ) -> Disposition {
        match self.runtime.package_provider() {
            Ok(PackageProvider::Kvm | PackageProvider::Podman(_)) => {}
            Ok(PackageProvider::Kubernetes(controller)) => {
                return self.run_package_pod(controller, &xml, &stop, &events).await;
            }
            Err(error) => {
                tracing::warn!(job_id = self.id, %error, "Package assignment has no admitted provider");
                return Disposition::InvalidGrant;
            }
        }
        let input = match self.initialize().await.and_then(|workspace| {
            workspace
                .map(|workspace| {
                    let bytes = self
                        .runtime
                        .resources
                        .podman_slot_disk()
                        .context("missing Podman fixed disk class")?;
                    podman::SlotInput::new(workspace, bytes)
                })
                .transpose()
        }) {
            Ok(input) => input,
            Err(error) => {
                self.drain_host(&events, DrainCause::with_error("job_directory", error));
                return Disposition::Quarantined;
            }
        };
        if let Some(input) = &input
            && let Err(error) = fs::DirBuilder::new().mode(0o700).create(&input.path).await
        {
            self.drain_host(
                &events,
                DrainCause::with_error("podman_input_directory", error),
            );
            return Disposition::Quarantined;
        }
        let result = match self.follow_build(xml, &stop, input.as_ref()).await {
            Ok(mut result) => {
                if result.outcome == JobOutcome::Badhost && result.drain.is_none() {
                    let reason = if input.is_some() {
                        "podman_badhost"
                    } else {
                        "native_badhost"
                    };
                    result.drain = Some(BuildDrain::ClearRoot(DrainCause::new(reason)));
                }
                match result.drain.take() {
                    Some(BuildDrain::RetainRoot(cause)) => {
                        self.drain_host(&events, cause);
                        // Retain control files for startup cleanup. Neither a
                        // failure nor a success can publish from a live root.
                        return Disposition::Quarantined;
                    }
                    Some(BuildDrain::ClearRoot(cause)) => self.drain_host(&events, cause),
                    None => {}
                }
                Ok(result)
            }
            Err(Superseded) => Err(Superseded),
        };
        // KVM also has an execution directory to retire before publication.
        // Podman has reaped its container and retains private staging
        // until publication has finished with those files.
        if input.is_none()
            && !self
                .clear_path(&self.root.join(native::EXECUTION_DIR), &events)
                .await
        {
            return Disposition::Quarantined;
        }
        let report = match result {
            Ok(result) => self.publish_result(result, &[], &events).await,
            Err(Superseded) => Disposition::Finished(
                JobOutcome::Failed,
                Err(Uncommitted::new("prepare", "fenced", None)),
            ),
        };
        if self.clear_job(&events).await {
            report
        } else {
            Disposition::Quarantined
        }
    }

    async fn run_package_pod(
        &self,
        controller: &kube::Controller,
        xml: &[u8],
        stop: &watch::Sender<CancelMode>,
        events: &mpsc::UnboundedSender<super::Event>,
    ) -> Disposition {
        // Recovery waits for the lease before touching persisted jobs, but
        // discard on resume still cleans up the remote execution.
        let mut cancel = self.cancel.clone();
        let active = tokio::select! {
            result = async { cancel.wait_for(|mode| *mode == CancelMode::Discard).await.map(drop) } => result.is_ok(),
            result = self.connected() => result.is_ok(),
        };
        if !active {
            return std::future::pending().await;
        }
        let (done, finished) = watch::channel(false);
        let follow = logs::stream(self, finished, stop);
        let execute = controller.execute(self, xml, events);
        tokio::pin!(follow, execute);
        let result = tokio::select! {
            result = &mut execute => {
                done.send_replace(true);
                if matches!(&result, kube::Completion::Report(_)) {
                    let _ = timeout(Duration::from_secs(3), follow).await;
                }
                result
            }
            () = &mut follow => execute.await,
        };
        match result {
            kube::Completion::Discard => Disposition::not_committed(JobOutcome::Failed, "discard"),
            kube::Completion::Unschedulable => Disposition::Unschedulable,
            kube::Completion::Quarantined => Disposition::Quarantined,
            kube::Completion::Report(report) => self.publish_kube(report, events).await,
        }
    }

    pub(super) async fn run_yocto(
        &self,
        task: crate::yocto::Workload<'_>,
        stop: watch::Sender<CancelMode>,
        events: mpsc::UnboundedSender<super::Event>,
        progress: Option<Progress>,
    ) -> Disposition {
        if !self.runtime.yocto.as_ref().is_some_and(|host| match task {
            crate::yocto::Workload::Build(task) => host.validate(task).is_ok(),
            crate::yocto::Workload::Prepare(task) => host.validate_preparation(task).is_ok(),
        }) {
            return Disposition::InvalidGrant;
        }
        if let Some(controller) = &self.runtime.kube {
            let crate::yocto::Workload::Build(task) = task else {
                return Disposition::InvalidGrant;
            };
            return self.run_yocto_pod(controller, task, &stop, &events).await;
        }
        if let Err(error) = self.initialize().await {
            self.drain_host(&events, DrainCause::with_error("job_directory", error));
            return Disposition::Quarantined;
        }
        let (done, finished) = watch::channel(false);
        let follow = logs::stream(self, finished, &stop);
        let build = crate::yocto::execute(self, task, progress);
        tokio::pin!(follow, build);
        let crate::yocto::Completion {
            outcome,
            output,
            files,
            telemetry,
            drain,
            quarantined,
        } = tokio::select! {
            result = &mut build => {
                done.send_replace(true);
                if *self.cancel.borrow() != CancelMode::Discard {
                    let _ = timeout(Duration::from_secs(3), follow).await;
                }
                result
            },
            () = &mut follow => build.await,
        };
        if let Some(cause) = drain {
            self.drain_host(&events, cause);
        }
        if quarantined {
            return Disposition::Quarantined;
        }
        let report = self
            .publish(
                match task {
                    crate::yocto::Workload::Build(_) => ResultKind::Yocto {
                        outcome,
                        output: output.as_ref(),
                    },
                    crate::yocto::Workload::Prepare(_) => ResultKind::YoctoPrepare(outcome),
                },
                &files,
                &[],
                telemetry.as_ref(),
                &events,
            )
            .await;
        if self.clear_job(&events).await {
            report
        } else {
            Disposition::Quarantined
        }
    }

    async fn run_yocto_pod(
        &self,
        controller: &kube::Controller,
        task: &ubs_proto::worker::v1::YoctoTask,
        stop: &watch::Sender<CancelMode>,
        events: &mpsc::UnboundedSender<super::Event>,
    ) -> Disposition {
        use prost::Message as _;
        use ubs_proto::worker::v1::YoctoBuildOutput;

        let mut cancel = self.cancel.clone();
        let active = tokio::select! {
            result = async { cancel.wait_for(|mode| *mode == CancelMode::Discard).await.map(drop) } => result.is_ok(),
            result = self.connected() => result.is_ok(),
        };
        if !active {
            return std::future::pending().await;
        }
        let Some(image) = self
            .runtime
            .yocto
            .as_ref()
            .and_then(|host| host.kubernetes_image(task))
        else {
            return Disposition::InvalidGrant;
        };
        let payload = match self
            .runtime
            .config
            .yocto()
            .context("missing Kubernetes Yocto settings")
            .and_then(|settings| settings.pod_payload(self, task))
        {
            Ok(payload) => payload,
            Err(error) => {
                tracing::warn!(job_id = self.id, %error, "cannot construct Kubernetes Yocto input");
                return Disposition::InvalidGrant;
            }
        };
        let (done, finished) = watch::channel(false);
        let follow = logs::stream(self, finished, stop);
        let run = controller.execute_yocto(self, &payload, image, events);
        tokio::pin!(follow, run);
        let report = tokio::select! {
            result = &mut run => {
                done.send_replace(true);
                if matches!(&result, kube::YoctoCompletion::Report { .. }) {
                    let _ = timeout(Duration::from_secs(3), follow).await;
                }
                result
            }
            () = &mut follow => run.await,
        };
        let (outcome, receipt, telemetry) = match report {
            kube::YoctoCompletion::Unschedulable => return Disposition::Unschedulable,
            kube::YoctoCompletion::Discard => {
                return Disposition::not_committed(JobOutcome::Failed, "discard");
            }
            kube::YoctoCompletion::Quarantined(error) => {
                self.drain_host(events, DrainCause::with_error("kube_cleanup", error));
                return Disposition::Quarantined;
            }
            kube::YoctoCompletion::Report {
                outcome,
                receipt,
                telemetry,
            } => (outcome, receipt, telemetry),
        };
        let (output, staged) = if let Some(report) = receipt {
            let Ok(output) = YoctoBuildOutput::decode(report.output.as_slice()) else {
                return Disposition::not_committed(JobOutcome::Failed, "invalid_yocto_receipt");
            };
            (Some(output), report.files)
        } else {
            (None, Vec::new())
        };
        self.publish(
            ResultKind::Yocto {
                outcome,
                output: output.as_ref(),
            },
            &BTreeMap::new(),
            &staged,
            telemetry.as_deref(),
            events,
        )
        .await
    }

    async fn clear_job(&self, events: &mpsc::UnboundedSender<super::Event>) -> bool {
        let Some(podman) = &self.runtime.podman else {
            return self.clear_path(&self.root, events).await;
        };
        let podman = podman.clone();
        let slot = self.slot;
        let cleanup = tokio::task::spawn_blocking(move || podman.cleanup_slot(slot))
            .await
            .map_err(anyhow::Error::from)
            .and_then(std::convert::identity);
        if let Err(error) = cleanup {
            self.drain_host(events, DrainCause::with_error("podman_slot_cleanup", error));
            return false;
        }
        true
    }

    async fn clear_path(&self, path: &Path, events: &mpsc::UnboundedSender<super::Event>) -> bool {
        if let Err(error) = executor::clear_root(path).await {
            let reason = if error.is::<executor::vm::MountDetach>() {
                "mount_unmount"
            } else {
                "slot_cleanup"
            };
            self.drain_host(events, DrainCause::with_error(reason, error));
            return false;
        }
        true
    }

    async fn follow_build(
        &self,
        xml: Vec<u8>,
        stop: &watch::Sender<CancelMode>,
        input: Option<&podman::SlotInput>,
    ) -> Result<BuildResult, Superseded> {
        let (done, finished) = watch::channel(false);
        let follow = logs::stream(self, finished, stop);
        tokio::pin!(follow);
        let build = self.build(xml, input);
        tokio::pin!(build);
        tokio::select! {
            result = &mut build => {
                done.send_replace(true);
                if result.is_ok() && *self.cancel.borrow() != CancelMode::Discard {
                    // Never let a stuck live stream prevent archival.
                    let _ = timeout(Duration::from_secs(3), follow).await;
                }
                result
            },
            () = &mut follow => build.await,
        }
    }

    async fn initialize(&self) -> anyhow::Result<Option<&Path>> {
        let workspace = self
            .runtime
            .podman
            .as_ref()
            .map(|podman| podman.slot_root(self.slot))
            .transpose()?;
        if let Some(slot) = workspace {
            anyhow::ensure!(
                self.root.parent().and_then(Path::parent) == Some(slot),
                "Podman job output is not in the verified slot workspace"
            );
        }
        fs::DirBuilder::new().mode(0o700).create(&self.root).await?;
        for name in [super::OWNER, ".build.log", ".build.meta"] {
            fs::File::create_new(self.root.join(name)).await?;
        }
        Ok(workspace)
    }

    async fn failed(&self, outcome: JobOutcome, reason: &str) -> BuildResult {
        let mut result = BuildResult::empty(outcome);
        if let Err(error) = executor::note(&self.root, reason).await {
            result.outcome = JobOutcome::Badhost;
            result.drain = Some(BuildDrain::ClearRoot(DrainCause::with_error(
                "build_log_persistence",
                error,
            )));
        }
        result
    }

    async fn build(
        &self,
        bytes: Vec<u8>,
        input: Option<&podman::SlotInput>,
    ) -> Result<BuildResult, Superseded> {
        let clock = BuildClock::start();
        let Some(info) = std::str::from_utf8(&bytes)
            .ok()
            .and_then(|s| xml::from_str::<BuildInfo>(s).ok())
        else {
            return Ok(self
                .failed(JobOutcome::Failed, "invalid buildinfo XML")
                .await);
        };
        drop(bytes);
        let Some(grant) = self.grant else {
            return Ok(self
                .failed(
                    JobOutcome::Badhost,
                    "missing admitted Package resource grant",
                )
                .await);
        };
        let (execution, provider) = if input.is_some() {
            (Execution::RootlessPodman, "podman")
        } else {
            (Execution::NativeKvm, "kvm")
        };
        let plan = executor::validate(&self.runtime.config, &info, self.pesign_admitted, execution);
        let plan = match plan {
            Ok(plan) => plan,
            Err(_) if input.is_some() => {
                return Ok(self
                    .failed(
                        JobOutcome::Failed,
                        "invalid rootless Podman Package assignment",
                    )
                    .await);
            }
            Err(err) => return Ok(self.failed(JobOutcome::Failed, &err.to_string()).await),
        };
        let meta = if input.is_some() {
            executor::meta::render(&info)
        } else {
            executor::meta::render_kvm(&plan)
        };
        let meta = match meta {
            Ok(meta) => meta,
            Err(_) if input.is_some() => {
                return Ok(self
                    .failed(JobOutcome::Failed, "invalid rootless Podman build metadata")
                    .await);
            }
            Err(err) => return Ok(self.failed(JobOutcome::Failed, &err.to_string()).await),
        };
        if let Err(error) = fs::write(self.root.join(".build.meta"), meta).await {
            let mut result = self
                .failed(JobOutcome::Badhost, "cannot write build metadata")
                .await;
            result.drain = Some(BuildDrain::ClearRoot(DrainCause::with_error(
                "build_metadata_persistence",
                error,
            )));
            return Ok(result);
        }
        let (fetch, line) = executor::input_fetch(&plan, provider);
        let fetch = match executor::append_log(&self.root, line.as_bytes()).await {
            Ok(()) => Some(fetch),
            Err(error) => {
                tracing::warn!(%error, "could not write build input start marker");
                None
            }
        };
        let mut cancel = self.cancel.clone();
        let inputs = tokio::select! {
            biased;
            _ = cancel.wait_for(|mode| *mode != CancelMode::Unspecified) => None,
            result = self.prepare(&plan, input) => Some(result),
        };
        if let Some(fetch) = fetch {
            let line = fetch.finish(matches!(&inputs, Some(Ok(_))), None, None);
            if let Err(error) = executor::append_log(&self.root, line.as_bytes()).await {
                tracing::warn!(%error, "could not write build input end marker");
            }
        }
        let inputs = match inputs {
            None => {
                return Ok(self
                    .failed(JobOutcome::Failed, "job cancelled during preparation")
                    .await);
            }
            Some(Err(error)) => {
                return error
                    .report(&self.root, self.id, self.attempt, plan.mode)
                    .await;
            }
            Some(Ok(inputs)) => inputs,
        };
        let identity = ServerIdentity {
            job_id: self.id,
            attempt: self.attempt,
            lease_generation: self.generation,
            lane: BuildLane::Primary as i32,
        };
        if let Some(input) = input {
            return Ok(podman::execute(
                podman::Attempt {
                    runtime: self.runtime.clone(),
                    root: self.root.clone(),
                    input: input.clone(),
                    info,
                    inputs,
                    identity,
                    grant,
                    slot: self.slot,
                },
                clock,
                self.cancel.clone(),
            )
            .await);
        }
        let mode = plan.mode;
        Ok(native::execute(
            native::Attempt {
                runtime: self.runtime.clone(),
                root: self.root.clone(),
                info,
                mode,
                inputs,
                identity,
                grant,
                slot: self.slot,
            },
            clock,
            self.cancel.clone(),
        )
        .await)
    }

    async fn prepare(
        &self,
        plan: &BuildPlan<'_>,
        input: Option<&podman::SlotInput>,
    ) -> Result<inputs::PreparedInputs, PrepareError> {
        let mut retries = 0;
        let resolved = loop {
            match self
                .rpc_tracked(
                    |_| {
                        Ok(ResolveInputsRequest {
                            job_id: self.id,
                            attempt: self.attempt,
                        })
                    },
                    |mut client, request| async move { client.resolve_inputs(request).await },
                )
                .await
            {
                Ok((response, _)) => break response,
                Err(error) if error.failure == Failure::Retry && retries < PREPARE_RETRIES => {
                    retries += 1;
                    sleep(RETRY * retries).await;
                }
                Err(error) => {
                    let reason = match error.failure {
                        Failure::Fenced => "resolve inputs fenced",
                        Failure::Retry => "resolve inputs retries exhausted",
                        Failure::Outcome(_) => "dispatcher rejected resolve inputs request",
                    };
                    return Err(PrepareError::rpc("resolve_inputs", reason, error, retries));
                }
            }
        };
        let mut renewed = false;
        let input_cap = match input {
            Some(input) => input.stage_cap,
            None => {
                let profile = self.runtime.config.native_kvm().ok_or_else(|| {
                    PrepareError::new(
                        "input_staging",
                        "missing native KVM Package profile",
                        Some(JobOutcome::Badhost),
                    )
                })?;
                native::input_stage_cap(profile)
            }
        };
        let mut prepared = loop {
            self.connected().await.map_err(|_| {
                PrepareError::new("input_connection", "input preparation lost its lease", None)
            })?;
            let previous = self.cap.borrow().clone();
            let staged = if let Some(input) = input {
                // The same strict manifest path as the native Pod: no KVM
                // startup exceptions, certificate or project key injection.
                inputs::stage(
                    &self.runtime.plane,
                    &input.path,
                    plan,
                    &resolved,
                    &self.cap,
                    input_cap,
                )
                .await
            } else {
                inputs::prepare(
                    &self.runtime,
                    &self.root,
                    plan,
                    &resolved,
                    &self.cap,
                    input_cap,
                )
                .await
            };
            match staged {
                Ok(inputs) => break inputs,
                Err(err) if err.unauthorized() && !renewed => {
                    self.refreshed(&previous).await.map_err(|_| PrepareError {
                        http_status: Some(401),
                        ..PrepareError::new(
                            "capability_refresh",
                            "no replacement for rejected storage capability",
                            None,
                        )
                    })?;
                    renewed = true;
                }
                Err(error) => {
                    if input.is_some()
                        && let inputs::InputError::Storage(
                            ubs_storage_client::worker::DataPlaneError::Io(cause),
                        ) = &error
                        && crate::resources::disk::exhausted(cause)
                    {
                        return Err(PrepareError::new(
                            "input_staging",
                            "Podman build filesystem is out of space or inodes",
                            Some(JobOutcome::Failed),
                        ));
                    }
                    return Err(PrepareError::input(&error));
                }
            }
        };
        if input.is_some() {
            return Ok(prepared);
        }
        let followup = plan.mode.is_followup();
        if (followup || prepared.recipe.needs_project_certificate) && !self.pesign_admitted {
            return Err(PrepareError::new(
                "pesign_admission",
                "execution selection does not authorize PESIGN",
                Some(JobOutcome::Failed),
            ));
        }
        executor::pesign::check_opt_in(
            &self.runtime.config,
            plan.mode,
            prepared.recipe.needs_project_certificate,
        )
        .map_err(|error| {
            PrepareError::new("pesign_admission", error.0, Some(JobOutcome::Failed))
        })?;
        if followup || prepared.recipe.needs_project_certificate {
            let certificate = self.project_certificate().await?;
            if followup {
                executor::pesign::check_certificate(
                    &self.root.join(inputs::SOURCES).join(plan.name),
                    &certificate,
                )
                .await
                .map_err(|error| {
                    PrepareError::new("pesign_certificate", error.0, Some(JobOutcome::Failed))
                })?;
            } else {
                prepared.project_certificate = Some(certificate);
            }
        }
        if prepared.recipe.needs_project_public_key {
            prepared.project_public_key = Some(self.project_public_key().await?);
        }
        if followup {
            self.pesign_lease().await.map_err(|_| {
                PrepareError::new(
                    "pesign_lease",
                    "no active lease allowing pesign follow-up",
                    None,
                )
            })?;
        }
        Ok(prepared)
    }

    async fn project_certificate(&self) -> Result<ProjectCertificate, PrepareError> {
        let mut retries = 0;
        loop {
            const PHASE: &str = "project_certificate";
            let result = self
                .rpc_with(
                    self.runtime.gateway.project_certificate_client(),
                    |_| {
                        Ok(ProjectCertificateGetRequest {
                            job_id: self.id,
                            attempt: self.attempt,
                        })
                    },
                    |mut client, request| async move { client.get(request).await },
                    true,
                )
                .await
                .map(|(response, _)| response);
            match result {
                Ok(Ok(response)) => {
                    return ProjectCertificate::parse(response.certificate_pem).map_err(|error| {
                        PrepareError {
                            retries: Some(retries),
                            ..PrepareError::new(
                                "project_certificate_validation",
                                error.reason(),
                                Some(JobOutcome::Failed),
                            )
                        }
                    });
                }
                Ok(Err(code)) => {
                    let reason = match code {
                        Code::Unimplemented => "dispatcher does not support project certificates",
                        Code::NotFound => "effective project signing key or certificate is missing",
                        Code::Internal => {
                            "effective project signing key has expired or its certificate is invalid"
                        }
                        Code::OutOfRange | Code::ResourceExhausted => {
                            "project certificate response exceeds its size limit"
                        }
                        _ => "dispatcher rejected project certificate request",
                    };
                    return Err(PrepareError {
                        grpc_code: Some(code),
                        retries: Some(retries),
                        ..PrepareError::new(PHASE, reason, Some(JobOutcome::Failed))
                    });
                }
                Err(error) if error.failure == Failure::Retry && retries < PREPARE_RETRIES => {
                    retries += 1;
                    sleep(RETRY * retries).await;
                }
                Err(error) => {
                    let reason = match error.failure {
                        Failure::Retry => "cannot fetch project certificate",
                        Failure::Fenced => "project certificate request fenced",
                        Failure::Outcome(_) => "dispatcher rejected project certificate request",
                    };
                    return Err(PrepareError::rpc(PHASE, reason, error, retries));
                }
            }
        }
    }

    async fn project_public_key(&self) -> Result<ProjectPublicKey, PrepareError> {
        const PHASE: &str = "project_public_key";
        let mut retries = 0;
        loop {
            match self
                .rpc_with(
                    self.runtime.gateway.project_public_key_client(),
                    |_| {
                        Ok(ProjectPublicKeyGetRequest {
                            job_id: self.id,
                            attempt: self.attempt,
                        })
                    },
                    |mut client, request| async move { client.get(request).await },
                    true,
                )
                .await
            {
                Ok((Ok(response), _)) => {
                    return ProjectPublicKey::parse(response.public_key_armored).map_err(|error| {
                        PrepareError {
                            retries: Some(retries),
                            ..PrepareError::new(
                                "project_public_key_validation",
                                error.reason(),
                                Some(JobOutcome::Failed),
                            )
                        }
                    });
                }
                Ok((Err(code), _)) => {
                    let reason = match code {
                        Code::Unimplemented => "dispatcher does not support project public keys",
                        Code::NotFound => "effective project signing key is missing",
                        Code::Internal => "effective project signing key is expired or invalid",
                        Code::OutOfRange | Code::ResourceExhausted => {
                            "project public key response exceeds its size limit"
                        }
                        _ => "dispatcher rejected project public key request",
                    };
                    return Err(PrepareError {
                        grpc_code: Some(code),
                        retries: Some(retries),
                        ..PrepareError::new(PHASE, reason, Some(JobOutcome::Failed))
                    });
                }
                Err(error) if error.failure == Failure::Retry && retries < PREPARE_RETRIES => {
                    retries += 1;
                    sleep(RETRY * retries).await;
                }
                Err(error) => {
                    let reason = match error.failure {
                        Failure::Retry => "cannot fetch project public key",
                        Failure::Fenced => "project public key request fenced",
                        Failure::Outcome(_) => "dispatcher rejected project public key request",
                    };
                    return Err(PrepareError::rpc(PHASE, reason, error, retries));
                }
            }
        }
    }

    async fn publish_kube(
        &self,
        report: kube::Report,
        events: &mpsc::UnboundedSender<super::Event>,
    ) -> Disposition {
        let outcome = JobOutcome::try_from(report.outcome).unwrap_or(JobOutcome::Badhost);
        let files = crate::pod::metadata_paths(&self.root);
        self.publish_result(
            BuildResult {
                files,
                telemetry: report.telemetry.map(|sample| *sample),
                ..BuildResult::empty(outcome)
            },
            &report.files,
            events,
        )
        .await
    }

    async fn publish_result(
        &self,
        result: BuildResult,
        staged: &[ResultFile],
        events: &mpsc::UnboundedSender<super::Event>,
    ) -> Disposition {
        let kind = result.boot_failure.map_or(
            ResultKind::Outcome(result.outcome),
            ResultKind::ProjectBootFailure,
        );
        self.publish(
            kind,
            &result.files,
            staged,
            result.telemetry.as_ref(),
            events,
        )
        .await
    }

    async fn publish(
        &self,
        kind: ResultKind<'_>,
        files: &BTreeMap<String, PathBuf>,
        staged: &[ResultFile],
        telemetry: Option<&ResourceTelemetry>,
        events: &mpsc::UnboundedSender<super::Event>,
    ) -> Disposition {
        let mut state = Publication::new(kind);
        let mut cancel = self.cancel.clone();
        let mut manifest = Vec::new();
        let mut delay = RETRY;
        let mut warned_retry = false;
        let mut uncommitted = Uncommitted::local("discard");
        loop {
            state.step(Event::Cancel(*cancel.borrow_and_update()));
            let kind = match state.effect {
                Effect::Report(outcome, committed) => {
                    return Disposition::Finished(
                        outcome,
                        if committed { Ok(()) } else { Err(uncommitted) },
                    );
                }
                Effect::Commit(kind) | Effect::Stage(kind) => kind,
            };
            let action = match state.effect {
                Effect::Stage(_) => tokio::select! {
                    biased;
                    _ = cancel.changed() => continue,
                    result = upload::stage(self, kind, files, staged) => result.map(|files| {
                        manifest = files;
                        if kind.includes_outputs() {
                            manifest.extend_from_slice(staged);
                        }
                        Event::Staged
                    }),
                },
                Effect::Commit(_) => {
                    if let Some(podman) = &self.runtime.podman {
                        let podman = podman.clone();
                        let health = tokio::task::spawn_blocking(move || podman.check_workspace())
                            .await
                            .map_err(anyhow::Error::from)
                            .and_then(std::convert::identity);
                        if let Err(error) = health {
                            self.drain_host(
                                events,
                                DrainCause::with_error("podman_host_health", error),
                            );
                            return Disposition::not_committed(
                                JobOutcome::Badhost,
                                "podman_host_health",
                            );
                        }
                        match cancel.has_changed() {
                            Ok(true) => continue,
                            Err(_) => {
                                return Disposition::not_committed(JobOutcome::Failed, "fenced");
                            }
                            Ok(false) => {}
                        }
                    }
                    // Check cancellation at dispatch; never abort an issued commit.
                    upload::commit(self, kind, &manifest, telemetry)
                        .await
                        .map(|response| match response {
                            upload::Commit::Accepted => Event::Accepted,
                            upload::Commit::Mismatch { lease_id, count } => {
                                uncommitted = Uncommitted {
                                    mismatched_count: Some(count),
                                    ..Uncommitted::new("commit", "mismatch", Some(lease_id))
                                };
                                Event::Mismatch
                            }
                            upload::Commit::Fenced { lease_id } => {
                                uncommitted = Uncommitted::new("commit", "fenced", Some(lease_id));
                                Event::Fenced
                            }
                        })
                }
                Effect::Report(..) => unreachable!(),
            };
            match action {
                Ok(event) => {
                    state.step(event);
                    delay = RETRY;
                    warned_retry = false;
                }
                Err(upload::Problem { phase, rpc }) => match rpc.failure {
                    // W7: the lease, not an attempt count, bounds result retention.
                    // Each retry takes a fresh snapshot of both credentials.
                    Failure::Retry => {
                        if rpc.superseded {
                            tracing::debug!(
                                job_id = self.id,
                                attempt = self.attempt,
                                lease_id = lease_field(&rpc.lease_id),
                                phase,
                                reason = "superseded_rpc",
                                outcome = kind.outcome().as_str_name(),
                                "retrying job result after superseded RPC"
                            );
                        } else if !warned_retry {
                            tracing::warn!(
                                job_id = self.id,
                                attempt = self.attempt,
                                lease_id = lease_field(&rpc.lease_id),
                                phase,
                                outcome = kind.outcome().as_str_name(),
                                reason = "transient_failure",
                                grpc_code = rpc.grpc_code.map(field::debug),
                                "retrying job result after transient failure"
                            );
                            warned_retry = true;
                        }
                        tokio::select! {
                            _ = sleep(delay) => delay = (delay + RETRY).min(MAX_PUBLICATION_DELAY),
                            _ = cancel.changed() => delay = RETRY,
                        }
                    }
                    Failure::Outcome(failure) => {
                        return Disposition::Finished(
                            failure,
                            Err(Uncommitted::new(phase, "outcome", rpc.lease_id)),
                        );
                    }
                    Failure::Fenced => {
                        let mode = *cancel.borrow();
                        let cancelled = !kind.allowed(mode);
                        if cancelled {
                            state.step(Event::Cancel(mode));
                        } else {
                            state.step(Event::Fenced);
                        }
                        match state.effect {
                            Effect::Report(_, false) => {
                                uncommitted = Uncommitted::new(phase, "fenced", rpc.lease_id);
                            }
                            Effect::Stage(next) if cancelled => {
                                tracing::warn!(
                                    job_id = self.id,
                                    attempt = self.attempt,
                                    lease_id = lease_field(&rpc.lease_id),
                                    phase,
                                    reason = "fenced",
                                    outcome = next.outcome().as_str_name(),
                                    action = "cancel",
                                    "job result fencing reclassified by cancellation"
                                );
                            }
                            _ => {}
                        }
                    }
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeMap,
        fmt::Debug,
        io,
        sync::{Arc, Mutex},
    };

    use reqwest::StatusCode;
    use tracing::{
        Event, Metadata, Subscriber,
        field::{Field, Visit},
        instrument::WithSubscriber as _,
        span::{Attributes, Id, Record},
    };
    use ubs_proto::worker::v1::JobOutcome;
    use ubs_storage_client::worker::DataPlaneError;

    use super::{Mode, PrepareError};
    use crate::inputs::InputError;

    type Fields = BTreeMap<String, String>;

    struct Capture(Fields);

    impl Visit for Capture {
        fn record_str(&mut self, field: &Field, value: &str) {
            self.0.insert(field.name().into(), value.into());
        }

        fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
            self.0.insert(field.name().into(), format!("{value:?}"));
        }
    }

    #[derive(Clone, Default)]
    struct Warnings(Arc<Mutex<Vec<Fields>>>);

    impl Subscriber for Warnings {
        fn enabled(&self, metadata: &Metadata<'_>) -> bool {
            metadata.is_event()
                && metadata.target() == module_path!().trim_end_matches("::tests")
                && *metadata.level() == tracing::Level::WARN
        }

        fn event(&self, event: &Event<'_>) {
            let mut capture = Capture(Fields::new());
            event.record(&mut capture);
            self.0.lock().unwrap().push(capture.0);
        }

        fn new_span(&self, _: &Attributes<'_>) -> Id {
            unreachable!("subscriber only captures events")
        }

        fn record(&self, _: &Id, _: &Record<'_>) {}
        fn record_follows_from(&self, _: &Id, _: &Id) {}
        fn enter(&self, _: &Id) {}
        fn exit(&self, _: &Id) {}
    }

    #[tokio::test]
    async fn prepare_diagnostic_uses_only_safe_fields_in_both_logs() {
        const PRIVATE: &str =
            "https://user:secret-password@store/input?token=capability-sentinel\ninjected-line";
        let overflow = "pesign follow-up disk budget overflows";
        let md5 = "source file MD5 differs from the input manifest";
        let manifest = "duplicate source filename";
        let local_io = "local file I/O failed while staging build inputs";
        let disk = "insufficient local disk space for build inputs";
        let sha256 = "storage SHA-256 differs from the job manifest";
        let failed = JobOutcome::Failed;
        let badhost = JobOutcome::Badhost;
        for (mode, error, expected, reason, status) in [
            (
                Mode::Followup,
                InputError::Manifest(overflow),
                failed,
                overflow,
                None,
            ),
            (Mode::Followup, InputError::Manifest(md5), failed, md5, None),
            (
                Mode::Normal,
                InputError::Manifest(manifest),
                failed,
                manifest,
                None,
            ),
            (
                Mode::Followup,
                io::Error::new(io::ErrorKind::StorageFull, PRIVATE).into(),
                badhost,
                disk,
                None,
            ),
            (
                Mode::Normal,
                io::Error::other(PRIVATE).into(),
                badhost,
                local_io,
                None,
            ),
            (
                Mode::Followup,
                DataPlaneError::DigestMismatch.into(),
                badhost,
                sha256,
                None,
            ),
            (
                Mode::Normal,
                DataPlaneError::Forbidden.into(),
                failed,
                "storage access forbidden",
                Some(403),
            ),
            (
                Mode::Normal,
                DataPlaneError::NotFound.into(),
                failed,
                "storage object not found",
                Some(404),
            ),
            (
                Mode::Followup,
                DataPlaneError::TooLarge.into(),
                failed,
                "storage size limit exceeded",
                Some(413),
            ),
            (
                Mode::Normal,
                DataPlaneError::Status {
                    status: StatusCode::IM_A_TEAPOT,
                    retry_after: None,
                }
                .into(),
                failed,
                "storage request failed",
                Some(418),
            ),
        ] {
            let root = tempfile::tempdir().unwrap();
            let warnings = Warnings::default();
            let result = PrepareError::input(&error)
                .report(root.path(), 42, 2, mode)
                .with_subscriber(warnings.clone())
                .await;
            assert_eq!(result.ok().map(|result| result.outcome), Some(expected));
            let log = tokio::fs::read_to_string(root.path().join(".build.log"))
                .await
                .unwrap();
            let suffix = status.map_or_else(String::new, |code| format!(" (HTTP {code})"));
            assert_eq!(
                log,
                format!("\nubs-worker: input preparation failed: {reason}{suffix}\n")
            );

            let events = warnings.0.lock().unwrap();
            assert_eq!(events.len(), 1, "{events:?}");
            let fields = &events[0];
            assert_eq!(fields["job_id"], "42");
            assert_eq!(fields["attempt"], "2");
            assert_eq!(
                fields["mode"],
                if mode.is_followup() {
                    "followup"
                } else {
                    "normal"
                }
            );
            assert_eq!(fields["phase"], "input_staging");
            assert_eq!(fields["outcome"], expected.as_str_name());
            assert_eq!(fields["reason"], reason);
            assert_eq!(
                fields.get("http_status").map(String::as_str),
                status.map(|code| code.to_string()).as_deref()
            );
            for sentinel in [
                "secret-password",
                "?token=",
                "capability-sentinel",
                "injected-line",
            ] {
                assert!(!log.contains(sentinel), "{log}");
                assert!(
                    fields.values().all(|value| !value.contains(sentinel)),
                    "{fields:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn prepare_diagnostic_write_failure_maps_to_badhost_without_logging_path() {
        let root = tempfile::tempdir().unwrap();
        let warnings = Warnings::default();
        let result = PrepareError::input(&InputError::Manifest("duplicate source filename"))
            .report(&root.path().join("private-path"), 42, 2, Mode::Normal)
            .with_subscriber(warnings.clone())
            .await;
        assert_eq!(
            result.ok().map(|result| result.outcome),
            Some(JobOutcome::Badhost)
        );
        let events = warnings.0.lock().unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[1]["reason"], "cannot append build diagnostic");
        assert_eq!(events[1]["outcome"], JobOutcome::Badhost.as_str_name());
        assert!(
            events
                .iter()
                .flat_map(Fields::values)
                .all(|value| !value.contains("private-path"))
        );
    }
}
