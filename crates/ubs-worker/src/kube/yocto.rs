//! Same-incarnation execution of an already prepared Yocto build.

use std::time::Duration;

use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use tokio::{
    fs,
    io::AsyncWriteExt as _,
    sync::{mpsc, watch},
    time::{self, Instant},
};
use ubs_proto::worker::v1::{CancelMode, JobOutcome, ResourceTelemetry};

use crate::{
    executor,
    pod::{self, YoctoManifest, YoctoPayload},
    slot::{Event, Failure, Job},
};

use super::{
    Controller, JobLayout, JobSpec, Observation, Outcome, POLL,
    execution::{PULL_SECONDS, SCHEDULE_SECONDS, SNAPSHOT_TIMEOUT},
    has_owner, job_name, manifest, name, phase_state, state, uid,
};

const PHASES: &[&str] = &["fetch", "build", "transfer"];
const FETCH: usize = 0;
const BUILD: usize = 1;
const TRANSFER: usize = 2;

#[derive(Debug)]
pub(crate) enum YoctoCompletion {
    Unschedulable,
    Discard,
    Quarantined(anyhow::Error),
    Report {
        outcome: JobOutcome,
        receipt: Option<YoctoManifest>,
        telemetry: Option<Box<ResourceTelemetry>>,
    },
}

impl YoctoCompletion {
    fn report(outcome: JobOutcome) -> Self {
        Self::Report {
            outcome,
            receipt: None,
            telemetry: None,
        }
    }
}

#[derive(Default)]
struct Lease {
    deadline: Option<Instant>,
}

impl Lease {
    fn expired(&mut self, job: &Job) -> bool {
        if let Some(connection) = job.lease_connection() {
            self.deadline = Some(connection.deadline);
        }
        self.deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
    }

    fn stop(&mut self, job: &Job) -> Option<YoctoCompletion> {
        if self.expired(job) {
            return Some(YoctoCompletion::Discard);
        }
        match *job.cancel.borrow() {
            CancelMode::Unspecified => None,
            CancelMode::Discard => Some(YoctoCompletion::Discard),
            CancelMode::Kill => Some(YoctoCompletion::report(JobOutcome::Failed)),
            CancelMode::Badhost => Some(YoctoCompletion::report(JobOutcome::Badhost)),
        }
    }
}

impl Controller {
    pub(crate) async fn execute_yocto(
        &self,
        job: &Job,
        payload: &YoctoPayload,
        image: &str,
        events: &mpsc::UnboundedSender<Event>,
    ) -> YoctoCompletion {
        self.execute_yocto_with_clock(job, payload, image, events, Instant::now, POLL)
            .await
    }

    pub(super) async fn execute_yocto_with_clock(
        &self,
        job: &Job,
        payload: &YoctoPayload,
        image: &str,
        events: &mpsc::UnboundedSender<Event>,
        clock: impl Fn() -> Instant + Send + Sync,
        poll_interval: Duration,
    ) -> YoctoCompletion {
        let current = job_name(job.id, job.attempt);
        let mut lease = Lease::default();
        let mut result = match self
            .run_yocto(
                job,
                payload,
                image,
                events,
                &current,
                &mut lease,
                &clock,
                poll_interval,
            )
            .await
        {
            Ok(result) => result,
            Err(error) => {
                let _ = executor::note(&job.root, &format!("{error:#}")).await;
                YoctoCompletion::report(JobOutcome::Badhost)
            }
        };
        let retirement = (!matches!(result, YoctoCompletion::Discard))
            .then(|| self.retire_yocto((job.slot, job.id, job.attempt)));
        let cleanup = self.cancel_job(&job.root, &current).await;
        drop(retirement);
        if let Err(error) = cleanup {
            let _ = executor::note(&job.root, "Kubernetes Yocto cleanup was not confirmed").await;
            if let Err(error) = state::atomic(&job.root, state::QUARANTINE, b"") {
                tracing::warn!(job_id = job.id, %error, "cannot persist Kubernetes Yocto quarantine");
            }
            return YoctoCompletion::Quarantined(error);
        }
        // Cleanup may finish while the dispatcher is disconnected. Receipts
        // only exist in this incarnation; wait for a live session, not a new
        // Pod or a second transfer. Staging is scoped to the attempt.
        let mut cancel = job.cancel.clone();
        loop {
            if let Some(stopped) = lease.stop(job)
                && !matches!(result, YoctoCompletion::Discard)
            {
                result = stopped;
            }
            if matches!(result, YoctoCompletion::Discard) {
                return result;
            }
            if job
                .lease_connection()
                .is_some_and(|connection| Instant::now() < connection.deadline)
            {
                return result;
            }
            // A terminal cancel can still commit logs, but only when connected.
            pause(&mut cancel, poll_interval).await;
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "execution inputs and observation timing"
    )]
    async fn run_yocto(
        &self,
        job: &Job,
        payload: &YoctoPayload,
        image: &str,
        events: &mpsc::UnboundedSender<Event>,
        current: &str,
        lease: &mut Lease,
        clock: &impl Fn() -> Instant,
        poll_interval: Duration,
    ) -> Result<YoctoCompletion> {
        let mut cancel = job.cancel.clone();
        loop {
            if let Some(stopped) = lease.stop(job) {
                return Ok(stopped);
            }
            if job.current_lease().is_some() {
                break;
            }
            pause(&mut cancel, poll_interval).await;
        }
        ensure!(
            state::JobIdentity::load(&job.root)?.is_none(),
            "Kubernetes Yocto execution cannot reuse a recorded Job"
        );
        let grant = job
            .grant
            .as_ref()
            .context("missing Kubernetes Yocto grant")?;
        let charged = grant
            .charged
            .context("missing Kubernetes Yocto charged resources")?;
        ensure!(
            (payload.job_id, payload.attempt) == (job.id, job.attempt)
                && payload.disk_bytes == charged.disk_bytes
                && payload.input_bytes == self.cfg.input_bytes()
                && payload.output_bytes == self.cfg.output_bytes(),
            "Kubernetes Yocto input does not match its assignment and storage budgets"
        );
        let input = STANDARD.encode(payload.encode().context("invalid Kubernetes Yocto input")?);
        let disk_bytes = charged
            .disk_bytes
            .checked_add(self.cfg.disk_overhead_bytes())
            .filter(|bytes| i64::try_from(*bytes).is_ok())
            .context("Kubernetes Yocto storage grant exceeds a signed byte quantity")?;
        let scratch_bytes = payload
            .output_bytes
            .saturating_add(payload.log_bytes)
            .saturating_add(payload.cache_object_bytes.min(charged.disk_bytes))
            .max(payload.input_bytes)
            .min(disk_bytes);
        let timeout = job.runtime.config.build.timeout;
        let spec = JobSpec {
            name: current,
            image: &self.cfg.image,
            phases: &[],
            temporary_volumes: &[],
            charged_cpu_millis: charged.cpu_millis,
            cpu_limit_millis: grant.cpu_limit_millis,
            memory_bytes: charged.memory_bytes,
            disk_bytes,
            deadline_seconds: timeout.as_secs().max(1),
        };
        let layout = JobLayout::Yocto { executor: image };
        let began = clock();
        // Complete all Kubernetes mutations before issuing foreground deletion,
        // even if cancellation or lease loss occurs during the API request.
        let object = self
            .create_job_with_layout(&job.root, &spec, layout, |cfg, spec| {
                Ok(manifest::yocto_job(
                    cfg,
                    spec,
                    image,
                    charged.disk_bytes,
                    scratch_bytes,
                ))
            })
            .await
            .context("could not create Kubernetes Yocto Job")?;
        let owner = uid(&object)?;
        layout.validate_images(&object["spec"]["template"]["spec"], &self.cfg.image)?;
        let config = self
            .companion(
                "configmaps",
                current,
                owner,
                "ConfigMap",
                "binaryData",
                json!({"input.gz": input}),
            )
            .await
            .context("could not project Kubernetes Yocto input")?;
        ensure!(
            has_owner(&config, owner)
                && config["immutable"] == true
                && config["binaryData"]["input.gz"] == input,
            "Kubernetes Yocto input does not match its immutable Job companion"
        );
        let mut started = false;
        let mut logged = false;
        let mut wait_since = None;
        let mut pull_since = None;
        let mut projected = None;
        loop {
            if let Some(stopped) = lease.stop(job) {
                return Ok(stopped);
            }
            let now = clock();
            if now.duration_since(began) >= timeout {
                return Ok(report_failure(job, Outcome::DeadlineExceeded, &Value::Null).await);
            }
            let (pod_object, status) = match self.observe_job(&job.root, &object, PHASES).await? {
                Observation::Missing => anyhow::bail!("Kubernetes Yocto Job or Pod disappeared"),
                Observation::DeadlineExceeded => {
                    return Ok(report_failure(job, Outcome::DeadlineExceeded, &Value::Null).await);
                }
                Observation::WaitingForPod => {
                    pull_since = None;
                    ensure!(
                        !wait_elapsed(&mut wait_since, now, SCHEDULE_SECONDS),
                        "Kubernetes Yocto Job did not create a Pod"
                    );
                    pause(&mut cancel, poll_interval).await;
                    continue;
                }
                Observation::Pod(pod, status) => (pod, status),
            };
            let pod_name = name(&pod_object)?;
            layout.validate_images(&pod_object["spec"], &self.cfg.image)?;
            let fetch = phase_state(&pod_object, PHASES, FETCH);
            let build = phase_state(&pod_object, PHASES, BUILD);
            let transfer = phase_state(&pod_object, PHASES, TRANSFER);
            if [fetch.exit_code, transfer.exit_code].contains(&Some(pod::PHASE_FENCED_EXIT_CODE)) {
                let _ = executor::note(&job.root, "Kubernetes Yocto attempt was fenced by storage")
                    .await;
                return Ok(YoctoCompletion::Discard);
            }
            if status.scheduled && !started {
                started = true;
                let _ = events.send(Event::Started(job.slot, job.id, job.attempt));
            }
            if !logged
                && (build.terminated
                    || transfer.started
                    || build.started && status.outcome != Outcome::Running)
            {
                logged = true;
                if let Err(error) = self.yocto_build_log(job, pod_name, payload.log_bytes).await {
                    tracing::warn!(job_id = job.id, %error, "could not read Kubernetes Yocto build log");
                }
            }
            if let Some(stopped) = lease.stop(job) {
                return Ok(stopped);
            }
            match status.outcome {
                Outcome::Succeeded => {
                    ensure!(
                        [fetch.exit_code, build.exit_code, transfer.exit_code] == [Some(0); 3],
                        "Kubernetes Yocto Pod succeeded without three completed phases"
                    );
                    let receipt = self.yocto_receipt(pod_name).await?;
                    // Log requests identify a Pod by name. Check the recorded
                    // UID again after consuming its receipt.
                    if !matches!(
                        self.observe_job(&job.root, &object, PHASES).await?,
                        Observation::Pod(observed, state)
                            if state.outcome == Outcome::Succeeded
                                && uid(&observed)? == uid(&pod_object)?
                    ) {
                        return Ok(YoctoCompletion::Discard);
                    }
                    let outcome = JobOutcome::try_from(receipt.outcome)?;
                    if outcome == JobOutcome::Failed {
                        let _ = executor::note(
                            &job.root,
                            "Kubernetes Yocto build reported failed units",
                        )
                        .await;
                    }
                    return Ok(YoctoCompletion::Report {
                        outcome,
                        receipt: Some(receipt),
                        telemetry: None,
                    });
                }
                Outcome::Unschedulable => {
                    if wait_elapsed(&mut wait_since, now, SCHEDULE_SECONDS) {
                        let _ = executor::note(
                            &job.root,
                            "Kubernetes Yocto Pod could not be scheduled",
                        )
                        .await;
                        return Ok(if started {
                            YoctoCompletion::report(JobOutcome::Badhost)
                        } else {
                            YoctoCompletion::Unschedulable
                        });
                    }
                }
                Outcome::ImagePull => {
                    if wait_elapsed(&mut pull_since, now, PULL_SECONDS) {
                        let _ =
                            executor::note(&job.root, "Kubernetes Yocto image could not be pulled")
                                .await;
                        return Ok(YoctoCompletion::report(JobOutcome::Badhost));
                    }
                }
                Outcome::Running => {}
                outcome => return Ok(report_failure(job, outcome, &pod_object).await),
            }
            if status.outcome != Outcome::Unschedulable {
                wait_since = None;
            }
            if status.outcome != Outcome::ImagePull {
                pull_since = None;
            }
            if let Some(connection) = job.current_lease() {
                let projection = (connection.id, job.cap.borrow().clone(), transfer.started);
                if projected.as_ref() != Some(&projection) {
                    let mut changes = job.lease_changes();
                    let authorization = tokio::select! {
                        biased;
                        // Only authorization can be interrupted. Once a Kubernetes
                        // write starts it must finish before foreground deletion.
                        _ = changes.wait_for(|active| *active != Some(connection)) => Err(Failure::Retry),
                        response = Self::authorize_projection(job) => response,
                    };
                    let applied = match authorization {
                        Ok(upload) if job.current_lease() == Some(connection) => {
                            self.write_projection(
                                job,
                                current,
                                owner,
                                &projection.1,
                                upload,
                                transfer.started,
                            )
                            .await
                        }
                        Ok(_) => Ok(false),
                        Err(error) => Err(error),
                    };
                    match applied {
                        Ok(true) => projected = Some(projection),
                        Ok(false) | Err(Failure::Retry) => {}
                        Err(Failure::Fenced) => {
                            if let Some(stopped) = lease.stop(job) {
                                return Ok(stopped);
                            }
                            if job.current_lease().is_some() {
                                let _ = executor::note(
                                    &job.root,
                                    "Kubernetes Yocto ticket projection was fenced",
                                )
                                .await;
                                return Ok(YoctoCompletion::Discard);
                            }
                        }
                        Err(Failure::Outcome(outcome)) => {
                            let _ = executor::note(
                                &job.root,
                                "could not project Kubernetes Yocto attempt ticket",
                            )
                            .await;
                            return Ok(YoctoCompletion::report(outcome));
                        }
                    }
                }
            }
            pause(&mut cancel, poll_interval).await;
        }
    }

    async fn yocto_receipt(&self, pod_name: &str) -> Result<YoctoManifest> {
        time::timeout(SNAPSHOT_TIMEOUT, async {
            let mut logs = self
                .client
                .snapshot_pod_logs(&self.cfg.namespace, pod_name, "transfer")
                .await?;
            let mut report = Vec::new();
            while let Some(chunk) = logs.chunk().await? {
                let bytes = chunk.as_ref();
                ensure!(
                    report.len().saturating_add(bytes.len()) <= pod::MAX_YOCTO_MANIFEST_BYTES,
                    "oversized Kubernetes Yocto artifact receipt"
                );
                report.extend_from_slice(bytes);
            }
            YoctoManifest::parse_logs(&report)
                .context("missing or malformed Kubernetes Yocto artifact receipt")
        })
        .await
        .context("timed out reading Kubernetes Yocto artifact receipt")?
    }

    async fn yocto_build_log(&self, job: &Job, pod_name: &str, mut remaining: u64) -> Result<()> {
        time::timeout(SNAPSHOT_TIMEOUT, async {
            let mut logs = self
                .client
                .snapshot_pod_logs(&self.cfg.namespace, pod_name, "build")
                .await?;
            let mut local = fs::OpenOptions::new()
                .append(true)
                .open(job.root.join(".build.log"))
                .await?;
            while remaining > 0 {
                let Some(chunk) = logs.chunk().await? else {
                    break;
                };
                let bytes = chunk.as_ref();
                let take = bytes
                    .len()
                    .min(usize::try_from(remaining).unwrap_or(usize::MAX));
                local.write_all(&bytes[..take]).await?;
                remaining -= take as u64;
            }
            local.sync_data().await?;
            Ok(())
        })
        .await
        .context("timed out reading Kubernetes Yocto build log")?
    }
}

fn wait_elapsed(since: &mut Option<Instant>, now: Instant, seconds: u64) -> bool {
    now.duration_since(*since.get_or_insert(now)) >= Duration::from_secs(seconds)
}

async fn pause(cancel: &mut watch::Receiver<CancelMode>, interval: Duration) {
    tokio::select! {
        _ = time::sleep(interval) => {}
        Ok(()) = cancel.changed() => {}
    }
}

async fn report_failure(job: &Job, failure: Outcome, pod: &Value) -> YoctoCompletion {
    let (outcome, telemetry) = match failure {
        Outcome::OomKilled { phase: BUILD } => (
            JobOutcome::Failed,
            Some(Box::new(ResourceTelemetry {
                oom_kills: Some(1),
                ..Default::default()
            })),
        ),
        Outcome::DiskLimit => (
            JobOutcome::Failed,
            Some(Box::new(ResourceTelemetry {
                disk_evictions: Some(1),
                ..Default::default()
            })),
        ),
        Outcome::DeadlineExceeded
        | Outcome::Exited {
            phase: FETCH | TRANSFER,
            code: pod::PHASE_FAILED_EXIT_CODE,
        } => (JobOutcome::Failed, None),
        _ => (JobOutcome::Badhost, None),
    };
    let _ = executor::note(&job.root, failure_reason(failure, pod)).await;
    YoctoCompletion::Report {
        outcome,
        receipt: None,
        telemetry,
    }
}

fn failure_reason(outcome: Outcome, pod: &Value) -> &'static str {
    match outcome {
        Outcome::DeadlineExceeded => "Kubernetes Yocto build timed out",
        Outcome::DiskLimit => {
            "Kubernetes Yocto Pod evicted for exceeding its ephemeral storage budget"
        }
        Outcome::NodeFailure if pod["status"]["reason"] == "Evicted" => {
            "Kubernetes Yocto Pod evicted by its node"
        }
        Outcome::NodeFailure => "Kubernetes Yocto node failed; a retry requires a new attempt",
        Outcome::Exited { phase: FETCH, .. } | Outcome::OomKilled { phase: FETCH } => {
            "Kubernetes Yocto fetch phase failed"
        }
        Outcome::Exited { phase: BUILD, .. } => {
            "Kubernetes Yocto build phase did not produce a complete report"
        }
        Outcome::OomKilled { phase: BUILD } => "Kubernetes Yocto build exceeded its memory budget",
        Outcome::Exited {
            phase: TRANSFER,
            code: pod::YOCTO_MALFORMED_REPORT_EXIT_CODE,
        } => "Kubernetes Yocto transfer rejected a malformed build report",
        Outcome::Exited {
            phase: TRANSFER, ..
        }
        | Outcome::OomKilled { phase: TRANSFER } => {
            "Kubernetes Yocto transfer phase failed before issuing a complete receipt"
        }
        _ => "Kubernetes Yocto workload failed",
    }
}
