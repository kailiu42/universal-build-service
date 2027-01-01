//! Same-incarnation execution of an already prepared Yocto build.

use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use tokio::{
    fs,
    io::AsyncWriteExt as _,
    sync::{mpsc, watch},
    time::{self, Instant},
};
use ubs_proto::worker::v1::{CancelMode, JobOutcome};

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

impl Controller {
    pub(crate) async fn execute_yocto(
        &self,
        job: &Job,
        payload: &YoctoPayload,
        image: &str,
        events: &mpsc::UnboundedSender<Event>,
    ) -> Result<Option<YoctoManifest>> {
        let current = job_name(job.id, job.attempt);
        let result = self.run_yocto(job, payload, image, events, &current).await;
        if let Err(error) = self.cancel_job(&job.root, &current).await {
            let _ = executor::note(&job.root, "Kubernetes Yocto cleanup was not confirmed").await;
            if let Err(error) = state::atomic(&job.root, state::QUARANTINE, b"") {
                tracing::warn!(job_id = job.id, %error, "cannot persist Kubernetes Yocto quarantine");
            }
            return Err(error);
        }
        let reason = match result {
            _ if *job.cancel.borrow() != CancelMode::Unspecified => {
                "Kubernetes Yocto execution cancelled".to_owned()
            }
            _ if job.current_lease().is_none() => {
                "Kubernetes Yocto lease no longer live".to_owned()
            }
            Ok(receipt) => {
                if receipt.outcome == i32::from(JobOutcome::Failed) {
                    let _ =
                        executor::note(&job.root, "Kubernetes Yocto build reported failed units")
                            .await;
                }
                // A successful log append is not a publication gate, but the
                // lease may have changed while writing the diagnostic.
                if live(job).is_ok() {
                    return Ok(Some(receipt));
                }
                "Kubernetes Yocto execution fenced before publication".to_owned()
            }
            Err(error) => error.to_string(),
        };
        let _ = executor::note(&job.root, &reason).await;
        Ok(None)
    }

    async fn run_yocto(
        &self,
        job: &Job,
        payload: &YoctoPayload,
        image: &str,
        events: &mpsc::UnboundedSender<Event>,
        current: &str,
    ) -> Result<YoctoManifest> {
        live(job)?;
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
        let began = Instant::now();
        // Complete all Kubernetes mutations before issuing foreground deletion,
        // even if cancellation or lease loss occurs during the API request.
        let object = self
            .create_job_with_layout(&job.root, &spec, layout, |cfg, spec| {
                live(job)?;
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
        live(job)?;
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
        let mut cancel = job.cancel.clone();
        loop {
            live(job)?;
            ensure!(
                began.elapsed() < timeout,
                "Kubernetes Yocto build timed out"
            );
            let (pod_object, status) = match self.observe_job(&job.root, &object, PHASES).await? {
                Observation::Missing => bail!("Kubernetes Yocto Job or Pod disappeared"),
                Observation::DeadlineExceeded => bail!("Kubernetes Yocto build timed out"),
                Observation::WaitingForPod => {
                    check_wait(
                        &mut wait_since,
                        SCHEDULE_SECONDS,
                        "Kubernetes Yocto Job did not create a Pod",
                    )?;
                    pause(&mut cancel).await;
                    continue;
                }
                Observation::Pod(pod, status) => (pod, status),
            };
            let pod_name = name(&pod_object)?;
            layout.validate_images(&pod_object["spec"], &self.cfg.image)?;
            let fetch = phase_state(&pod_object, PHASES, FETCH);
            let build = phase_state(&pod_object, PHASES, BUILD);
            let transfer = phase_state(&pod_object, PHASES, TRANSFER);
            ensure!(
                fetch.exit_code != Some(pod::PHASE_FENCED_EXIT_CODE)
                    && transfer.exit_code != Some(pod::PHASE_FENCED_EXIT_CODE),
                "Kubernetes Yocto attempt was fenced by storage"
            );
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
            live(job)?;
            match status.outcome {
                Outcome::Succeeded => {
                    ensure!(
                        [fetch.exit_code, build.exit_code, transfer.exit_code] == [Some(0); 3],
                        "Kubernetes Yocto Pod succeeded without three completed phases"
                    );
                    let receipt = self.yocto_receipt(pod_name).await?;
                    // Log requests identify a Pod by name. Check the recorded
                    // UID again after consuming its receipt.
                    ensure!(
                        matches!(
                            self.observe_job(&job.root, &object, PHASES).await?,
                            Observation::Pod(observed, state)
                                if state.outcome == Outcome::Succeeded
                                    && uid(&observed)? == uid(&pod_object)?
                        ),
                        "Kubernetes Yocto Pod identity or status changed after transfer"
                    );
                    live(job)?;
                    return Ok(receipt);
                }
                Outcome::Unschedulable => check_wait(
                    &mut wait_since,
                    SCHEDULE_SECONDS,
                    "Kubernetes Yocto Pod could not be scheduled",
                )?,
                Outcome::ImagePull => check_wait(
                    &mut pull_since,
                    PULL_SECONDS,
                    "Kubernetes Yocto image could not be pulled",
                )?,
                Outcome::Running => {}
                outcome => bail!("{}", failure_reason(outcome, &pod_object)),
            }
            if status.outcome != Outcome::Unschedulable {
                wait_since = None;
            }
            if status.outcome != Outcome::ImagePull {
                pull_since = None;
            }
            let ticket = job.cap.borrow().clone();
            if projected.as_ref().is_none_or(|(previous, enabled)| {
                previous != &ticket || *enabled != transfer.started
            }) {
                match self
                    .project(job, current, owner, &ticket, transfer.started)
                    .await
                {
                    Ok(true) => projected = Some((ticket, transfer.started)),
                    Ok(false) | Err(Failure::Retry) => {}
                    Err(Failure::Fenced) => bail!("Kubernetes Yocto ticket projection was fenced"),
                    Err(Failure::Outcome(_)) => {
                        bail!("could not project Kubernetes Yocto attempt ticket")
                    }
                }
            }
            pause(&mut cancel).await;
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

fn live(job: &Job) -> Result<()> {
    ensure!(
        *job.cancel.borrow() == CancelMode::Unspecified,
        "Kubernetes Yocto execution cancelled"
    );
    ensure!(
        job.current_lease().is_some(),
        "Kubernetes Yocto lease no longer live"
    );
    Ok(())
}

fn check_wait(since: &mut Option<Instant>, seconds: u64, reason: &'static str) -> Result<()> {
    ensure!(
        since.get_or_insert_with(Instant::now).elapsed() < Duration::from_secs(seconds),
        "{reason}"
    );
    Ok(())
}

async fn pause(cancel: &mut watch::Receiver<CancelMode>) {
    tokio::select! {
        _ = time::sleep(POLL) => {}
        Ok(_) = cancel.wait_for(|mode| *mode != CancelMode::Unspecified) => {}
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
