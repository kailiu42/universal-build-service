//! Same-incarnation execution of an already prepared Yocto build.

use std::{
    future::Future, io::SeekFrom, os::unix::fs::MetadataExt as _, path::Path, pin::Pin,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use rustix::fs::OFlags;
use serde_json::{Value, json};
use tokio::{
    fs,
    io::{AsyncReadExt as _, AsyncSeekExt as _, AsyncWriteExt as _},
    sync::{mpsc, watch},
    time::{self, Instant},
};
use ubs_builder::log_phase::{Label, Phase, Span};
use ubs_kube::PodLogs;
use ubs_proto::worker::v1::{CancelMode, JobOutcome, ResourceTelemetry};

use crate::{
    executor,
    pod::{self, YoctoManifest, YoctoPayload},
    slot::{Event, Failure, Job},
};

use super::{
    Controller, JobLayout, JobSpec, Observation, Outcome, POLL,
    execution::{PULL_SECONDS, SCHEDULE_SECONDS, SNAPSHOT_TIMEOUT},
    has_owner, job_name, manifest,
    monitor::{PhaseState, container_measurements},
    name, phase_state, state, uid,
};

const PHASES: &[&str] = &["fetch", "build", "transfer"];
const FETCH: usize = 0;
const BUILD: usize = 1;
const TRANSFER: usize = 2;
const FOLLOW_DRAIN: Duration = Duration::from_millis(250);

const fn label(phase: Phase, message: &'static str) -> Label {
    Label {
        phase,
        source: "ubs-worker",
        format: "yocto",
        provider: Some("kubernetes"),
        command: None,
        message,
    }
}

struct ObservedPhase {
    label: Label,
    open: Option<Span>,
    ended: bool,
}

impl ObservedPhase {
    const fn new(label: Label) -> Self {
        Self {
            label,
            open: None,
            ended: false,
        }
    }

    fn observe(&mut self, pod: &Value, index: usize, state: &PhaseState) -> [Option<String>; 2] {
        if !state.started || self.ended {
            return [None, None];
        }
        let start = if self.open.is_none() {
            let (span, record) = self.label.start();
            self.open = Some(span);
            Some(record)
        } else {
            None
        };
        let end = state.terminated.then(|| {
            self.open = None;
            self.ended = true;
            let (duration, signal) = container_measurements(pod, PHASES, index);
            self.label.finish_after(
                state.exit_code == Some(0),
                duration,
                state.exit_code,
                signal,
            )
        });
        [start, end]
    }

    fn interrupted(&mut self) -> Option<String> {
        self.open.take().map(|span| span.finish(false, None, None))
    }
}

struct LogTarget {
    job: String,
    owner: String,
    pod: String,
    uid: String,
    build_seen: bool,
}

type OpenFollow<'a> = Pin<Box<dyn Future<Output = Result<PodLogs, ubs_kube::Error>> + Send + 'a>>;

struct YoctoLogs<'a> {
    target: Option<LogTarget>,
    opening: Option<OpenFollow<'a>>,
    stream: Option<PodLogs>,
    file: Option<fs::File>,
    remaining: u64,
    start: u64,
    written: u64,
    replay: u64,
    live: bool,
    follow_gap: bool,
    // Keep worker notes out of the contiguous byte range used for replay.
    diagnostic: Option<&'static str>,
    provider: Option<Span>,
    fetch: ObservedPhase,
    fetch_logged: bool,
    transfer: ObservedPhase,
    transfer_records: [Option<String>; 2],
}

impl<'a> YoctoLogs<'a> {
    fn new(limit: u64) -> Self {
        Self {
            target: None,
            opening: None,
            stream: None,
            file: None,
            remaining: limit,
            start: 0,
            written: 0,
            replay: 0,
            live: false,
            follow_gap: false,
            diagnostic: None,
            provider: None,
            fetch: ObservedPhase::new(label(Phase::InputsFetch, "Fetch and verify Yocto inputs")),
            fetch_logged: false,
            transfer: ObservedPhase::new(label(
                Phase::ArtifactsCollect,
                "Verify and stage Yocto artifacts",
            )),
            transfer_records: [None, None],
        }
    }

    fn invalidate(&mut self) {
        self.target = None;
        self.opening = None;
    }

    async fn open_file(&mut self, root: &Path) -> Result<()> {
        if self.file.is_none() {
            let file = fs::OpenOptions::new()
                .read(true)
                .append(true)
                .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
                .open(root.join(".build.log"))
                .await?;
            let metadata = file.metadata().await?;
            ensure!(
                metadata.is_file() && metadata.nlink() == 1,
                "unsafe Kubernetes Yocto build logfile"
            );
            self.start = metadata.len();
            self.remaining = self.remaining.saturating_sub(self.start);
            self.file = Some(file);
        }
        Ok(())
    }

    async fn write_records(&mut self, job: &Job, records: &[&str], prefix: bool) -> bool {
        let bytes = records.iter().map(|line| line.len() as u64).sum::<u64>();
        let result = async {
            if self.remaining < bytes || (prefix && self.written != 0) {
                return Ok(false);
            }
            self.open_file(&job.root).await?;
            if self.remaining < bytes {
                return Ok(false);
            }
            let file = self.file.as_mut().context("missing Yocto log file")?;
            for record in records {
                file.write_all(record.as_bytes()).await?;
            }
            file.flush().await?;
            self.remaining -= bytes;
            if prefix {
                self.start += bytes;
            }
            Ok::<_, anyhow::Error>(true)
        }
        .await;
        match result {
            Ok(written) => written,
            Err(error) => {
                tracing::warn!(job_id = job.id, %error, "could not append Kubernetes Yocto phase");
                self.remaining = 0;
                false
            }
        }
    }

    async fn provider_start(&mut self, job: &Job) {
        let (span, record) =
            label(Phase::ProviderPrepare, "Start the Kubernetes Yocto Pod").start();
        if self.write_records(job, &[&record], true).await {
            self.provider = Some(span);
        }
    }

    async fn provider_end(&mut self, job: &Job, success: bool) {
        if let Some(span) = self.provider.take() {
            let record = span.finish(success, None, None);
            self.write_records(job, &[&record], true).await;
        }
    }

    async fn observe_phases(
        &mut self,
        job: &Job,
        pod: &Value,
        fetch: &PhaseState,
        (build, transfer): (&PhaseState, &PhaseState),
    ) {
        if fetch.started || build.started || transfer.started {
            self.provider_end(job, true).await;
        }
        let [start, end] = self.fetch.observe(pod, FETCH, fetch);
        if let Some(record) = start {
            self.fetch_logged = self.write_records(job, &[&record], true).await;
        }
        if self.fetch_logged
            && let Some(record) = end
        {
            self.write_records(job, &[&record], true).await;
        }
        let [start, end] = self.transfer.observe(pod, TRANSFER, transfer);
        if start.is_some() {
            self.transfer_records[0] = start;
        }
        if end.is_some() {
            self.transfer_records[1] = end;
        }
    }

    // Each new response starts at the oldest available byte, which need not
    // be byte zero after CRI rotation. Only skip bytes we can match exactly.
    async fn append(&mut self, mut bytes: &[u8]) -> Result<bool> {
        let Some(file) = &mut self.file else {
            anyhow::bail!("Kubernetes Yocto build log is not open");
        };
        if self.replay < self.written {
            file.seek(SeekFrom::Start(self.start + self.replay)).await?;
            let mut previous = [0; 4096];
            while self.replay < self.written && !bytes.is_empty() {
                let take = bytes
                    .len()
                    .min(previous.len())
                    .min(usize::try_from(self.written - self.replay).unwrap_or(usize::MAX));
                file.read_exact(&mut previous[..take]).await?;
                if previous[..take] != bytes[..take] {
                    return Ok(false);
                }
                self.replay += take as u64;
                bytes = &bytes[take..];
            }
        }
        let take = bytes
            .len()
            .min(usize::try_from(self.remaining).unwrap_or(usize::MAX));
        if take > 0 {
            file.write_all(&bytes[..take]).await?;
            file.flush().await?;
            self.remaining -= take as u64;
            self.written += take as u64;
            self.replay += take as u64;
        }
        Ok(true)
    }

    async fn follow_until<F: Future>(
        &mut self,
        controller: &'a Controller,
        job: &Job,
        wait: F,
    ) -> F::Output {
        // Race only the HTTP reads against control work, never a file write.
        // Keep any in-flight open or body stream for the next polling turn.
        tokio::pin!(wait);
        let completed = match self.follow(controller, job, wait.as_mut()).await {
            Ok(completed) => completed,
            Err(error) => {
                tracing::warn!(job_id = job.id, %error, "could not append Kubernetes Yocto build log");
                self.remaining = 0;
                None
            }
        };
        if self.remaining == 0 {
            self.stream = None;
            self.opening = None;
        }
        match completed {
            Some(value) => value,
            None => wait.await,
        }
    }

    async fn follow<F: Future>(
        &mut self,
        controller: &'a Controller,
        job: &Job,
        mut wait: Pin<&mut F>,
    ) -> Result<Option<F::Output>> {
        let Some(target) = &self.target else {
            return Ok(None);
        };
        if self.follow_gap || self.remaining == 0 {
            return Ok(None);
        }
        if self.stream.is_none() && self.opening.is_none() {
            if !self.live {
                return Ok(None);
            }
            let pod = target.pod.clone();
            self.opening = Some(Box::pin(async move {
                controller
                    .client
                    .follow_pod_logs(&controller.cfg.namespace, &pod, "build")
                    .await
            }));
        }
        self.open_file(&job.root).await?;
        if self.remaining == 0 {
            return Ok(None);
        }
        if let Some(opening) = &mut self.opening {
            let response = tokio::select! {
                biased;
                value = &mut wait => return Ok(Some(value)),
                response = opening => response,
            };
            self.opening = None;
            self.stream = response.ok();
            self.replay = 0;
        }
        while self.remaining > 0 {
            let Some(stream) = &mut self.stream else {
                break;
            };
            let chunk = tokio::select! {
                biased;
                value = &mut wait => return Ok(Some(value)),
                chunk = stream.chunk() => chunk,
            };
            let Ok(Some(chunk)) = chunk else {
                self.stream = None;
                break;
            };
            if !self.append(chunk.as_ref()).await? {
                tracing::warn!(
                    job_id = job.id,
                    "Kubernetes Yocto follow log has a gap after replay"
                );
                self.stream = None;
                self.follow_gap = true;
                break;
            }
        }
        Ok(None)
    }

    async fn finish(&mut self, controller: &Controller, job: &Job) {
        self.provider_end(job, false).await;
        if self.fetch_logged
            && let Some(record) = self.fetch.interrupted()
        {
            self.write_records(job, &[&record], true).await;
        }
        if let Err(error) = self.finish_inner(controller, job).await {
            tracing::warn!(job_id = job.id, %error, "could not finish Kubernetes Yocto build log");
        }
        // These controller records are not part of the build-container stream.
        // Append after its last replay so neither offsets nor ordering change.
        let [start, end] = std::mem::take(&mut self.transfer_records);
        if let (Some(start), Some(end)) = (start, end.or_else(|| self.transfer.interrupted())) {
            self.write_records(job, &[&start, &end], false).await;
        }
        if let Some(file) = &self.file
            && let Err(error) = file.sync_data().await
        {
            tracing::warn!(job_id = job.id, %error, "could not sync Kubernetes Yocto build log");
        }
    }

    async fn finish_inner(&mut self, controller: &Controller, job: &Job) -> Result<()> {
        self.opening = None;
        let stream = self.stream.take();
        let target = self.target.take();
        if self.remaining == 0 || (stream.is_none() && target.is_none()) {
            return Ok(());
        }
        self.open_file(&job.root).await?;
        if let Some(stream) = stream {
            self.drain(stream, Instant::now() + FOLLOW_DRAIN, job.id)
                .await?;
        }
        if self.remaining == 0 {
            return Ok(());
        }
        let Some(target) = target else {
            return Ok(());
        };
        let deadline = Instant::now() + SNAPSHOT_TIMEOUT;
        let snapshot = time::timeout_at(deadline, async {
            if !controller.yocto_log_target_is_current(&target).await? {
                return Ok::<_, anyhow::Error>(None);
            }
            Ok(Some(
                controller
                    .client
                    .snapshot_pod_logs(&controller.cfg.namespace, &target.pod, "build")
                    .await?,
            ))
        })
        .await
        .context("timed out opening Kubernetes Yocto build log snapshot")??;
        if let Some(stream) = snapshot {
            self.replay = 0;
            self.drain(stream, deadline, job.id).await?;
        }
        Ok(())
    }

    async fn drain(&mut self, mut stream: PodLogs, deadline: Instant, job_id: u64) -> Result<()> {
        while self.remaining > 0 && Instant::now() < deadline {
            let chunk = match time::timeout_at(deadline, stream.chunk()).await {
                Ok(Ok(Some(chunk))) => chunk,
                Ok(Ok(None)) | Err(_) => break,
                Ok(Err(error)) => {
                    tracing::warn!(job_id, %error, "could not read Kubernetes Yocto build log");
                    break;
                }
            };
            if !self.append(chunk.as_ref()).await? {
                tracing::warn!(job_id, "Kubernetes Yocto build log has a gap after replay");
                break;
            }
        }
        Ok(())
    }
}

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
        let mut logs = YoctoLogs::new(payload.log_bytes);
        let completed = self
            .run_yocto(
                job,
                payload,
                image,
                events,
                &current,
                &mut lease,
                &mut logs,
                &clock,
                poll_interval,
            )
            .await;
        logs.finish(self, job).await;
        let mut result = match completed {
            Ok(result) => {
                if let Some(message) = logs.diagnostic {
                    let _ = executor::note(&job.root, message).await;
                }
                result
            }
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
    async fn run_yocto<'a>(
        &'a self,
        job: &Job,
        payload: &YoctoPayload,
        image: &str,
        events: &mpsc::UnboundedSender<Event>,
        current: &str,
        lease: &mut Lease,
        logs: &mut YoctoLogs<'a>,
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
        logs.provider_start(job).await;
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
        let mut wait_since = None;
        let mut pull_since = None;
        let mut projected = None;
        loop {
            if let Some(stopped) = lease.stop(job) {
                return Ok(stopped);
            }
            let now = clock();
            if now.duration_since(began) >= timeout {
                return Ok(report_failure(
                    logs,
                    Outcome::DeadlineExceeded,
                    &Value::Null,
                ));
            }
            let observation = self.observe_job(&job.root, &object, PHASES).await;
            if observation.is_err() || matches!(observation, Ok(Observation::Missing)) {
                logs.invalidate();
            }
            let (pod_object, status) = match observation? {
                Observation::Missing => anyhow::bail!("Kubernetes Yocto Job or Pod disappeared"),
                Observation::DeadlineExceeded => {
                    return Ok(report_failure(
                        logs,
                        Outcome::DeadlineExceeded,
                        &Value::Null,
                    ));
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
            if let Err(error) = layout.validate_images(&pod_object["spec"], &self.cfg.image) {
                logs.invalidate();
                return Err(error);
            }
            let fetch = phase_state(&pod_object, PHASES, FETCH);
            let build = phase_state(&pod_object, PHASES, BUILD);
            let transfer = phase_state(&pod_object, PHASES, TRANSFER);
            if [fetch.exit_code, transfer.exit_code].contains(&Some(pod::PHASE_FENCED_EXIT_CODE)) {
                logs.invalidate();
                logs.diagnostic = Some("Kubernetes Yocto attempt was fenced by storage");
                return Ok(YoctoCompletion::Discard);
            }
            logs.observe_phases(job, &pod_object, &fetch, (&build, &transfer))
                .await;
            if status.scheduled && !started {
                started = true;
                let _ = events.send(Event::Started(job.slot, job.id, job.attempt));
            }
            if logs.remaining > 0 {
                let build_seen = build.started || transfer.started;
                if let Some(target) = &mut logs.target {
                    target.build_seen |= build_seen;
                } else {
                    logs.target = Some(LogTarget {
                        job: current.to_owned(),
                        owner: owner.to_owned(),
                        pod: pod_name.to_owned(),
                        uid: uid(&pod_object)?.to_owned(),
                        build_seen,
                    });
                }
            }
            logs.live = build.started
                && !build.terminated
                && !transfer.started
                && status.outcome == Outcome::Running;
            if let Some(stopped) = lease.stop(job) {
                return Ok(stopped);
            }
            match status.outcome {
                Outcome::Succeeded => {
                    ensure!(
                        [fetch.exit_code, build.exit_code, transfer.exit_code] == [Some(0); 3],
                        "Kubernetes Yocto Pod succeeded without three completed phases"
                    );
                    let receipt = logs
                        .follow_until(self, job, self.yocto_receipt(pod_name))
                        .await?;
                    // Log requests identify a Pod by name. Check the recorded
                    // UID again after consuming its receipt.
                    let observation = self.observe_job(&job.root, &object, PHASES).await;
                    if !matches!(
                        &observation,
                        Ok(Observation::Pod(observed, state))
                            if state.outcome == Outcome::Succeeded
                                && uid(observed)? == uid(&pod_object)?
                    ) {
                        logs.invalidate();
                        observation?;
                        return Ok(YoctoCompletion::Discard);
                    }
                    let outcome = JobOutcome::try_from(receipt.outcome)?;
                    if outcome == JobOutcome::Failed {
                        logs.diagnostic = Some("Kubernetes Yocto build reported failed units");
                    }
                    return Ok(YoctoCompletion::Report {
                        outcome,
                        receipt: Some(receipt),
                        telemetry: None,
                    });
                }
                Outcome::Unschedulable => {
                    if wait_elapsed(&mut wait_since, now, SCHEDULE_SECONDS) {
                        logs.diagnostic = Some("Kubernetes Yocto Pod could not be scheduled");
                        return Ok(if started {
                            YoctoCompletion::report(JobOutcome::Badhost)
                        } else {
                            YoctoCompletion::Unschedulable
                        });
                    }
                }
                Outcome::ImagePull => {
                    if wait_elapsed(&mut pull_since, now, PULL_SECONDS) {
                        logs.diagnostic = Some("Kubernetes Yocto image could not be pulled");
                        return Ok(YoctoCompletion::report(JobOutcome::Badhost));
                    }
                }
                Outcome::Running => {}
                outcome => return Ok(report_failure(logs, outcome, &pod_object)),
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
                    let authorization = logs
                        .follow_until(self, job, async {
                            tokio::select! {
                                biased;
                                // Once a Kubernetes write starts it must finish
                                // before foreground deletion.
                                _ = changes.wait_for(|active| *active != Some(connection)) => Err(Failure::Retry),
                                response = Self::authorize_projection(job) => response,
                            }
                        })
                        .await;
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
                                logs.invalidate();
                                logs.diagnostic =
                                    Some("Kubernetes Yocto ticket projection was fenced");
                                return Ok(YoctoCompletion::Discard);
                            }
                        }
                        Err(Failure::Outcome(outcome)) => {
                            logs.diagnostic =
                                Some("could not project Kubernetes Yocto attempt ticket");
                            return Ok(YoctoCompletion::report(outcome));
                        }
                    }
                }
            }
            logs.follow_until(self, job, pause(&mut cancel, poll_interval))
                .await;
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

    async fn yocto_log_target_is_current(&self, target: &LogTarget) -> Result<bool> {
        // `observe_job` returns before listing Pods once the Job deadline is
        // exceeded. Check identity here even on that cleanup path.
        let Some(job) = self.get("jobs", &target.job).await? else {
            return Ok(false);
        };
        if uid(&job)? != target.owner {
            return Ok(false);
        }
        let pods = self.job_pods(&target.job, &target.owner).await?;
        let [pod] = pods.as_slice() else {
            return Ok(false);
        };
        Ok(name(pod)? == target.pod
            && uid(pod)? == target.uid
            && (target.build_seen
                || phase_state(pod, PHASES, BUILD).started
                || phase_state(pod, PHASES, TRANSFER).started
                || pod["status"]["reason"] == "Evicted")
            && ![FETCH, TRANSFER].into_iter().any(|phase| {
                phase_state(pod, PHASES, phase).exit_code == Some(pod::PHASE_FENCED_EXIT_CODE)
            }))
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

fn report_failure(logs: &mut YoctoLogs<'_>, failure: Outcome, pod: &Value) -> YoctoCompletion {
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
    logs.diagnostic = Some(failure_reason(failure, pod));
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
