//! Worker session ownership and capacity (W1, W2, W6, W9, W10).
//!
//! The slot runner owns result handling (W3–W5, W7, W8). A disconnect suspends
//! lease-bound RPCs, not the build. An unreported terminal event retains its
//! slot and resume tuple until the supervisor can send the terminal report.

use std::collections::hash_map::RandomState;
use std::future;
use std::hash::BuildHasher;
use std::mem;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail, ensure};
use sha2::{Digest, Sha256};
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::sync::{mpsc, watch};
use tokio::time::{self, Instant, MissedTickBehavior};
use tokio_stream::{Stream, StreamExt, wrappers::ReceiverStream};
use tonic::Streaming;
use ubs_model::{
    types::{
        EffectivePolicy, ExecutionCapabilities, ExecutionFeature, ExecutionProvider,
        ExecutionRequirement, ExecutionSession, FrozenWorkload, OfferedWorkload, PackageFormat,
        YoctoExecutor,
    },
    xml::BuildInfo,
    yocto::YoctoRelease,
};
use ubs_proto::worker::v1::{
    AssignJob, CancelJob, CancelMode, Heartbeat, Hello, JobFinished, JobOutcome, JobProgress,
    JobStarted, LeaseRenewed, Ready, RejectJob, RejectReason, ResourceGrant, ResourceVector,
    ResumeJob, SessionRequest, SessionResponse, SlotState, SlotStatus, Welcome, YoctoPrepareTask,
    YoctoRelease as WireYoctoRelease, YoctoTask,
};
use ubs_proto::worker::v1::{
    session_request::Message as Outgoing, session_response::Message as Incoming,
};
use ubs_proto::{
    WORKER_PROTOCOL_REVISION,
    capability::CapabilityToken,
    execution::{AssignmentPayload, Selection, assignment_payload},
};

use crate::config::WorkerConfig;
use crate::executor::{self, args};
use crate::gateway;
use crate::resources::disk::DiskPressure;
use crate::resources::{self, Execution, Resources};
use crate::{Runtime, slot};

const RETRY_MIN: Duration = Duration::from_millis(250);
const RETRY_MAX: Duration = Duration::from_secs(10);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const DISK_SAMPLE_INTERVAL: Duration = Duration::from_secs(5);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
const MIN_REPORT_GRACE: Duration = Duration::from_secs(1);
const MINIMUM_VERSION_LOG_LIMIT: usize = 80;
const DRAIN_REASON_LOG_LIMIT: usize = 80;
const UNSCHEDULABLE_COOLDOWN: Duration = Duration::from_secs(5 * 60);
const OUTBOX_UNAVAILABLE: &str = "worker session outbound stream is blocked or closed";
const PROGRESS_BUFFER: usize = 32;

/// Supervises one worker identity across sessions until instructed to exit.
///
/// # Errors
///
/// Returns an error if the SIGTERM listener cannot be installed, the gateway
/// version is incompatible, a host fault forces a drain, or Kubernetes session
/// state cannot be recovered or saved.
pub(crate) async fn run(
    runtime: Arc<Runtime>,
    hello: Hello,
    capabilities: ExecutionCapabilities,
) -> Result<()> {
    tracing::info!(
        provider = ?capabilities.provider(),
        class = ?capabilities.execution_class(),
        offers = capabilities.offers().len(),
        "qualified worker execution profile"
    );
    let mut terminate = signal(SignalKind::terminate()).context("installing SIGTERM handler")?;
    let mut supervisor = Supervisor::new(runtime, hello.slots);
    supervisor.recover(&capabilities).await?;
    let mut delay = Duration::ZERO;
    loop {
        let session = match supervisor
            .connect(&hello, &capabilities, jitter(delay), &mut terminate)
            .await
        {
            None => return supervisor.shutdown_result(),
            Some(Err(HandshakeError::Upgrade(version))) => {
                supervisor.upgrade(&version);
                None
            }
            Some(Ok(mut connection)) => {
                let connected_at = Instant::now();
                let result = supervisor
                    .serve(&mut connection, &capabilities, &mut terminate)
                    .await;
                if supervisor.mode == Mode::Preserving {
                    return supervisor.shutdown_result();
                }
                if result
                    .as_ref()
                    .is_err_and(|error| error.is::<PersistenceError>())
                {
                    return result;
                }
                let uptime = connected_at.elapsed();
                let Connection {
                    outbox,
                    mut stream,
                    mut reports,
                    heartbeat,
                    ..
                } = connection;
                drop(outbox);
                let mut released = false;
                while let Ok(report) = reports.try_recv() {
                    released |= supervisor.slots.reported(
                        report,
                        supervisor
                            .runtime
                            .kube
                            .is_some()
                            .then_some(supervisor.runtime.as_ref()),
                    )?;
                }
                if released {
                    supervisor
                        .slots
                        .update_metrics(&supervisor.runtime.resources);
                }
                supervisor.disconnected();
                match result {
                    Ok(()) => {
                        // Give the peer time to consume the last reports and
                        // the end of our request stream.
                        let _ = time::timeout(CLOSE_TIMEOUT, async {
                            while let Ok(Some(_)) = stream.message().await {}
                        })
                        .await;
                        return supervisor.shutdown_result();
                    }
                    Err(error) => tracing::debug!(%error, "worker session disconnected"),
                }
                Some((uptime, heartbeat))
            }
            Some(Err(HandshakeError::Retry(error))) => {
                tracing::warn!(error = %format_args!("{error:#}"), "worker session handshake failed");
                None
            }
        };
        delay = next_reconnect_delay(delay, session);
    }
}

fn next_reconnect_delay(delay: Duration, session: Option<(Duration, Duration)>) -> Duration {
    // A peer that drops right after Welcome should not reset the backoff.
    if session.is_some_and(|(uptime, heartbeat)| uptime >= heartbeat) {
        RETRY_MIN
    } else {
        (delay * 2).clamp(RETRY_MIN, RETRY_MAX)
    }
}

fn jitter(delay: Duration) -> Duration {
    if delay.is_zero() {
        return delay;
    }
    let millis = delay.as_millis() as u64;
    let half = millis / 2;
    Duration::from_millis(millis - RandomState::new().hash_one(millis) % (half + 1))
}

type Outbox = mpsc::Sender<Frame>;

#[derive(Clone, Copy)]
struct SessionSink<'a> {
    outbox: &'a Outbox,
    telemetry: Option<&'a mpsc::Sender<ProgressFrame>>,
    capabilities: &'a ExecutionCapabilities,
    pool: &'a str,
    persistence: Option<&'a Runtime>,
    yocto: Option<&'a crate::yocto::Host>,
}

impl SessionSink<'_> {
    fn withdraw_capacity(self) -> Result<()> {
        send(
            self.outbox,
            Outgoing::Ready(Ready {
                free_slots: 0,
                free: Some(ResourceVector::default()),
            }),
        )
    }

    fn validates_yocto(self, task: &YoctoTask) -> bool {
        self.yocto.is_some_and(|host| host.validate(task).is_ok())
    }

    fn validates_preparation(self, task: &YoctoPrepareTask) -> bool {
        self.yocto
            .is_some_and(|host| host.validate_preparation(task).is_ok())
    }
}

struct Frame {
    body: SessionRequest,
    receipt: Option<Receipt>,
}

struct ProgressFrame {
    body: JobProgress,
    lease: watch::Receiver<Option<slot::LeaseConnection>>,
    cancel: watch::Receiver<CancelMode>,
}

impl ProgressFrame {
    fn into_request(self) -> Option<SessionRequest> {
        (self.lease.has_changed().is_ok()
            && self.lease.borrow().is_some_and(|lease| {
                lease.id == self.body.lease_id && Instant::now() < lease.deadline
            })
            && *self.cancel.borrow() == CancelMode::Unspecified)
            .then(|| request(Outgoing::JobProgress(self.body)))
    }
}

struct Requests {
    control: mpsc::Receiver<Frame>,
    progress: mpsc::Receiver<ProgressFrame>,
    reported: mpsc::UnboundedSender<Receipt>,
}

impl Stream for Requests {
    type Item = SessionRequest;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Option<Self::Item>> {
        if let Poll::Ready(control) = self.control.poll_recv(cx) {
            return Poll::Ready(control.map(|frame| {
                if let Some(receipt) = frame.receipt {
                    let _ = self.reported.send(receipt);
                }
                frame.body
            }));
        }
        while let Poll::Ready(Some(frame)) = self.progress.poll_recv(cx) {
            if let Some(body) = frame.into_request() {
                return Poll::Ready(Some(body));
            }
        }
        Poll::Pending
    }
}

#[derive(Clone, Copy)]
struct Receipt {
    job_id: u64,
    attempt: u32,
    rejected_lease: Option<u64>,
}

#[derive(Debug, thiserror::Error)]
#[error("saving Kubernetes session state for slot {index}")]
struct PersistenceError {
    index: u32,
    #[source]
    source: anyhow::Error,
}

impl Frame {
    fn send(self, outbox: &Outbox) -> Result<()> {
        // The error owns the unsent message; don't attach its payload.
        outbox
            .try_send(self)
            .map_err(|_| anyhow!(OUTBOX_UNAVAILABLE))
    }
}

#[derive(Debug, thiserror::Error)]
enum HandshakeError {
    #[error(transparent)]
    Retry(#[from] anyhow::Error),
    #[error("worker upgrade required")]
    Upgrade(String),
}

struct Connection {
    outbox: Outbox,
    telemetry: mpsc::Sender<ProgressFrame>,
    reports: mpsc::UnboundedReceiver<Receipt>,
    stream: Streaming<SessionResponse>,
    heartbeat: Duration,
    token_expires: Instant,
}

struct Opening {
    outbox: Outbox,
    requests: mpsc::Receiver<Frame>,
    has_yocto: bool,
}

impl Opening {
    fn new(hello: &Hello, capabilities: &ExecutionCapabilities) -> Self {
        // Leave room for simultaneous reports from every slot without letting
        // a stalled controller accumulate unbounded control messages.
        let (outbox, requests) = mpsc::channel(3 * hello.slots as usize + 16);
        Self {
            outbox,
            requests,
            has_yocto: capabilities
                .offers()
                .iter()
                .any(|offer| matches!(offer.workload, OfferedWorkload::Yocto { .. })),
        }
    }
}

async fn open(
    mut client: gateway::Client,
    token_expires: Instant,
    opening: Opening,
) -> Result<Connection, HandshakeError> {
    let Opening {
        outbox,
        requests,
        has_yocto,
    } = opening;
    let (reported, reports) = mpsc::unbounded_channel();
    let (telemetry, progress) = mpsc::channel(1);
    // Terminal reports have no gateway acknowledgment. Treat them as sent
    // only once the transport polls them, not while they merely sit in the queue.
    let response = if has_yocto {
        client
            .session(Requests {
                control: requests,
                progress,
                reported,
            })
            .await
    } else {
        client
            .session(ReceiverStream::new(requests).map(move |frame| {
                if let Some(receipt) = frame.receipt {
                    let _ = reported.send(receipt);
                }
                frame.body
            }))
            .await
    };
    let mut stream = response
        .map_err(|status| anyhow!("opening worker session: {:?}", status.code()))?
        .into_inner();
    match receive_message(&mut stream).await? {
        Some(Incoming::Welcome(welcome)) => {
            validate_welcome(&welcome)?;
            Ok(Connection {
                outbox,
                telemetry,
                reports,
                stream,
                heartbeat: Duration::from_secs(u64::from(welcome.heartbeat_interval)),
                token_expires,
            })
        }
        Some(Incoming::UpgradeRequired(required)) => {
            Err(HandshakeError::Upgrade(required.minimum_worker_version))
        }
        Some(_) => Err(anyhow!("unexpected control message before worker session Welcome").into()),
        None => Err(anyhow!("worker session closed before Welcome").into()),
    }
}

fn validate_welcome(welcome: &Welcome) -> Result<()> {
    ensure!(
        !welcome.session_id.is_empty()
            && welcome.protocol_revision == WORKER_PROTOCOL_REVISION
            && welcome.heartbeat_interval != 0,
        "invalid worker session Welcome"
    );
    Ok(())
}

async fn receive_message(stream: &mut Streaming<SessionResponse>) -> Result<Option<Incoming>> {
    loop {
        match stream.message().await {
            Ok(Some(SessionResponse {
                message: Some(message),
            })) => return Ok(Some(message)),
            Ok(Some(_)) => tracing::debug!("ignoring unknown worker session message"),
            Ok(None) => return Ok(None),
            Err(status) => bail!("worker session stream: {:?}", status.code()),
        }
    }
}

fn request(message: Outgoing) -> SessionRequest {
    SessionRequest {
        message: Some(message),
    }
}

fn send(outbox: &Outbox, message: Outgoing) -> Result<()> {
    Frame {
        body: request(message),
        receipt: None,
    }
    .send(outbox)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Accepting,
    Draining,
    Grace(Instant),
    Reporting(Instant),
    Discarding,
    Preserving,
}

#[derive(Clone, Copy)]
enum DrainSource {
    Server,
    Host,
}

struct Supervisor {
    runtime: Arc<Runtime>,
    slots: Slots,
    disk_ticks: time::Interval,
    events_tx: mpsc::UnboundedSender<slot::Event>,
    events: mpsc::UnboundedReceiver<slot::Event>,
    progress_tx: mpsc::Sender<slot::ProgressUpdate>,
    progress: mpsc::Receiver<slot::ProgressUpdate>,
    mode: Mode,
    drain_source: Option<DrainSource>,
    upgrading: bool,
    signalled: bool,
}

impl Supervisor {
    fn new(runtime: Arc<Runtime>, slots: u32) -> Self {
        let (events_tx, events) = mpsc::unbounded_channel();
        let (progress_tx, progress) = mpsc::channel(PROGRESS_BUFFER);
        let mut slots = Slots::new(slots);
        slots.deferred_start = runtime.kube.is_some();
        if runtime.kube.is_none() {
            let (low, high) = runtime.config.disk_watermarks();
            slots.disk = Some(DiskPressure::new(low, high));
        }
        slots.update_metrics(&runtime.resources);
        let mut disk_ticks =
            time::interval_at(Instant::now() + DISK_SAMPLE_INTERVAL, DISK_SAMPLE_INTERVAL);
        disk_ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        Self {
            runtime,
            slots,
            disk_ticks,
            events_tx,
            events,
            progress_tx,
            progress,
            mode: Mode::Accepting,
            drain_source: None,
            upgrading: false,
            signalled: false,
        }
    }

    fn sample_disk(&mut self) -> bool {
        if let Some(podman) = &self.runtime.podman
            && !matches!(self.drain_source, Some(DrainSource::Host))
            && let Err(error) = podman.check_workspace()
        {
            tracing::error!(%error, "Podman workspace check failed; withdrawing capacity");
            for assignment in self.slots.entries.iter_mut().flatten() {
                assignment.reject();
            }
            return self.drain(DrainSource::Host);
        }
        let path = self.runtime.config.disk_pressure_path();
        self.slots
            .disk
            .as_mut()
            .is_some_and(|disk| disk.sample(path))
    }

    async fn recover(&mut self, capabilities: &ExecutionCapabilities) -> Result<()> {
        let Some(controller) = &self.runtime.kube else {
            return Ok(());
        };
        for (index, assign, started) in controller.recover().await? {
            let start = if started {
                Start::Scheduled
            } else {
                Start::Pending
            };
            let resources = &self.runtime.resources;
            let charged = assign
                .grant
                .as_ref()
                .context("missing recovered grant")
                .and_then(|grant| {
                    resources
                        .charge(grant, Execution::NativePod)
                        .map_err(|reason| {
                            anyhow!("invalid recovered grant: {}", reason.as_str_name())
                        })
                });
            let admission = (|| {
                let charge = charged.as_ref().map_err(|error| anyhow!("{error}"))?;
                let selection = parse_selection(&assign)?;
                let AssignmentPayload::Package(xml) = assignment_payload(&assign)? else {
                    bail!("Yocto assignments cannot be recovered from Kubernetes");
                };
                let info = crate::pod::parse_buildinfo(xml)?;
                validate_selection(
                    capabilities,
                    &self.runtime.config,
                    &selection,
                    &assign,
                    Some(&info),
                    assign
                        .grant
                        .as_ref()
                        .and_then(|grant| grant.charged)
                        .context("missing recovered grant charge")?
                        .disk_bytes,
                )?;
                Ok::<_, anyhow::Error>((*charge, selection, info.check == Some(false)))
            })();
            let (charge, selection, disabled_checks) = match admission {
                Ok((charge, selection, disabled_checks)) => {
                    (charge, Some(selection), disabled_checks)
                }
                Err(error) => {
                    tracing::warn!(job_id = assign.job_id, attempt = assign.attempt, %error,
                        "discarding Kubernetes assignment without a valid execution selection");
                    // If the old grant is not enforceable, withhold capacity until
                    // the slot's teardown confirms that its resources are free.
                    (
                        charged.unwrap_or_else(|_| resources.remaining([])),
                        None,
                        false,
                    )
                }
            };
            self.slots.recover(
                index,
                assign,
                selection,
                charge,
                start,
                disabled_checks,
                |assign| slot::recover(self.runtime.clone(), index, assign, self.events_tx.clone()),
            )?;
        }
        self.slots.update_metrics(&self.runtime.resources);
        Ok(())
    }

    async fn connect(
        &mut self,
        hello: &Hello,
        capabilities: &ExecutionCapabilities,
        delay: Duration,
        terminate: &mut Signal,
    ) -> Option<Result<Connection, HandshakeError>> {
        if !delay.is_zero() {
            self.during_connect(time::sleep(delay), terminate).await?;
            metrics::counter!("ubs_worker_reconnects_total").increment(1);
        }
        let gateway = self.runtime.gateway.clone();
        let timeout = Instant::now() + HANDSHAKE_TIMEOUT;
        let authenticated = self
            .during_connect(
                time::timeout_at(timeout, gateway.session_client()),
                terminate,
            )
            .await?;
        let (client, token_expires) = match authenticated
            .context("waiting for worker session handshake")
            .and_then(|result| result.context("worker session authentication unavailable"))
        {
            Ok(session) => session,
            Err(error) => return Some(Err(error.into())),
        };
        if self.runtime.kube.is_some() {
            let runtime = self.runtime.clone();
            let controller = runtime.kube.as_ref()?;
            for index in 0..self.slots.entries.len() {
                let Some(slot) = self.slots.entries[index].as_ref() else {
                    continue;
                };
                if matches!(slot.lease, Lease::Rejected)
                    || !slot.offer_is_current(capabilities, &hello.pool)
                {
                    continue;
                }
                let (index, job_id, attempt, lease_id) =
                    (index as u32, slot.job_id, slot.attempt, slot.generation);
                let matching = self
                    .during_connect(
                        time::timeout_at(
                            timeout,
                            controller.can_resume(index, job_id, attempt, lease_id),
                        ),
                        terminate,
                    )
                    .await?;
                match matching.context("checking Kubernetes resume identity") {
                    Ok(Ok(true)) => {}
                    Ok(Ok(false)) => {
                        if let Some(slot) = self.slots.at(index, job_id, attempt) {
                            slot.reject();
                        }
                    }
                    Ok(Err(error)) | Err(error) => return Some(Err(error.into())),
                }
            }
        }
        let opening = match self.slots.queue_hello(hello.clone(), capabilities) {
            Ok(opening) => opening,
            Err(error) => return Some(Err(error.into())),
        };
        let open = open(client, token_expires, opening);
        let connected = self
            .during_connect(time::timeout_at(timeout, open), terminate)
            .await?;
        Some(
            match connected.context("waiting for worker session handshake") {
                Ok(connection) => connection,
                Err(error) => Err(error.into()),
            },
        )
    }

    async fn during_connect<T>(
        &mut self,
        connecting: impl Future<Output = T>,
        terminate: &mut Signal,
    ) -> Option<T> {
        tokio::pin!(connecting);
        loop {
            self.advance_shutdown();
            self.slots.expire(None, Instant::now());
            if self.exit() {
                return None;
            }
            let deadline = self
                .slots
                .deadlines(None)
                .chain(self.shutdown_deadline())
                .min();
            tokio::select! {
                biased;
                _ = until(deadline) => {},
                Some(event) = self.events.recv() => { self.event(event); }
                _ = terminate.recv() => self.terminate(),
                result = &mut connecting => return Some(result),
            }
        }
    }

    async fn serve(
        &mut self,
        connection: &mut Connection,
        capabilities: &ExecutionCapabilities,
        terminate: &mut Signal,
    ) -> Result<()> {
        let Connection {
            outbox,
            telemetry,
            stream,
            reports,
            heartbeat,
            token_expires,
        } = connection;
        let runtime = self.runtime.clone();
        let sink = SessionSink {
            outbox,
            telemetry: Some(telemetry),
            capabilities,
            pool: &runtime.config.worker.pool,
            persistence: runtime.kube.is_some().then_some(runtime.as_ref()),
            yocto: runtime.yocto.as_ref(),
        };
        // A resumed job must still have its original local execution evidence.
        for slot in self.slots.entries.iter_mut().flatten() {
            if !slot.session_compatible(sink) {
                slot.reject();
            }
        }
        let (heartbeat, token_expires) = (*heartbeat, *token_expires);
        let now = Instant::now();
        if now >= token_expires {
            bail!("worker session access token expired");
        }
        let resume_deadline = now + heartbeat * 2;
        let mut ticks = time::interval_at(now + heartbeat, heartbeat);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        self.sample_disk();
        let mut advertise = true;
        let mut withdrawn = false;
        loop {
            self.advance_shutdown();
            if self.mode == Mode::Preserving {
                return Ok(());
            }
            if !withdrawn && self.drain_source.is_some() {
                sink.withdraw_capacity()?;
                withdrawn = true;
            }
            let now = Instant::now();
            self.slots.expire(Some(resume_deadline), now);
            advertise |= self.slots.clear_elapsed_cooldown(now);
            advertise |= self.slots.report_starts(sink.outbox)?;
            self.slots.report(sink.outbox)?;
            if self.slots.retire_rejected(sink.persistence)? {
                self.slots.update_metrics(&self.runtime.resources);
                advertise = true;
            }
            if !withdrawn
                && advertise
                && self
                    .slots
                    .advertise(sink, &self.runtime.resources, self.mode)?
            {
                advertise = false;
                self.runtime
                    .ready
                    .send_replace(self.mode == Mode::Accepting && !self.slots.disk_paused());
            }
            if self.exit() {
                return Ok(());
            }
            let deadline = self
                .slots
                .deadlines(Some(resume_deadline))
                .chain(self.shutdown_deadline())
                .chain(self.slots.cooldown_until)
                .chain([token_expires])
                .min();
            if Instant::now() >= token_expires {
                bail!("worker session access token expired");
            }
            tokio::select! {
                biased;
                _ = until(deadline) => {}
                _ = terminate.recv() => self.terminate(),
                Some(report) = reports.recv() => {
                    if self.slots.reported(report, sink.persistence)? {
                        self.slots.update_metrics(&self.runtime.resources);
                        advertise = true;
                    }
                }
                Some(event) = self.events.recv() => advertise |= self.event(event),
                _ = self.disk_ticks.tick(), if self.slots.disk.is_some() => {
                    advertise |= self.sample_disk();
                }
                _ = ticks.tick() => {
                    self.slots.send_heartbeat(sink.outbox)?;
                }
                message = receive_message(stream) => {
                    let message = message?.context("worker session stream ended")?;
                    if let Incoming::AssignJob(assign) = &message
                        && self.mode == Mode::Accepting
                        && self.slots.find(assign.job_id, assign.attempt).is_none()
                    {
                        advertise |= self.sample_disk();
                    }
                    self.control(sink, message)?;
                }
                Some(update) = self.progress.recv() => self.slots.progress(sink, update),
            }
        }
    }

    fn control(&mut self, sink: SessionSink<'_>, message: Incoming) -> Result<()> {
        match message {
            Incoming::AssignJob(assign) => {
                self.slots.assign(
                    sink,
                    &self.runtime.resources,
                    &self.runtime.config,
                    self.mode,
                    assign,
                    |index, assign, token, launch| {
                        slot::spawn(
                            self.runtime.clone(),
                            index,
                            assign,
                            token,
                            launch,
                            self.events_tx.clone(),
                            self.progress_tx.clone(),
                        )
                    },
                )?;
            }
            Incoming::LeaseRenewed(renewed) => {
                if let Some((_, slot)) = self.slots.find(renewed.job_id, renewed.attempt)
                    && !slot.session_compatible(sink)
                {
                    slot.reject();
                }
                self.slots.renew(renewed, sink.persistence)?;
            }
            Incoming::CancelJob(cancel) => self.slots.cancel(cancel),
            Incoming::Sysrq(_) => tracing::debug!("ignoring unsupported Sysrq"),
            Incoming::Drain(drain) => {
                if self.drain(DrainSource::Server) {
                    let reason = printable_drain_reason(&drain.reason);
                    tracing::warn!(source = "server", %reason, "worker entered drain");
                }
            }
            Incoming::UpgradeRequired(required) => self.upgrade(&required.minimum_worker_version),
            Incoming::Welcome(_) => bail!("duplicate worker session Welcome"),
        }
        Ok(())
    }

    fn event(&mut self, event: slot::Event) -> bool {
        match event {
            slot::Event::Finished(index, result) => self.slots.finished(index, result),
            slot::Event::Quarantined(index, job_id, attempt) => {
                if self.slots.quarantine(index, job_id, attempt) {
                    self.drain(DrainSource::Host);
                }
                false
            }
            slot::Event::Started(index, job_id, attempt) => {
                self.slots.started(index, job_id, attempt);
                false
            }
            slot::Event::Unschedulable(index, job_id, attempt) => {
                self.slots
                    .unschedulable(index, job_id, attempt, Instant::now())
            }
            slot::Event::InvalidGrant(index, job_id, attempt) => {
                self.slots
                    .reject_start(index, job_id, attempt, RejectReason::InvalidGrant)
            }
            slot::Event::Drain(drain) => {
                if self.drain(DrainSource::Host) {
                    tracing::warn!(
                        source = "host",
                        reason = drain.reason,
                        slot = drain.slot,
                        job_id = drain.job_id,
                        attempt = drain.attempt,
                        "worker entered drain"
                    );
                }
                false
            }
        }
    }

    fn drain(&mut self, source: DrainSource) -> bool {
        // A server request must never downgrade a fault into a clean exit.
        if self.drain_source.is_none() || matches!(source, DrainSource::Host) {
            self.drain_source = Some(source);
        }
        if self.mode == Mode::Accepting {
            self.mode = Mode::Draining;
            self.runtime.ready.send_replace(false);
            true
        } else {
            false
        }
    }

    fn upgrade(&mut self, version: &str) {
        if !self.upgrading {
            let minimum_worker_version = printable_version(version);
            tracing::warn!(%minimum_worker_version, "worker gateway requires an upgrade");
            self.upgrading = true;
            self.shutdown();
        }
    }

    fn terminate(&mut self) {
        if !mem::replace(&mut self.signalled, true) {
            self.shutdown();
        } else if matches!(self.mode, Mode::Grace(_)) {
            self.mode = Mode::Grace(Instant::now());
        }
    }

    fn shutdown_result(&self) -> Result<()> {
        if self.upgrading {
            bail!("worker upgrade required");
        }
        if matches!(self.drain_source, Some(DrainSource::Host)) {
            bail!("worker drained after a host fault");
        }
        Ok(())
    }

    fn shutdown(&mut self) {
        self.runtime.ready.send_replace(false);
        if self.slots.deferred_start {
            self.mode = Mode::Preserving;
        } else if matches!(self.mode, Mode::Accepting | Mode::Draining) {
            self.mode = Mode::Grace(Instant::now() + self.runtime.config.worker.shutdown_grace);
        }
    }

    fn advance_shutdown(&mut self) {
        let now = Instant::now();
        match self.mode {
            Mode::Grace(deadline) if now >= deadline => {
                // Keep the session alive while slots stage BADHOST logs. Give
                // that separate phase a deadline too, so a down gateway or
                // storage service cannot block process shutdown indefinitely.
                for assignment in self.slots.entries.iter().flatten() {
                    assignment.stop(CancelMode::Badhost);
                }
                let grace = self
                    .runtime
                    .config
                    .worker
                    .shutdown_grace
                    .max(MIN_REPORT_GRACE);
                self.mode = Mode::Reporting(now + grace);
            }
            Mode::Reporting(deadline) if now >= deadline => {
                for assignment in self.slots.entries.iter_mut().flatten() {
                    assignment.reject();
                }
                self.mode = Mode::Discarding;
            }
            _ => {}
        }
    }

    fn shutdown_deadline(&self) -> Option<Instant> {
        match self.mode {
            Mode::Grace(deadline) | Mode::Reporting(deadline) => Some(deadline),
            _ => None,
        }
    }

    fn exit(&self) -> bool {
        match self.mode {
            Mode::Draining | Mode::Grace(_) | Mode::Reporting(_) => self
                .slots
                .entries
                .iter()
                .flatten()
                .all(|slot| matches!(slot.work, Work::Quarantined)),
            Mode::Discarding => self
                .slots
                .entries
                .iter()
                .flatten()
                .all(|slot| matches!(slot.work, Work::Terminal { .. } | Work::Quarantined)),
            Mode::Preserving => true,
            _ => false,
        }
    }

    fn disconnected(&mut self) {
        self.runtime.ready.send_replace(false);
        self.slots.disconnected();
    }
}

fn printable_version(version: &str) -> String {
    version
        .chars()
        .filter(char::is_ascii_graphic)
        .take(MINIMUM_VERSION_LOG_LIMIT)
        .collect()
}

fn printable_drain_reason(reason: &str) -> String {
    reason
        .chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .take(DRAIN_REASON_LOG_LIMIT)
        .collect()
}

async fn until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => time::sleep_until(deadline).await,
        None => future::pending().await,
    }
}

#[derive(Clone, Copy)]
struct AssignmentId {
    job_id: u64,
    attempt: u32,
    lease_id: u64,
}

struct Slots {
    entries: Vec<Option<Assignment>>,
    disk: Option<DiskPressure>,
    deferred_start: bool,
    cooldown_until: Option<Instant>,
}

impl Slots {
    fn new(count: u32) -> Self {
        Self {
            entries: (0..count).map(|_| None).collect(),
            disk: None,
            deferred_start: false,
            cooldown_until: None,
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "slot reservation and recovery inputs"
    )]
    fn recover(
        &mut self,
        index: u32,
        assign: AssignJob,
        selection: Option<Selection>,
        charge: ResourceVector,
        start: Start,
        disabled_checks: bool,
        spawn: impl FnOnce(AssignJob) -> slot::Handle,
    ) -> Result<()> {
        ensure!(
            self.find(assign.job_id, assign.attempt).is_none(),
            "duplicate recovered assignment"
        );
        let entry = self
            .entries
            .get_mut(index as usize)
            .context("recovered slot exceeds configured slot count")?;
        ensure!(entry.is_none(), "duplicate recovered slot {index}");
        *entry = Some(Assignment {
            job_id: assign.job_id,
            attempt: assign.attempt,
            generation: assign.lease_id,
            // Recovery persists the latest generation but not its deadline.
            lease: Lease::AwaitingResume(None),
            charge,
            selection,
            wire_grant: assign.grant,
            disabled_checks,
            package_input: Some(Sha256::digest(&assign.buildinfo).into()),
            yocto_task: None,
            yocto_prepare: None,
            yocto_sequence: None,
            start,
            work: Work::Reserved,
        });
        if let Some(reserved) = entry {
            reserved.work = Work::Running(spawn(assign));
            if reserved.selection.is_none() {
                reserved.reject();
            }
        }
        Ok(())
    }

    fn free(&self) -> u32 {
        self.entries.iter().filter(|slot| slot.is_none()).count() as u32
    }

    fn disk_paused(&self) -> bool {
        self.disk.as_ref().is_some_and(DiskPressure::paused)
    }

    fn remaining(&self, resources: &Resources) -> ResourceVector {
        resources.remaining(self.entries.iter().flatten().map(|slot| slot.charge))
    }

    fn update_metrics(&self, resources: &Resources) {
        resources.metrics(self.remaining(resources));
    }

    fn find(&mut self, job_id: u64, attempt: u32) -> Option<(u32, &mut Assignment)> {
        self.entries
            .iter_mut()
            .enumerate()
            .find_map(|(index, entry)| {
                entry
                    .as_mut()
                    .filter(|slot| (slot.job_id, slot.attempt) == (job_id, attempt))
                    .map(|slot| (index as u32, slot))
            })
    }

    fn at(&mut self, index: u32, job_id: u64, attempt: u32) -> Option<&mut Assignment> {
        self.entries
            .get_mut(index as usize)?
            .as_mut()
            .filter(|slot| (slot.job_id, slot.attempt) == (job_id, attempt))
    }

    fn assign(
        &mut self,
        sink: SessionSink<'_>,
        resources: &Resources,
        cfg: &WorkerConfig,
        mode: Mode,
        mut assign: AssignJob,
        spawn: impl FnOnce(u32, AssignJob, CapabilityToken, slot::Launch) -> slot::Handle,
    ) -> Result<()> {
        let id = AssignmentId {
            job_id: assign.job_id,
            attempt: assign.attempt,
            lease_id: assign.lease_id,
        };
        let existing = self
            .find(id.job_id, id.attempt)
            .map(|(_, slot)| slot.disabled_checks);
        if mode != Mode::Accepting && existing.is_none() {
            return self.refuse(sink, resources, mode, id);
        }
        let (selection, info) = match parse_selection(&assign).and_then(|selection| {
            let info = match assignment_payload(&assign)? {
                AssignmentPayload::Package(xml) => Some(crate::pod::parse_buildinfo(xml)?),
                AssignmentPayload::Yocto(_) | AssignmentPayload::YoctoPrepare(_) => None,
            };
            Ok((selection, info))
        }) {
            Ok(parsed) => parsed,
            Err(error) => {
                tracing::warn!(job_id = id.job_id, attempt = id.attempt, %error,
                    "invalid execution assignment");
                return self.reject(sink, resources, mode, id, RejectReason::InvalidGrant);
            }
        };
        let yocto = info.is_none();
        let check = info.as_ref().and_then(|info| info.check);
        let disabled_checks = check == Some(false);
        if let Some(task) = &assign.yocto_task
            && !sink.validates_yocto(task)
        {
            if let Some((_, slot)) = self.find(id.job_id, id.attempt)
                && (!slot.session_compatible(sink)
                    || (id.lease_id >= slot.generation
                        && slot.yocto_task.as_deref().is_some_and(|old| old != task)))
            {
                slot.reject();
            }
            return self.reject(sink, resources, mode, id, RejectReason::InvalidGrant);
        }
        if let Some(task) = &assign.yocto_prepare
            && !sink.validates_preparation(task)
        {
            if let Some((_, slot)) = self.find(id.job_id, id.attempt)
                && id.lease_id >= slot.generation
            {
                slot.reject();
            }
            return self.reject(sink, resources, mode, id, RejectReason::InvalidGrant);
        }
        if existing.is_some_and(|original| original != disabled_checks) {
            tracing::warn!(
                job_id = id.job_id,
                attempt = id.attempt,
                "assignment changed the frozen recipe check policy"
            );
            return self.reject(sink, resources, mode, id, RejectReason::InvalidGrant);
        }
        let lease = Grant {
            id: assign.lease_id,
            expires_at: assign.lease_expires_at,
            token: mem::take(&mut assign.capability_token),
        };
        let package_input = info
            .as_ref()
            .map(|_| Sha256::digest(&assign.buildinfo).into());
        if existing.is_some() {
            // A duplicate is not a second assignment, even while draining.
            // Only a newer generation can confirm resume via AssignJob.
            if let Some((index, slot)) = self.find(id.job_id, id.attempt) {
                if !slot.session_compatible(sink) {
                    slot.reject();
                    return self.reject(sink, resources, mode, id, RejectReason::InvalidGrant);
                }
                if slot.selection.as_ref() != Some(&selection) || slot.wire_grant != assign.grant {
                    return self.reject(sink, resources, mode, id, RejectReason::InvalidGrant);
                }
                if slot.package_input != package_input && slot.yocto_task.is_none() {
                    return self.reject(sink, resources, mode, id, RejectReason::InvalidGrant);
                }
                if slot.yocto_task.as_deref() != assign.yocto_task.as_ref()
                    || slot.yocto_prepare.as_deref() != assign.yocto_prepare.as_ref()
                {
                    if id.lease_id >= slot.generation {
                        slot.reject();
                    }
                    return self.reject(sink, resources, mode, id, RejectReason::InvalidGrant);
                }
                if lease.id > slot.generation {
                    return slot.renew(index, lease, sink.persistence);
                }
            }
            return Ok(());
        }

        let idle = self.entries.iter().position(Option::is_none);
        if assign.job_id == 0 || assign.attempt == 0 {
            return self.refuse(sink, resources, mode, id);
        }
        let Some((expiry, token)) = lease.validate() else {
            return self.refuse(sink, resources, mode, id);
        };
        if self.disk_paused() || self.cooldown_until.is_some() {
            return self.reject(
                sink,
                resources,
                mode,
                id,
                RejectReason::InsufficientResources,
            );
        }
        let Some(wire_grant) = assign.grant else {
            return self.reject(sink, resources, mode, id, RejectReason::InvalidGrant);
        };
        let Some(granted) = wire_grant.charged else {
            return self.reject(sink, resources, mode, id, RejectReason::InvalidGrant);
        };
        let execution = match validate_selection(
            sink.capabilities,
            cfg,
            &selection,
            &assign,
            info.as_ref(),
            granted.disk_bytes,
        ) {
            Ok(execution) => execution,
            Err(error) => {
                tracing::warn!(job_id = id.job_id, attempt = id.attempt, %error,
                    "execution selection failed preflight");
                return self.reject(sink, resources, mode, id, RejectReason::InvalidGrant);
            }
        };
        let charge = match resources.charge(&wire_grant, execution) {
            Ok(charge) => charge,
            Err(reason) => return self.reject(sink, resources, mode, id, reason),
        };
        if yocto
            && let Err(reason) = sink
                .yocto
                .ok_or(RejectReason::InvalidGrant)
                .and_then(|host| host.admit(&assign, charge.disk_bytes))
        {
            return self.reject(sink, resources, mode, id, reason);
        }
        let Some(index) = idle.filter(|_| resources::fits(charge, self.remaining(resources)))
        else {
            return self.reject(
                sink,
                resources,
                mode,
                id,
                RejectReason::InsufficientResources,
            );
        };
        let started = if self.deferred_start {
            None
        } else {
            Some(
                sink.outbox
                    .try_reserve()
                    .map_err(|_| anyhow!(OUTBOX_UNAVAILABLE))?,
            )
        };
        if Instant::now() >= expiry.deadline {
            drop(started);
            return self.refuse(sink, resources, mode, id);
        }
        tracing::debug!(
            job_id = id.job_id,
            attempt = id.attempt,
            cpu_millis = granted.cpu_millis,
            memory_bytes = granted.memory_bytes,
            disk_bytes = granted.disk_bytes,
            cpu_limit_millis = wire_grant.cpu_limit_millis,
            jobs = wire_grant.jobs,
            "admitted dispatched resource grant"
        );
        if !yocto {
            tracing::info!(
                job_id = id.job_id,
                attempt = id.attempt,
                engine = match execution {
                    Execution::NativeKvm => "native-kvm",
                    Execution::NativePod => "native-pod",
                    Execution::RootlessPodman => "rootless-podman",
                    Execution::Yocto => unreachable!("only Package jobs log recipe check policy"),
                },
                recipe_checks = check.unwrap_or(true),
                recipe_check_source = if check.is_some() {
                    "buildinfo"
                } else {
                    "default"
                },
                "accepted recipe check policy",
            );
        }
        let start = if let Some(permit) = started {
            permit.send(Frame {
                body: request(Outgoing::JobStarted(JobStarted {
                    job_id: id.job_id,
                    attempt: id.attempt,
                    slot: index as u32,
                })),
                receipt: None,
            });
            Start::Reported
        } else {
            Start::Pending
        };
        let yocto_task = assign.yocto_task.take().map(Arc::new);
        let yocto_prepare = assign.yocto_prepare.take().map(Arc::new);
        let yocto_sequence = yocto_task.as_ref().map(|_| 0);
        let launch = slot::Launch {
            deadline: expiry.deadline,
            pesign_admitted: pesign_admitted(&selection),
            yocto: yocto_task.as_ref().map(Arc::clone),
            yocto_prepare: yocto_prepare.as_ref().map(Arc::clone),
        };
        self.entries[index] = Some(Assignment {
            job_id: id.job_id,
            attempt: id.attempt,
            generation: id.lease_id,
            lease: Lease::Held(expiry),
            charge,
            selection: Some(selection),
            wire_grant: Some(wire_grant),
            disabled_checks,
            package_input,
            yocto_task,
            yocto_prepare,
            yocto_sequence,
            start,
            work: Work::Reserved,
        });
        if let Some(reserved) = &mut self.entries[index] {
            reserved.work = Work::Running(spawn(index as u32, assign, token, launch));
        }
        self.update_metrics(resources);
        if !self.deferred_start {
            self.advertise(sink, resources, mode)?;
        }
        Ok(())
    }

    fn refuse(
        &self,
        sink: SessionSink<'_>,
        resources: &Resources,
        mode: Mode,
        id: AssignmentId,
    ) -> Result<()> {
        // W6: a refused assignment never reaches a slot or sends JobStarted.
        send(
            sink.outbox,
            Outgoing::JobFinished(JobFinished {
                job_id: id.job_id,
                attempt: id.attempt,
                outcome: JobOutcome::Badhost.into(),
                committed: false,
            }),
        )?;
        if mode == Mode::Accepting && self.free() != 0 {
            self.advertise(sink, resources, mode)?;
        }
        Ok(())
    }

    fn reject(
        &self,
        sink: SessionSink<'_>,
        resources: &Resources,
        mode: Mode,
        id: AssignmentId,
        reason: RejectReason,
    ) -> Result<()> {
        metrics::counter!("ubs_worker_resource_rejections_total", "reason" => reason.as_str_name())
            .increment(1);
        send(
            sink.outbox,
            Outgoing::RejectJob(RejectJob {
                job_id: id.job_id,
                attempt: id.attempt,
                lease_id: id.lease_id,
                reason: reason.into(),
            }),
        )?;
        if mode == Mode::Accepting {
            self.advertise(sink, resources, mode)?;
        }
        Ok(())
    }

    fn advertise(&self, sink: SessionSink<'_>, resources: &Resources, mode: Mode) -> Result<bool> {
        if self.disk_paused() {
            sink.withdraw_capacity()?;
            return Ok(true);
        }
        if mode != Mode::Accepting {
            return Ok(true);
        }
        if self
            .entries
            .iter()
            .flatten()
            .any(|slot| slot.start == Start::Scheduled && !matches!(slot.lease, Lease::Rejected))
        {
            // Ready subtracts locally started work. Let the dispatcher process
            // JobStarted first so it does not also subtract the same pending job.
            return Ok(false);
        }
        let cooled = self.cooldown_until.is_some();
        let started = || {
            self.entries.iter().flatten().filter(|slot| {
                slot.start != Start::Pending || matches!(slot.lease, Lease::Rejected)
            })
        };
        send(
            sink.outbox,
            Outgoing::Ready(Ready {
                free_slots: if cooled {
                    0
                } else {
                    self.entries.len() as u32 - started().count() as u32
                },
                free: Some({
                    if cooled {
                        ResourceVector::default()
                    } else {
                        resources.advertised(resources.remaining(started().map(|slot| slot.charge)))
                    }
                }),
            }),
        )?;
        Ok(true)
    }

    fn queue_hello(
        &mut self,
        mut hello: Hello,
        capabilities: &ExecutionCapabilities,
    ) -> Result<Opening> {
        let opening = Opening::new(&hello, capabilities);
        for slot in self.entries.iter_mut().flatten() {
            if !slot.offer_is_current(capabilities, &hello.pool) {
                slot.reject();
            }
        }
        hello.resume = self.resume();
        send(&opening.outbox, Outgoing::Hello(hello))?;
        Ok(opening)
    }

    fn resume(&self) -> Vec<ResumeJob> {
        // W1: keep unreported terminal work, but never request a fenced lease.
        self.entries
            .iter()
            .flatten()
            .filter(|slot| !matches!(slot.lease, Lease::Rejected) && slot.selection.is_some())
            .map(|slot| ResumeJob {
                job_id: slot.job_id,
                attempt: slot.attempt,
                lease_id: slot.generation,
            })
            .collect()
    }

    fn heartbeat(&self) -> Heartbeat {
        Heartbeat {
            slots: self
                .entries
                .iter()
                .enumerate()
                .filter_map(|(index, slot)| {
                    let (state, job_id, attempt) = match slot {
                        // Teardown still occupies local capacity; it must not
                        // ask the dispatcher to renew the rejected attempt.
                        Some(slot) if matches!(slot.lease, Lease::Rejected) => return None,
                        Some(slot) => (SlotState::Busy, slot.job_id, slot.attempt),
                        None => (SlotState::Idle, 0, 0),
                    };
                    Some(SlotStatus {
                        slot: index as u32,
                        state: state.into(),
                        job_id,
                        attempt,
                    })
                })
                .collect(),
        }
    }

    fn send_heartbeat(&self, outbox: &Outbox) -> Result<()> {
        send(outbox, Outgoing::Heartbeat(self.heartbeat()))
    }

    fn disconnected(&mut self) {
        for assignment in self.entries.iter_mut().flatten() {
            if let Work::Terminal { queued, .. } = &mut assignment.work {
                *queued = false;
            }
            if self.deferred_start && assignment.start == Start::Reported {
                assignment.start = Start::Scheduled;
            }
            if let Lease::Held(expiry) = assignment.lease {
                assignment.lease = Lease::AwaitingResume(Some(expiry.deadline));
                if let Work::Running(handle) = &assignment.work {
                    handle.disconnect();
                }
            }
        }
    }

    fn renew(&mut self, renewed: LeaseRenewed, runtime: Option<&Runtime>) -> Result<()> {
        // W10: v1 doesn't yet carry cancellation in LeaseRenewed. Any cancel
        // supplied alongside a renewal follows the same `cancel` path.
        if let Some((index, assignment)) = self.find(renewed.job_id, renewed.attempt) {
            assignment.renew(
                index,
                Grant {
                    id: renewed.lease_id,
                    expires_at: renewed.lease_expires_at,
                    token: renewed.capability_token,
                },
                runtime,
            )?;
        }
        Ok(())
    }

    fn cancel(&mut self, cancel: CancelJob) {
        let Ok(mode @ (CancelMode::Badhost | CancelMode::Kill | CancelMode::Discard)) =
            CancelMode::try_from(cancel.mode)
        else {
            tracing::debug!(mode = cancel.mode, "ignoring unknown worker cancel mode");
            return;
        };
        if let Some((_, assignment)) = self.find(cancel.job_id, cancel.attempt) {
            if mode == CancelMode::Discard {
                assignment.reject();
            } else {
                assignment.stop(mode);
            }
        }
    }

    fn progress(&mut self, sink: SessionSink<'_>, update: slot::ProgressUpdate) {
        let Some(telemetry) = sink.telemetry else {
            return;
        };
        let mut body = update.body;
        let Some(assignment) = self.at(update.slot, body.job_id, body.attempt) else {
            return;
        };
        let Work::Running(handle) = &assignment.work else {
            return;
        };
        if assignment.generation != body.lease_id
            || !matches!(assignment.lease, Lease::Held(expiry) if Instant::now() < expiry.deadline)
            || assignment.start != Start::Reported
            || *handle.cancel.borrow() != CancelMode::Unspecified
        {
            return;
        }
        if let Some(sequence) = &mut assignment.yocto_sequence
            && let Some(next) = sequence.checked_add(1)
            && let Ok(permit) = telemetry.try_reserve()
        {
            *sequence = next;
            body.sequence = next;
            permit.send(ProgressFrame {
                body,
                lease: handle.lease.subscribe(),
                cancel: handle.cancel.subscribe(),
            });
        }
    }

    fn started(&mut self, index: u32, job_id: u64, attempt: u32) {
        if let Some(slot) = self.at(index, job_id, attempt)
            && slot.start == Start::Pending
            && matches!(slot.work, Work::Running(_))
        {
            slot.start = Start::Scheduled;
        }
    }

    fn finished(&mut self, index: u32, result: JobFinished) -> bool {
        let Some(assignment) = self.at(index, result.job_id, result.attempt) else {
            return false;
        };
        if !matches!(assignment.work, Work::Running(_)) {
            return false;
        }
        assignment.work = Work::Terminal {
            report: Terminal::Finished(result),
            queued: false,
        };
        assignment.start != Start::Pending && self.cooldown_until.take().is_some()
    }

    fn quarantine(&mut self, index: u32, job_id: u64, attempt: u32) -> bool {
        let Some(assignment) = self.at(index, job_id, attempt) else {
            return false;
        };
        if !matches!(assignment.work, Work::Running(_)) {
            return false;
        }
        // Never release a slot or request a replacement lease while its
        // boundary is unconfirmed. Startup reconciles the preserved controls.
        assignment.reject();
        assignment.work = Work::Quarantined;
        true
    }

    fn unschedulable(&mut self, index: u32, job_id: u64, attempt: u32, now: Instant) -> bool {
        if !self.reject_start(index, job_id, attempt, RejectReason::InsufficientResources) {
            return false;
        }
        self.cooldown_until = Some(now + UNSCHEDULABLE_COOLDOWN);
        true
    }

    fn reject_start(
        &mut self,
        index: u32,
        job_id: u64,
        attempt: u32,
        reason: RejectReason,
    ) -> bool {
        let Some(assignment) = self.at(index, job_id, attempt) else {
            return false;
        };
        if assignment.start != Start::Pending || !matches!(assignment.work, Work::Running(_)) {
            return false;
        }
        assignment.work = Work::Terminal {
            report: Terminal::Rejected(reason),
            queued: false,
        };
        true
    }

    fn clear_elapsed_cooldown(&mut self, now: Instant) -> bool {
        if self.cooldown_until.is_some_and(|until| now >= until) {
            self.cooldown_until = None;
            true
        } else {
            false
        }
    }

    fn deadlines(&self, resume_deadline: Option<Instant>) -> impl Iterator<Item = Instant> + '_ {
        self.entries
            .iter()
            .flatten()
            .filter_map(move |slot| slot.deadline(resume_deadline))
    }

    fn expire(&mut self, resume_deadline: Option<Instant>, now: Instant) {
        for assignment in self.entries.iter_mut().flatten() {
            if assignment
                .deadline(resume_deadline)
                .is_some_and(|deadline| now >= deadline)
            {
                assignment.reject();
            }
        }
    }

    fn report_starts(&mut self, outbox: &Outbox) -> Result<bool> {
        let mut reported = false;
        for (index, entry) in self.entries.iter_mut().enumerate() {
            if let Some(assignment) = entry
                && assignment.start == Start::Scheduled
                && matches!(assignment.lease, Lease::Held(_))
            {
                send(
                    outbox,
                    Outgoing::JobStarted(JobStarted {
                        job_id: assignment.job_id,
                        attempt: assignment.attempt,
                        slot: index as u32,
                    }),
                )?;
                assignment.start = Start::Reported;
                reported = true;
            }
        }
        Ok(reported)
    }

    fn report(&mut self, outbox: &Outbox) -> Result<()> {
        for assignment in self.entries.iter_mut().flatten() {
            if !matches!(assignment.lease, Lease::AwaitingResume(_))
                && let Work::Terminal { report, queued } = &mut assignment.work
                && !*queued
            {
                let (body, rejected_lease) = match report {
                    Terminal::Finished(result) => (Outgoing::JobFinished(*result), None),
                    Terminal::Rejected(reason) if matches!(assignment.lease, Lease::Held(_)) => (
                        Outgoing::RejectJob(RejectJob {
                            job_id: assignment.job_id,
                            attempt: assignment.attempt,
                            lease_id: assignment.generation,
                            reason: (*reason).into(),
                        }),
                        Some(assignment.generation),
                    ),
                    Terminal::Rejected(_) => continue,
                };
                Frame {
                    body: request(body),
                    receipt: Some(Receipt {
                        job_id: assignment.job_id,
                        attempt: assignment.attempt,
                        rejected_lease,
                    }),
                }
                .send(outbox)?;
                if let Terminal::Rejected(reason) = report {
                    metrics::counter!(
                        "ubs_worker_resource_rejections_total",
                        "reason" => reason.as_str_name()
                    )
                    .increment(1);
                }
                *queued = true;
            }
        }
        Ok(())
    }

    fn retire_rejected(&mut self, runtime: Option<&Runtime>) -> Result<bool> {
        let mut released = false;
        for (index, entry) in self.entries.iter_mut().enumerate() {
            if let Some(Assignment {
                lease: Lease::Rejected,
                work:
                    Work::Terminal {
                        report: Terminal::Rejected(_),
                        queued: false,
                    },
                ..
            }) = entry
            {
                forget(runtime, index as u32)?;
                *entry = None;
                released = true;
            }
        }
        Ok(released)
    }

    fn reported(&mut self, receipt: Receipt, runtime: Option<&Runtime>) -> Result<bool> {
        if let Some((index, assignment)) = self.find(receipt.job_id, receipt.attempt)
            && matches!(assignment.work, Work::Terminal { queued: true, .. })
            && receipt
                .rejected_lease
                .is_none_or(|generation| generation == assignment.generation)
        {
            forget(runtime, index)?;
            let entry = &mut self.entries[index as usize];
            *entry = None;
            Ok(true)
        } else {
            Ok(false)
        }
    }
}

fn forget(runtime: Option<&Runtime>, index: u32) -> Result<()> {
    if let Some(runtime) = runtime {
        slot::forget(runtime, index).map_err(|source| PersistenceError { index, source })?;
    }
    Ok(())
}

fn parse_selection(assign: &AssignJob) -> Result<Selection> {
    Ok(Selection::from_wire(
        assign
            .selection
            .as_ref()
            .context("missing execution selection")?,
    )?)
}

fn pesign_admitted(selection: &Selection) -> bool {
    selection
        .required_features
        .contains(&ExecutionFeature::PesignFollowup)
}

fn offer_is_current(
    selection: &Selection,
    capabilities: &ExecutionCapabilities,
    pool: &str,
    disk_bytes: Option<u64>,
) -> bool {
    selection.pool == pool
        && selection.provider == capabilities.provider()
        && selection.execution_class == capabilities.execution_class()
        && selection
            .execution_provider
            .admits(capabilities.provider(), capabilities.execution_class())
        && selection
            .required_features
            .iter()
            .all(|feature| selection.offer.features.contains(feature))
        && disk_bytes.is_none_or(|bytes| selection.offer.admits_disk(bytes))
        && capabilities.offers().iter().any(|offer| {
            offer.same_workload_and_features(&selection.offer)
                && disk_bytes.is_none_or(|bytes| offer.admits_disk(bytes))
        })
}

fn validate_selection(
    capabilities: &ExecutionCapabilities,
    cfg: &WorkerConfig,
    selection: &Selection,
    assign: &AssignJob,
    info: Option<&BuildInfo>,
    disk_bytes: u64,
) -> Result<Execution> {
    let pool = cfg.worker.pool.as_str();
    ensure!(
        offer_is_current(selection, capabilities, pool, Some(disk_bytes)),
        "selection does not match the local provider, provider policy, pool or qualified offer",
    );
    let executor;
    let (execution, arch, workload) = match (
        info,
        assign.yocto_task.as_ref(),
        assign.yocto_prepare.as_ref(),
    ) {
        (Some(info), None, None) => {
            let execution = match selection.provider {
                ExecutionProvider::Kvm => Execution::NativeKvm,
                ExecutionProvider::Kubernetes => Execution::NativePod,
                ExecutionProvider::Podman => Execution::RootlessPodman,
            };
            let (format, project_boot_verified) =
                preflight(cfg, info, execution, pesign_admitted(selection))?;
            (
                execution,
                info.arch.as_ref().context("missing build architecture")?,
                FrozenWorkload::Package {
                    format,
                    project_boot_verified,
                },
            )
        }
        (None, _, _) => {
            let context = match (&assign.yocto_task, &assign.yocto_prepare) {
                (Some(task), None) => task.execution.as_ref(),
                (None, Some(task)) => task.execution.as_ref(),
                _ => bail!("invalid Yocto assignment payload"),
            }
            .context("missing Yocto execution context")?;
            let release = match WireYoctoRelease::try_from(context.release)? {
                WireYoctoRelease::Scarthgap => YoctoRelease::Scarthgap,
                _ => bail!("unsupported Yocto executor release"),
            };
            executor = YoctoExecutor {
                release,
                manifest_digest: context
                    .executor_image
                    .strip_prefix("sha256:")
                    .context("missing Yocto executor manifest digest")?
                    .try_into()?,
            };
            (
                Execution::Yocto,
                &selection.offer.arch,
                if assign.yocto_task.is_some() {
                    FrozenWorkload::Yocto {
                        executor: &executor,
                    }
                } else {
                    FrozenWorkload::YoctoPrepare {
                        executor: &executor,
                        schema_version: assign
                            .yocto_prepare
                            .as_ref()
                            .context("missing Yocto preparation")?
                            .schema_version,
                    }
                },
            )
        }
        _ => bail!("invalid execution assignment payload"),
    };
    let policy = EffectivePolicy {
        execution_provider: selection.execution_provider,
        ..Default::default()
    };
    let requirement = ExecutionRequirement {
        arch,
        workload,
        required_features: &selection.required_features,
        charged: ubs_model::types::ResourceVector {
            disk_bytes,
            ..Default::default()
        },
        authorized_pool: &selection.pool,
        policy: &policy,
    };
    ExecutionSession {
        capabilities,
        pool,
        policy_labels: &policy.capabilities,
        badhost: false,
    }
    .check_session(&requirement)?;
    ensure!(
        selection.offer.matches(&requirement),
        "selection does not match the assignment payload"
    );
    Ok(execution)
}

fn preflight(
    cfg: &WorkerConfig,
    info: &BuildInfo,
    execution: Execution,
    pesign_admitted: bool,
) -> Result<(PackageFormat, bool)> {
    match execution {
        Execution::NativeKvm => {
            let plan = executor::validate(cfg, info, pesign_admitted, execution)?;
            let mut boot = info
                .build_dependencies
                .iter()
                .filter(|dep| dep.name.as_deref() == Some("kernel-ubs"));
            let project_boot_verified = boot.next().is_some_and(|dep| {
                let allowed_repository = dep
                    .project
                    .as_ref()
                    .zip(dep.repository.as_ref())
                    .is_some_and(|(project, repository)| {
                        (info.project.as_ref() == Some(project)
                            && info.repository.as_ref() == Some(repository))
                            || info.paths.iter().any(|path| {
                                path.project.as_deref() == Some(project.as_str())
                                    && path.repository.as_deref() == Some(repository.as_str())
                            })
                    });
                allowed_repository
                    && boot.all(|repeat| repeat == dep)
                    && crate::inputs::frozen_startup(&plan, dep)
            });
            Ok((plan.package_format(), project_boot_verified))
        }
        Execution::NativePod => {
            let plan = args::validate_pod_for_arch(&cfg.worker.hostarch, info)?;
            ensure!(
                cfg.admits_package(plan.package_format()),
                "recipe format is not enabled in the worker Package profile"
            );
            Ok((plan.package_format(), false))
        }
        Execution::RootlessPodman => {
            ensure!(!pesign_admitted, "Podman excludes PESIGN");
            let plan = executor::validate(cfg, info, false, execution)?;
            Ok((plan.package_format(), false))
        }
        Execution::Yocto => bail!("Yocto has no Package build plan"),
    }
}

struct Assignment {
    job_id: u64,
    attempt: u32,
    generation: u64,
    lease: Lease,
    charge: ResourceVector,
    // Keep the original selection through terminal reporting and lease rollover.
    // An invalid recovery record is retained only for cleanup.
    selection: Option<Selection>,
    wire_grant: Option<ResourceGrant>,
    disabled_checks: bool,
    package_input: Option<[u8; 32]>,
    yocto_task: Option<Arc<YoctoTask>>,
    yocto_prepare: Option<Arc<YoctoPrepareTask>>,
    yocto_sequence: Option<u64>,
    start: Start,
    work: Work,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Start {
    Pending,
    Scheduled,
    Reported,
}

enum Work {
    Reserved,
    Running(slot::Handle),
    Terminal { report: Terminal, queued: bool },
    Quarantined,
}

enum Terminal {
    Finished(JobFinished),
    Rejected(RejectReason),
}

enum Lease {
    Held(Expiry),
    AwaitingResume(Option<Instant>),
    Rejected,
}

#[derive(Clone, Copy)]
struct Expiry {
    unix_seconds: u64,
    deadline: Instant,
}

struct Grant {
    id: u64,
    expires_at: u64,
    token: String,
}

impl Grant {
    fn validate(self) -> Option<(Expiry, CapabilityToken)> {
        let token = CapabilityToken::try_from(self.token).ok()?;
        let reference = Instant::now();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
        let remaining = Duration::from_secs(self.expires_at).checked_sub(now)?;
        if self.id == 0 || remaining.is_zero() {
            return None;
        }
        let deadline = reference.checked_add(remaining)?;
        Some((
            Expiry {
                unix_seconds: self.expires_at,
                deadline,
            },
            token,
        ))
    }
}

impl Assignment {
    fn offer_is_current(&self, capabilities: &ExecutionCapabilities, pool: &str) -> bool {
        self.selection.as_ref().is_some_and(|selection| {
            let disk_bytes = self
                .wire_grant
                .and_then(|grant| grant.charged)
                .map(|charge| charge.disk_bytes);
            offer_is_current(selection, capabilities, pool, disk_bytes)
        })
    }

    fn session_compatible(&self, sink: SessionSink<'_>) -> bool {
        self.offer_is_current(sink.capabilities, sink.pool)
            && self
                .yocto_task
                .as_ref()
                .is_none_or(|task| sink.validates_yocto(task))
            && self
                .yocto_prepare
                .as_ref()
                .is_none_or(|task| sink.validates_preparation(task))
    }

    fn deadline(&self, resume_deadline: Option<Instant>) -> Option<Instant> {
        match &self.lease {
            Lease::Held(expiry) => Some(expiry.deadline),
            Lease::AwaitingResume(Some(deadline)) => {
                Some(resume_deadline.map_or(*deadline, |resume| (*deadline).min(resume)))
            }
            Lease::AwaitingResume(None) => resume_deadline,
            Lease::Rejected => None,
        }
    }

    fn renew(&mut self, index: u32, grant: Grant, runtime: Option<&Runtime>) -> Result<()> {
        let id = grant.id;
        match &self.lease {
            Lease::Rejected => return Ok(()),
            Lease::Held(Expiry { deadline, .. }) | Lease::AwaitingResume(Some(deadline))
                if Instant::now() >= *deadline =>
            {
                self.reject();
                return Ok(());
            }
            Lease::AwaitingResume(_) if id <= self.generation => return Ok(()),
            Lease::Held(expiry)
                if id == self.generation && grant.expires_at < expiry.unix_seconds =>
            {
                return Ok(());
            }
            _ if id < self.generation => return Ok(()),
            _ => {}
        }
        let Some((expiry, token)) = grant.validate() else {
            tracing::debug!("ignoring invalid lease renewal");
            if id > self.generation {
                // The previous generation has been superseded even if the
                // replacement credential is unusable.
                self.reject();
            }
            return Ok(());
        };
        if id != self.generation {
            if let Some(runtime) = runtime {
                slot::persist_lease(runtime, index, id)
                    .map_err(|source| PersistenceError { index, source })?;
            }
            if let Work::Terminal {
                report: Terminal::Rejected(_),
                queued,
            } = &mut self.work
            {
                *queued = false;
            }
            if let Some(sequence) = &mut self.yocto_sequence {
                *sequence = 0;
            }
        }
        if let Work::Running(handle) = &self.work {
            handle.resume(
                slot::LeaseConnection {
                    id,
                    deadline: expiry.deadline,
                },
                token,
            );
        }
        self.generation = id;
        self.lease = Lease::Held(expiry);
        Ok(())
    }

    fn reject(&mut self) {
        self.lease = Lease::Rejected;
        if let Work::Running(handle) = &self.work {
            handle.invalidate();
        }
    }

    fn stop(&self, mode: CancelMode) {
        if let Work::Running(handle) = &self.work {
            handle.stop(mode);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::executor::VmType;
    use std::borrow::Cow;
    use std::sync::LazyLock;
    use ubs_buildrecipe::prjconf::{BuildConfigContext, ConfigLayer, concat_configs_for_arches};
    use ubs_model::types::{DiskClass, ExecutionClass, ExecutionOffer, ExecutionProviderPolicy};

    const JOB: u64 = 27;
    const ATTEMPT: u32 = 2;
    const GENERATION: u64 = 4;
    const TOKEN: &str = "ubscap.fixture.original";
    const RENEWED: &str = "ubscap.fixture.renewed";

    #[test]
    fn welcome_requires_the_exact_session_revision() -> Result<()> {
        let mut welcome = Welcome {
            session_id: "fixture".to_owned(),
            protocol_revision: WORKER_PROTOCOL_REVISION,
            heartbeat_interval: 1,
        };
        for revision in (0..WORKER_PROTOCOL_REVISION).chain([WORKER_PROTOCOL_REVISION + 1]) {
            welcome.protocol_revision = revision;
            assert!(validate_welcome(&welcome).is_err());
        }
        welcome.protocol_revision = WORKER_PROTOCOL_REVISION;
        validate_welcome(&welcome)?;
        Ok(())
    }

    struct Observe {
        lease: watch::Receiver<Option<slot::LeaseConnection>>,
        cap: watch::Receiver<CapabilityToken>,
        cancel: watch::Receiver<CancelMode>,
    }

    fn fixture() -> Result<(Slots, Observe)> {
        let (expiry, _) = grant(GENERATION, TOKEN)
            .validate()
            .context("invalid fixture grant")?;
        let (lease_tx, lease) = watch::channel(Some(slot::LeaseConnection {
            id: GENERATION,
            deadline: expiry.deadline,
        }));
        let (cap_tx, cap) = watch::channel(CapabilityToken::try_from(TOKEN.to_owned())?);
        let (cancel_tx, cancel) = watch::channel(CancelMode::Unspecified);
        let mut slots = Slots::new(1);
        slots.entries[0] = Some(Assignment {
            job_id: JOB,
            attempt: ATTEMPT,
            generation: GENERATION,
            lease: Lease::Held(expiry),
            charge: vector(1),
            selection: Some(package_selection(VmType::Kvm, "test")),
            wire_grant: Some(resource_grant()),
            disabled_checks: false,
            package_input: Some(Sha256::digest(buildinfo("sample.spec", "Type: spec")).into()),
            yocto_task: None,
            yocto_prepare: None,
            yocto_sequence: None,
            start: Start::Reported,
            work: Work::Running(slot::Handle {
                lease: lease_tx,
                cap: cap_tx,
                cancel: cancel_tx,
            }),
        });
        Ok((slots, Observe { lease, cap, cancel }))
    }

    fn vector(cpus: u64) -> ResourceVector {
        ResourceVector {
            cpu_millis: cpus * 1_000,
            memory_bytes: cpus * resources::MIB,
            disk_bytes: cpus * resources::MIB,
        }
    }

    fn resource_fixture() -> Resources {
        Resources::fixture(vector(2))
    }

    fn resource_grant() -> ResourceGrant {
        ResourceGrant {
            charged: Some(vector(1)),
            jobs: 1,
            cpu_limit_millis: 1_000,
        }
    }

    fn config_fixture(vm: VmType) -> WorkerConfig {
        let provider = match vm {
            VmType::Kvm => "provider: {kind: kvm, kvm: {vm: {}, budget: {}}}\n",
            VmType::Kube => {
                r"
provider:
  kind: kubernetes
  kubernetes:
    namespace: ubs-builds
    owner: test
    apparmor_profile: ubs-pod-build
    storage_ip: 10.0.0.1
    storage_hostname: storage.example
    node_selector: {ubs.io.node-restriction.kubernetes.io/build: 'true'}
"
            }
            VmType::Podman => "provider: {kind: podman, podman: {userns_size: 65536}}\n",
        };
        let package = if vm == VmType::Podman {
            "  package: {formats: [rpm], images: {rpm: 'registry.example/rpm:stable'}}\n"
        } else {
            "  package: {formats: [rpm, deb, arch, apk]}\n"
        };
        let yaml = r#"
worker: {id: worker, pool: test, hostarch: x86_64}
gateway: {url: 'https://gateway.example'}
oidc: {issuer: 'https://idp.example', client_id: test, client_secret_file: /unused}
storage: {trusted_origins: ['https://storage.example']}
build: {root_dir: /unused/build}
cache: {dir: /unused/cache}
workloads:
"#;
        serde_saphyr::from_str(&[yaml, package, provider].concat()).expect("valid worker fixture")
    }

    #[test]
    fn initial_and_reconnect_native_hello_advertise_only_the_host_architecture() -> Result<()> {
        let base = crate::hostinfo::hello(&config_fixture(VmType::Kvm), &resource_fixture())?;
        let (mut slots, _observed) = fixture()?;
        let mut assignment = slots.entries[0].take();
        for reconnect in [false, true] {
            if reconnect {
                slots.entries[0] = assignment.take();
                slots.disconnected();
            }
            let mut opening = slots.queue_hello(base.clone(), package_capabilities(VmType::Kvm))?;
            let Some(Outgoing::Hello(hello)) = opening.requests.try_recv()?.body.message else {
                bail!("expected Hello");
            };
            assert_eq!(hello.buildarch, ["x86_64"]);
            assert_eq!(
                hello.resume.first().map(|job| job.job_id),
                reconnect.then_some(JOB)
            );
        }
        Ok(())
    }

    fn capabilities(selection: &Selection) -> ExecutionCapabilities {
        let arch = selection.offer.arch.clone();
        ExecutionCapabilities::new(
            selection.provider,
            selection.execution_class,
            arch.clone(),
            vec![arch],
            vec![selection.offer.clone()],
        )
        .expect("valid fixture offer")
    }

    pub(super) fn package_selection(vm: VmType, pool: &str) -> Selection {
        let (provider, execution_class, execution_provider, disk_class) = match vm {
            VmType::Kvm => (
                ExecutionProvider::Kvm,
                ExecutionClass::Kvm,
                ExecutionProviderPolicy::Kvm,
                DiskClass::Dynamic {
                    min_bytes: resources::MIB,
                    max_bytes: 4 * resources::MIB,
                    step_bytes: resources::MIB,
                },
            ),
            VmType::Kube => (
                ExecutionProvider::Kubernetes,
                ExecutionClass::Container,
                ExecutionProviderPolicy::Auto,
                DiskClass::Dynamic {
                    min_bytes: resources::MIB,
                    max_bytes: 68 * resources::MIB,
                    step_bytes: resources::MIB,
                },
            ),
            VmType::Podman => (
                ExecutionProvider::Podman,
                ExecutionClass::Container,
                ExecutionProviderPolicy::Auto,
                DiskClass::Fixed {
                    bytes: 15 * 1024 * resources::MIB,
                },
            ),
        };
        Selection {
            provider,
            execution_class,
            execution_provider,
            pool: pool.into(),
            required_features: Vec::new(),
            offer: ExecutionOffer {
                arch: "x86_64".parse().expect("fixture architecture"),
                workload: OfferedWorkload::Package {
                    format: PackageFormat::Rpm,
                },
                disk_classes: vec![disk_class],
                features: Vec::new(),
            },
        }
    }

    pub(super) fn package_capabilities(vm: VmType) -> &'static ExecutionCapabilities {
        static KVM: LazyLock<ExecutionCapabilities> =
            LazyLock::new(|| capabilities(&package_selection(VmType::Kvm, "test")));
        static KUBE: LazyLock<ExecutionCapabilities> =
            LazyLock::new(|| capabilities(&package_selection(VmType::Kube, "test")));
        match vm {
            VmType::Kvm => &KVM,
            VmType::Kube => &KUBE,
            _ => unreachable!(),
        }
    }

    fn yocto_selection() -> Selection {
        let mut selection = package_selection(VmType::Kvm, "test");
        selection.offer.workload = OfferedWorkload::Yocto {
            executor: YoctoExecutor {
                release: YoctoRelease::Scarthgap,
                manifest_digest: "a".repeat(64).try_into().expect("fixture SHA-256"),
            },
            prepare_schemas: Vec::new(),
        };
        selection
    }

    fn session_sink(outbox: &Outbox) -> SessionSink<'_> {
        SessionSink {
            outbox,
            telemetry: None,
            capabilities: package_capabilities(VmType::Kvm),
            pool: "test",
            persistence: None,
            yocto: None,
        }
    }

    fn pod_sink(outbox: &Outbox) -> SessionSink<'_> {
        SessionSink {
            capabilities: package_capabilities(VmType::Kube),
            ..session_sink(outbox)
        }
    }

    fn resume_tuple() -> ResumeJob {
        ResumeJob {
            job_id: JOB,
            attempt: ATTEMPT,
            lease_id: GENERATION,
        }
    }

    fn grant(id: u64, token: &str) -> Grant {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("test system clock must be after the Unix epoch")
            .as_secs();
        Grant {
            id,
            expires_at: now + 600,
            token: token.to_owned(),
        }
    }

    fn renewed(id: u64, token: &str) -> LeaseRenewed {
        let grant = grant(id, token);
        LeaseRenewed {
            job_id: JOB,
            attempt: ATTEMPT,
            lease_id: grant.id,
            lease_expires_at: grant.expires_at,
            capability_token: grant.token,
        }
    }

    fn assign(job_id: u64, id: u64, token: &str) -> AssignJob {
        let grant = grant(id, token);
        AssignJob {
            job_id,
            attempt: ATTEMPT,
            lease_id: grant.id,
            lease_expires_at: grant.expires_at,
            capability_token: grant.token,
            buildinfo: buildinfo("sample.spec", "Type: spec"),
            selection: Some(package_selection(VmType::Kvm, "test").to_wire()),
            grant: Some(resource_grant()),
            ..Default::default()
        }
    }

    pub(super) fn buildinfo(recipe: &str, config: &str) -> Vec<u8> {
        let startup = if recipe.ends_with(".spec") {
            r#"<bdep name="kernel-ubs" version="1" release="1" arch="x86_64" project="Replay" repository="standard" repoarch="x86_64" package="kernel-ubs" binary="kernel-ubs-1-1.x86_64.rpm" hdrmd5="bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb" vminstall="1"/>"#
        } else {
            ""
        };
        format!(
            r#"<buildinfo project="Replay" package="sample" repository="standard">
<arch>x86_64</arch><srcmd5>aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa</srcmd5>
<file>{recipe}</file><config><![CDATA[{config}]]></config>
{startup}
</buildinfo>"#,
        )
        .into_bytes()
    }

    /// Raw SLFO, then SLFO with the bootstrap and consumer configs as nearest layers.
    pub(crate) fn slfo_project_configs() -> [Cow<'static, str>; 3] {
        const SLFO: &str = include_str!("../../../../deploy/staging/seed/slfo.prjconf");
        const BOOTSTRAP: &str =
            include_str!("../../../../deploy/worker/kernel-ubs/rpm/bootstrap.prjconf");
        const CONSUMER: &str =
            include_str!("../../../../deploy/worker/kernel-ubs/rpm/consumer.prjconf");

        let merge = |config| {
            let context = BuildConfigContext {
                project: "Replay",
                repository: "standard",
                instance_name: "fixture",
                vendor_project: "Replay",
                download_url: None,
            };
            let layers = [
                ConfigLayer {
                    project: context.project,
                    repository: context.repository,
                    config,
                },
                ConfigLayer {
                    project: "SUSE:SLFO:1.2",
                    repository: "standard",
                    config: SLFO,
                },
            ];
            Cow::Owned(concat_configs_for_arches(
                &context,
                &layers,
                [b"x86_64".as_slice()],
            ))
        };
        [Cow::Borrowed(SLFO), merge(BOOTSTRAP), merge(CONSUMER)]
    }

    #[test]
    fn slfo_project_configs_admit_native_kvm_and_rootless_podman() -> Result<()> {
        let kvm = config_fixture(VmType::Kvm);
        let podman = config_fixture(VmType::Podman);
        let [raw, bootstrap, consumer] = slfo_project_configs();
        for (label, config, project_boot) in [
            ("raw SLFO", raw, false),
            ("SLFO + bootstrap", bootstrap, false),
            ("SLFO + consumer", consumer, true),
        ] {
            // These are synthetic assignments. Only the consumer fixture selects kernel-ubs.
            let mut info = crate::pod::parse_buildinfo(&buildinfo("sample.spec", &config))?;
            if !project_boot {
                info.build_dependencies.clear();
            }
            let kvm_result = preflight(&kvm, &info, Execution::NativeKvm, false)
                .with_context(|| format!("native KVM rejected {label}"))?;
            assert_eq!(kvm_result, (PackageFormat::Rpm, project_boot), "{label}");
            let podman_result = preflight(&podman, &info, Execution::RootlessPodman, false)
                .with_context(|| format!("rootless Podman rejected {label}"))?;
            assert_eq!(podman_result, (PackageFormat::Rpm, false), "{label}");
        }
        Ok(())
    }

    #[test]
    fn native_preflight_accepts_vm_filesystem_hints_without_changing_project_boot() -> Result<()> {
        let info = crate::pod::parse_buildinfo(&buildinfo(
            "sample.spec",
            "Type: spec\nBuildFlags: vmfstype:ext4 vmfsoptions:nodirindex",
        ))?;
        for (vm, execution, project_boot) in [
            (VmType::Kvm, Execution::NativeKvm, true),
            (VmType::Podman, Execution::RootlessPodman, false),
        ] {
            assert_eq!(
                preflight(&config_fixture(vm), &info, execution, false)?,
                (PackageFormat::Rpm, project_boot),
            );
        }
        Ok(())
    }

    #[test]
    fn preflight_uses_recipe_format_independent_of_publisher_repotype() -> Result<()> {
        let kvm = config_fixture(VmType::Kvm);
        let pod = config_fixture(VmType::Kube);
        let podman = config_fixture(VmType::Podman);
        for (recipe, config, format) in [
            (
                "sample.spec",
                "Type: spec\nRepotype: debian",
                PackageFormat::Rpm,
            ),
            (
                "sample.dsc",
                "Type: deb\nRepotype: rpm-md",
                PackageFormat::Deb,
            ),
            ("PKGBUILD", "Type: arch\nRepotype: apk", PackageFormat::Arch),
            (
                "APKBUILD",
                "Type: apk\nBinarytype: apk\nRepotype: apk deb",
                PackageFormat::Apk,
            ),
        ] {
            let info = crate::pod::parse_buildinfo(&buildinfo(recipe, config))?;
            for (worker, execution) in [
                (&kvm, Execution::NativeKvm),
                (&pod, Execution::NativePod),
                (&podman, Execution::RootlessPodman),
            ] {
                if execution == Execution::RootlessPodman && format != PackageFormat::Rpm {
                    // The Podman fixture only has an RPM tooling image.
                    continue;
                }
                let (actual, _) = preflight(worker, &info, execution, false)
                    .with_context(|| format!("{execution:?} rejected {recipe}"))?;
                assert_eq!(actual, format, "{recipe} via {execution:?}");
            }
        }
        Ok(())
    }

    #[test]
    fn preflight_accepts_module_expansion_metadata() -> Result<()> {
        let mut info = crate::pod::parse_buildinfo(&buildinfo(
            "sample.spec",
            "Type: spec\nExpandFlags: module:example:1",
        ))?;
        info.modules.push("example:1".into());
        for (vm, execution, project_boot) in [
            (VmType::Kvm, Execution::NativeKvm, true),
            (VmType::Podman, Execution::RootlessPodman, false),
        ] {
            assert_eq!(
                preflight(&config_fixture(vm), &info, execution, false)?,
                (PackageFormat::Rpm, project_boot),
            );
        }
        Ok(())
    }

    fn unexpected_start(_: u32, _: AssignJob, _: CapabilityToken, _: slot::Launch) -> slot::Handle {
        panic!("an assignment that wasn't accepted tried to start a slot")
    }

    fn sample_disk_use(slots: &mut Slots, percent: u64) -> bool {
        slots
            .disk
            .as_mut()
            .expect("fixture has disk watermarks")
            .sample_with(std::path::Path::new("."), |_| {
                Ok((100, 100 - percent, 4096, 100, 100))
            })
    }

    #[test]
    fn podman_write_below_high_watermark_does_not_cost_a_slot() -> Result<()> {
        const GIB: u64 = 1024 * resources::MIB;
        const BLOCK: u64 = 4096;
        let mut config = config_fixture(VmType::Podman);
        config.worker.slots = 2;
        config.capacity = Some(crate::config::Capacity {
            cpu_millis: None,
            memory: None,
            disk: Some(20 * 1024),
            cpu_overcommit_ratio: 1.0,
            memory_overcommit_ratio: 1.0,
        });
        let resources = Resources::local_disk_fixture(&config, vector(2), 32 * GIB, 20 * GIB)?;
        let charge = ResourceVector {
            disk_bytes: 10 * GIB,
            ..vector(1)
        };
        let mut selection = package_selection(VmType::Podman, "test");
        selection.offer.disk_classes = vec![DiskClass::Fixed {
            bytes: charge.disk_bytes,
        }];
        let capabilities = capabilities(&selection);
        let job = |id| AssignJob {
            selection: Some(selection.to_wire()),
            grant: Some(ResourceGrant {
                charged: Some(charge),
                jobs: 1,
                cpu_limit_millis: charge.cpu_millis,
            }),
            ..assign(id, GENERATION, TOKEN)
        };
        let (outbox, mut rx) = mpsc::channel(8);
        let sink = SessionSink {
            capabilities: &capabilities,
            ..session_sink(&outbox)
        };
        let mut slots = Slots::new(2);
        let disk = slots.disk.insert(DiskPressure::new(75, 85));
        let sample = |free| Ok((32 * GIB / BLOCK, free, BLOCK, 100, 100));
        let disk_path = std::path::Path::new(".");
        assert!(!disk.sample_with(disk_path, |_| sample(20 * GIB / BLOCK)));

        for (index, available) in [(0, charge), (1, ResourceVector::default())] {
            if index == 1 {
                let disk = slots.disk.as_mut().context("missing disk pressure")?;
                assert!(!disk.sample_with(disk_path, |_| sample(20 * GIB / BLOCK - 1)));
                slots.advertise(sink, &resources, Mode::Accepting)?;
                assert_eq!(rx.try_recv()?.body, ready(1, charge));
            }
            let handle = take_handle(&mut fixture()?.0)?;
            let job_id = JOB + u64::from(index);
            slots.assign(
                sink,
                &resources,
                &config,
                Mode::Accepting,
                job(job_id),
                |_, _, _, _| handle,
            )?;
            assert_eq!(
                rx.try_recv()?.body,
                request(Outgoing::JobStarted(JobStarted {
                    job_id,
                    attempt: ATTEMPT,
                    slot: index,
                }))
            );
            assert_eq!(rx.try_recv()?.body, ready(1 - index, available));
        }

        slots.assign(
            sink,
            &resources,
            &config,
            Mode::Accepting,
            job(JOB + 2),
            unexpected_start,
        )?;
        assert_eq!(
            rx.try_recv()?.body,
            request(Outgoing::RejectJob(RejectJob {
                job_id: JOB + 2,
                attempt: ATTEMPT,
                lease_id: GENERATION,
                reason: RejectReason::InsufficientResources.into(),
            }))
        );
        Ok(())
    }

    #[test]
    fn disk_pressure_rejects_late_assignments_without_fencing_work() -> Result<()> {
        let (mut slots, observe) = fixture()?;
        slots.entries.push(None);
        slots.disk = Some(DiskPressure::new(75, 85));
        let (outbox, mut rx) = mpsc::channel(8);
        let sink = session_sink(&outbox);
        let resources = resource_fixture();
        let config = config_fixture(VmType::Kvm);

        assert!(!sample_disk_use(&mut slots, 84));
        slots.advertise(sink, &resources, Mode::Accepting)?;
        assert_eq!(rx.try_recv()?.body, ready(1, vector(1)));
        assert!(sample_disk_use(&mut slots, 85));
        slots.advertise(sink, &resources, Mode::Accepting)?;
        let zero = ready(0, ResourceVector::default());
        assert_eq!(rx.try_recv()?.body, zero);

        let late_job = JOB + 1;
        slots.assign(
            sink,
            &resources,
            &config,
            Mode::Accepting,
            assign(late_job, GENERATION, TOKEN),
            unexpected_start,
        )?;
        assert_eq!(
            rx.try_recv()?.body,
            request(Outgoing::RejectJob(RejectJob {
                job_id: late_job,
                attempt: ATTEMPT,
                lease_id: GENERATION,
                reason: RejectReason::InsufficientResources.into(),
            })),
        );
        assert_eq!(rx.try_recv()?.body, zero);
        slots.send_heartbeat(&outbox)?;
        let Some(Outgoing::Heartbeat(heartbeat)) = rx.try_recv()?.body.message else {
            bail!("expected a heartbeat during disk pressure");
        };
        assert_eq!(heartbeat.slots[0].job_id, JOB);
        assert_eq!(heartbeat.slots[0].state, i32::from(SlotState::Busy));
        slots.disconnected();
        assert_eq!(slots.resume()[0].job_id, JOB);
        assert!(!sample_disk_use(&mut slots, 80));
        slots.advertise(sink, &resources, Mode::Accepting)?;
        assert_eq!(rx.try_recv()?.body, zero);
        slots.assign(
            sink,
            &resources,
            &config,
            Mode::Accepting,
            assign(JOB, GENERATION + 1, RENEWED),
            unexpected_start,
        )?;
        assert_eq!(
            observe.lease.borrow().as_ref().map(|lease| lease.id),
            Some(GENERATION + 1)
        );
        assert_eq!(*observe.cancel.borrow(), CancelMode::Unspecified);
        slots.finished(0, finished(true));
        slots.report(&outbox)?;
        let terminal = rx.try_recv()?;
        assert_eq!(
            terminal.body,
            request(Outgoing::JobFinished(finished(true)))
        );
        slots.reported(terminal.receipt.context("missing terminal receipt")?, None)?;
        assert_eq!(slots.free(), 2);
        Ok(())
    }

    #[test]
    fn idle_disk_recovery_advertises_capacity_without_bypassing_cooldown() -> Result<()> {
        let (outbox, mut rx) = mpsc::channel(4);
        let mut slots = Slots::new(1);
        slots.disk = Some(DiskPressure::new(75, 85));
        let sink = session_sink(&outbox);
        let resources = resource_fixture();
        assert!(sample_disk_use(&mut slots, 85));
        slots.advertise(sink, &resources, Mode::Accepting)?;
        assert_eq!(rx.try_recv()?.body, ready(0, ResourceVector::default()));
        assert!(!sample_disk_use(&mut slots, 80));

        let now = Instant::now();
        slots.cooldown_until = Some(now);
        assert!(sample_disk_use(&mut slots, 75));
        slots.advertise(sink, &resources, Mode::Accepting)?;
        assert_eq!(rx.try_recv()?.body, ready(0, ResourceVector::default()));
        assert!(slots.clear_elapsed_cooldown(now));
        slots.advertise(sink, &resources, Mode::Accepting)?;
        assert_eq!(rx.try_recv()?.body, ready(1, vector(2)));
        let handle = take_handle(&mut fixture()?.0)?;
        slots.assign(
            sink,
            &resources,
            &config_fixture(VmType::Kvm),
            Mode::Accepting,
            assign(JOB, GENERATION, TOKEN),
            |_, _, _, _| handle,
        )?;
        assert_eq!(rx.try_recv()?.body, started());
        assert_eq!(rx.try_recv()?.body, ready(0, vector(1)));
        Ok(())
    }

    #[test]
    fn unconfigured_worker_rejects_yocto_before_start() -> Result<()> {
        let (outbox, mut rx) = mpsc::channel(4);
        let mut slots = Slots::new(1);
        let resources = resource_fixture();
        slots.assign(
            session_sink(&outbox),
            &resources,
            &config_fixture(VmType::Kvm),
            Mode::Accepting,
            AssignJob {
                yocto_task: Some(YoctoTask::default()),
                buildinfo: Vec::new(),
                ..assign(JOB, GENERATION, TOKEN)
            },
            unexpected_start,
        )?;
        assert_eq!(
            rx.try_recv()?.body,
            request(Outgoing::RejectJob(RejectJob {
                job_id: JOB,
                attempt: ATTEMPT,
                lease_id: GENERATION,
                reason: RejectReason::InvalidGrant.into(),
            })),
        );
        assert_eq!(rx.try_recv()?.body, ready(1, vector(2)));
        assert!(rx.try_recv().is_err());
        Ok(())
    }

    #[test]
    fn selection_rejects_missing_boot_evidence_and_grants_outside_the_offer() -> Result<()> {
        let caps = package_capabilities(VmType::Kvm);
        let config = config_fixture(VmType::Kvm);
        let mut job = assign(JOB, GENERATION, TOKEN);
        let selection = parse_selection(&job)?;
        let mut info = crate::pod::parse_buildinfo(&job.buildinfo)?;
        let disk = vector(1).disk_bytes;
        validate_selection(caps, &config, &selection, &job, Some(&info), disk)?;
        assert!(
            validate_selection(caps, &config, &selection, &job, Some(&info), disk + 1).is_err()
        );

        info.build_dependencies.clear();
        assert!(validate_selection(caps, &config, &selection, &job, Some(&info), disk).is_err());

        let (outbox, mut rx) = mpsc::channel(2);
        job.yocto_task = Some(YoctoTask::default());
        let mut slots = Slots::new(1);
        slots.assign(
            session_sink(&outbox),
            &resource_fixture(),
            &config,
            Mode::Accepting,
            job,
            unexpected_start,
        )?;
        assert!(
            matches!(rx.try_recv()?.body.message, Some(Outgoing::RejectJob(rejection))
            if rejection.reason() == RejectReason::InvalidGrant)
        );
        assert_eq!(slots.free(), 1);
        Ok(())
    }

    fn sample(lease_id: u64, unit: &str) -> slot::ProgressUpdate {
        slot::ProgressUpdate {
            slot: 0,
            body: JobProgress {
                job_id: JOB,
                attempt: ATTEMPT,
                lease_id,
                unit: unit.to_owned(),
                completed: 1,
                total: 2,
                sstate_hits: Some(7),
                sstate_queries: Some(10),
                ..Default::default()
            },
        }
    }

    #[test]
    fn progress_is_lossy_control_is_first_and_resume_fences_the_old_lease() -> Result<()> {
        let (outbox, control) = mpsc::channel(1);
        let (telemetry, progress) = mpsc::channel(1);
        let (reported, _) = mpsc::unbounded_channel();
        let mut requests = Requests {
            control,
            progress,
            reported,
        };
        let sink = SessionSink {
            telemetry: Some(&telemetry),
            ..session_sink(&outbox)
        };
        let (mut slots, _) = fixture()?;
        slots.at(0, JOB, ATTEMPT).unwrap().yocto_sequence = Some(0);
        slots.progress(sink, sample(GENERATION, "first"));
        slots.progress(sink, sample(GENERATION, "dropped"));
        slots.send_heartbeat(&outbox)?;
        let cx = &mut TaskContext::from_waker(std::task::Waker::noop());
        assert_eq!(
            Pin::new(&mut requests).poll_next(cx),
            Poll::Ready(Some(request(Outgoing::Heartbeat(slots.heartbeat()))))
        );
        let expected = |generation, unit, sequence| {
            Poll::Ready(Some(request(Outgoing::JobProgress(JobProgress {
                sequence,
                ..sample(generation, unit).body
            }))))
        };
        assert_eq!(
            Pin::new(&mut requests).poll_next(cx),
            expected(GENERATION, "first", 1)
        );
        slots.progress(sink, sample(GENERATION, "second"));
        assert_eq!(
            Pin::new(&mut requests).poll_next(cx),
            expected(GENERATION, "second", 2)
        );

        slots.progress(sink, sample(GENERATION, "stale-queued"));
        slots.disconnected();
        assert!(requests.progress.try_recv()?.into_request().is_none());
        slots.progress(sink, sample(GENERATION, "while-disconnected"));
        assert!(requests.progress.try_recv().is_err());
        slots.renew(renewed(GENERATION + 1, RENEWED), None)?;
        slots.progress(sink, sample(GENERATION, "stale-generation"));
        slots.progress(sink, sample(GENERATION + 1, "resumed"));
        assert_eq!(
            Pin::new(&mut requests).poll_next(cx),
            expected(GENERATION + 1, "resumed", 1)
        );

        slots.progress(sink, sample(GENERATION + 1, "backlogged"));
        slots.progress(sink, sample(GENERATION + 1, "dropped-again"));
        slots.finished(0, finished(true));
        slots.report(&outbox)?;
        assert_eq!(
            Pin::new(&mut requests).poll_next(cx),
            Poll::Ready(Some(request(Outgoing::JobFinished(finished(true)))))
        );
        Ok(())
    }

    fn kube_assignment(job_id: u64, token: &str) -> AssignJob {
        AssignJob {
            selection: Some(package_selection(VmType::Kube, "test").to_wire()),
            grant: Some(ResourceGrant {
                charged: Some(ResourceVector {
                    cpu_millis: 1_000,
                    memory_bytes: 2 * resources::MIB,
                    disk_bytes: 4 * resources::MIB,
                }),
                jobs: 1,
                cpu_limit_millis: 2_000,
            }),
            ..assign(job_id, GENERATION, token)
        }
    }

    const POD_CAPACITY: ResourceVector = ResourceVector {
        cpu_millis: 4_000,
        memory_bytes: 8 * resources::MIB,
        disk_bytes: 70 * resources::MIB,
    };

    const POD_CHARGE: ResourceVector = ResourceVector {
        cpu_millis: 1_000,
        memory_bytes: 2 * resources::MIB,
        disk_bytes: 6 * resources::MIB,
    };

    const POD_REMAINING: ResourceVector = ResourceVector {
        cpu_millis: 3_000,
        memory_bytes: 6 * resources::MIB,
        disk_bytes: 64 * resources::MIB,
    };

    const POD_FREE: ResourceVector = ResourceVector {
        disk_bytes: 68 * resources::MIB,
        ..POD_CAPACITY
    };

    const POD_FREE_WITH_ONE_STARTED: ResourceVector = ResourceVector {
        disk_bytes: 62 * resources::MIB,
        ..POD_REMAINING
    };

    fn pod_resources() -> Resources {
        Resources::pod_fixture(
            POD_CAPACITY,
            ResourceVector {
                disk_bytes: 2 * resources::MIB,
                ..Default::default()
            },
        )
    }

    fn take_handle(slots: &mut Slots) -> Result<slot::Handle> {
        let Work::Running(handle) = slots.entries[0]
            .take()
            .context("missing fixture slot")?
            .work
        else {
            bail!("fixture job must be running");
        };
        Ok(handle)
    }

    fn ready(free_slots: u32, free: ResourceVector) -> SessionRequest {
        request(Outgoing::Ready(Ready {
            free_slots,
            free: Some(free),
        }))
    }

    fn started() -> SessionRequest {
        request(Outgoing::JobStarted(JobStarted {
            job_id: JOB,
            attempt: ATTEMPT,
            slot: 0,
        }))
    }

    fn finished(committed: bool) -> JobFinished {
        JobFinished {
            job_id: JOB,
            attempt: ATTEMPT,
            outcome: if committed {
                JobOutcome::Succeeded
            } else {
                JobOutcome::Badhost
            }
            .into(),
            committed,
        }
    }

    #[test]
    fn short_lived_sessions_back_off_until_one_survives_a_heartbeat_interval() {
        let heartbeat = Duration::from_secs(5);
        let brief_session = Some((heartbeat - Duration::from_millis(1), heartbeat));
        let after_failed_handshake = next_reconnect_delay(Duration::ZERO, None);
        let after_brief_session = next_reconnect_delay(after_failed_handshake, brief_session);
        assert!(after_brief_session > after_failed_handshake);

        let after_flapping = (0..10).fold(after_brief_session, |delay, _| {
            next_reconnect_delay(delay, brief_session)
        });
        assert_eq!(after_flapping, RETRY_MAX);
        assert_eq!(
            next_reconnect_delay(after_flapping, Some((heartbeat, heartbeat))),
            after_failed_handshake,
        );
    }

    #[test]
    fn w1_finished_while_disconnected_is_reported_only_after_resume() -> Result<()> {
        let (mut slots, _) = fixture()?;
        slots.disconnected();
        slots.finished(0, finished(true));
        let (send, mut receive) = mpsc::channel(1);

        slots.report(&send)?;
        assert!(receive.try_recv().is_err());
        assert_eq!(slots.resume(), [resume_tuple()]);
        assert_eq!(slots.free(), 0);

        slots.renew(renewed(GENERATION + 1, RENEWED), None)?;
        slots.report(&send)?;
        let frame = receive.try_recv()?;
        assert_eq!(frame.body, request(Outgoing::JobFinished(finished(true))));
        assert!(slots.reported(
            frame.receipt.context("completion frame lacks receipt")?,
            None,
        )?);
        assert!(slots.resume().is_empty());
        assert_eq!(slots.free(), 1);
        Ok(())
    }

    #[test]
    fn w2_stale_renewal_cannot_resume_but_same_generation_can_rotate_live_capability() -> Result<()>
    {
        let (mut slots, observed) = fixture()?;
        slots.renew(renewed(GENERATION, RENEWED), None)?;
        assert_eq!(observed.cap.borrow().as_str(), RENEWED);

        slots.disconnected();
        slots.renew(renewed(GENERATION, TOKEN), None)?;
        assert_eq!(*observed.lease.borrow(), None);
        assert_eq!(observed.cap.borrow().as_str(), RENEWED);

        slots.renew(renewed(GENERATION + 1, TOKEN), None)?;
        assert_eq!(
            observed.lease.borrow().map(|lease| lease.id),
            Some(GENERATION + 1)
        );
        assert_eq!(observed.cap.borrow().as_str(), TOKEN);
        Ok(())
    }

    #[test]
    fn w2_resume_timeout_discards_and_prevents_late_lease_renewal() -> Result<()> {
        let (mut slots, observed) = fixture()?;
        slots.disconnected();
        let now = Instant::now();
        let deadline = now + Duration::from_secs(2);

        slots.expire(Some(deadline), now);
        assert_eq!(*observed.cancel.borrow(), CancelMode::Unspecified);
        slots.expire(Some(deadline), deadline);
        slots.renew(renewed(GENERATION + 1, RENEWED), None)?;

        assert_eq!(*observed.cancel.borrow(), CancelMode::Discard);
        assert_eq!(*observed.lease.borrow(), None);
        assert_eq!(observed.cap.borrow().as_str(), TOKEN);
        Ok(())
    }

    #[test]
    fn disconnect_cannot_extend_an_expiring_lease() -> Result<()> {
        let (mut slots, observed) = fixture()?;
        let expiry = observed
            .lease
            .borrow()
            .context("lease must be held")?
            .deadline;
        slots.disconnected();
        let resume = expiry + Duration::from_secs(2);
        assert_eq!(slots.deadlines(Some(resume)).next(), Some(expiry));
        assert_eq!(slots.deadlines(None).next(), Some(expiry));
        slots.expire(None, expiry);
        slots.renew(renewed(GENERATION + 1, TOKEN), None)?;
        assert_eq!(*observed.cancel.borrow(), CancelMode::Discard);
        assert!(observed.lease.borrow().is_none());
        Ok(())
    }

    #[test]
    fn native_attempts_start_and_resume_with_frozen_check_policy() -> Result<()> {
        let resources = resource_fixture();
        let config = config_fixture(VmType::Kvm);
        for disabled in [false, true] {
            let (mut running, observed) = fixture()?;
            let handle = take_handle(&mut running)?;
            let (outbox, mut rx) = mpsc::channel(4);
            let sink = session_sink(&outbox);
            let mut slots = Slots::new(1);
            let assignment = |generation, token, disable: bool| {
                let mut job = assign(JOB, generation, token);
                let check = u8::from(!disable);
                job.buildinfo = String::from_utf8(job.buildinfo)
                    .expect("buildinfo fixture is UTF-8")
                    .replace(
                        "</buildinfo>",
                        &format!("<check>{check}</check></buildinfo>"),
                    )
                    .into_bytes();
                job
            };
            slots.assign(
                sink,
                &resources,
                &config,
                Mode::Accepting,
                assignment(GENERATION, TOKEN, disabled),
                |_, job, _, _| {
                    assert_eq!(
                        crate::pod::parse_buildinfo(&job.buildinfo).unwrap().check,
                        Some(!disabled)
                    );
                    handle
                },
            )?;
            assert_eq!(rx.try_recv()?.body, started());
            assert_eq!(rx.try_recv()?.body, ready(0, vector(1)));
            slots.disconnected();
            let mut opening = slots.queue_hello(
                Hello {
                    slots: 1,
                    pool: "test".into(),
                    protocol_revision: WORKER_PROTOCOL_REVISION,
                    ..Hello::default()
                },
                sink.capabilities,
            )?;
            let Some(Outgoing::Hello(hello)) = opening.requests.try_recv()?.body.message else {
                bail!("expected Hello");
            };
            assert_eq!(hello.resume, [resume_tuple()]);
            assert_eq!(*observed.cancel.borrow(), CancelMode::Unspecified);

            slots.assign(
                sink,
                &resources,
                &config,
                Mode::Draining,
                assignment(GENERATION + 1, RENEWED, !disabled),
                unexpected_start,
            )?;
            assert_eq!(
                rx.try_recv()?.body,
                request(Outgoing::RejectJob(RejectJob {
                    job_id: JOB,
                    attempt: ATTEMPT,
                    lease_id: GENERATION + 1,
                    reason: RejectReason::InvalidGrant.into(),
                }))
            );
            assert!(observed.lease.borrow().is_none());
            slots.assign(
                sink,
                &resources,
                &config,
                Mode::Draining,
                assignment(GENERATION + 2, RENEWED, disabled),
                unexpected_start,
            )?;
            assert_eq!(
                observed.lease.borrow().map(|lease| lease.id),
                Some(GENERATION + 2)
            );
            assert!(
                rx.try_recv().is_err(),
                "resume must not report another start"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn yocto_reconnect_keeps_frozen_check_policy() -> Result<()> {
        let resources = resource_fixture();
        {
            let vm = VmType::Kvm;
            let root = tempfile::tempdir()?;
            let host = crate::yocto::test_host(root.path(), vm).await?;
            let config = config_fixture(vm);
            let (outbox, mut rx) = mpsc::channel(4);
            let selection = yocto_selection();
            let capabilities = capabilities(&selection);
            let sink = SessionSink {
                capabilities: &capabilities,
                yocto: Some(&host),
                ..session_sink(&outbox)
            };
            let (mut slots, observed) = fixture()?;
            let mut task = crate::yocto::test_task();
            task.check_policy
                .as_mut()
                .context("missing fixture check policy")?
                .project_enabled = Some(false);
            let entry = slots.at(0, JOB, ATTEMPT).context("missing running slot")?;
            entry.selection = Some(selection.clone());
            entry.yocto_task = Some(Arc::new(task.clone()));
            entry.yocto_sequence = Some(0);
            slots.disconnected();

            let mut renewed = assign(JOB, GENERATION + 1, RENEWED);
            renewed.selection = Some(selection.to_wire());
            renewed.buildinfo.clear();
            renewed.yocto_task = Some(task.clone());
            slots.assign(
                sink,
                &resources,
                &config,
                Mode::Draining,
                renewed.clone(),
                unexpected_start,
            )?;
            assert_eq!(observed.cap.borrow().as_str(), RENEWED);
            assert!(!slots.report_starts(&outbox)?);
            assert!(
                rx.try_recv().is_err(),
                "resume must not report another start"
            );

            task.check_policy
                .as_mut()
                .context("missing fixture check policy")?
                .project_enabled = Some(true);
            renewed.yocto_task = Some(task);
            renewed.lease_id += 1;
            slots.assign(
                sink,
                &resources,
                &config,
                Mode::Draining,
                renewed,
                unexpected_start,
            )?;
            assert_eq!(
                rx.try_recv()?.body,
                request(Outgoing::RejectJob(RejectJob {
                    job_id: JOB,
                    attempt: ATTEMPT,
                    lease_id: GENERATION + 2,
                    reason: RejectReason::InvalidGrant.into(),
                }))
            );
            assert_eq!(*observed.cancel.borrow(), CancelMode::Discard);
        }
        Ok(())
    }

    #[test]
    fn unconfirmed_cleanup_cannot_publish_resume_or_return_capacity() -> Result<()> {
        let (mut slots, observed) = fixture()?;
        let resources = resource_fixture();
        let (outbox, mut rx) = mpsc::channel(4);
        assert!(slots.quarantine(0, JOB, ATTEMPT));
        assert!(!slots.quarantine(0, JOB, ATTEMPT));
        assert!(!slots.finished(0, finished(true)));
        assert_eq!(*observed.cancel.borrow(), CancelMode::Discard);
        assert!(slots.resume().is_empty());
        assert!(slots.heartbeat().slots.is_empty());
        slots.report(&outbox)?;
        assert!(rx.try_recv().is_err());
        assert!(!slots.reported(
            Receipt {
                job_id: JOB,
                attempt: ATTEMPT,
                rejected_lease: None
            },
            None,
        )?);
        assert_eq!(slots.remaining(&resources), vector(1));
        assert_eq!(slots.free(), 0);
        Ok(())
    }

    #[test]
    fn podman_selection_cannot_weaken_policy_or_bypass_qualification() -> Result<()> {
        let config = config_fixture(VmType::Podman);
        let mut selection = package_selection(VmType::Podman, "test");
        let host: ubs_model::types::Arch = "x86_64".parse()?;
        let capabilities = ExecutionCapabilities::new(
            ExecutionProvider::Podman,
            ExecutionClass::Container,
            host.clone(),
            vec![host],
            vec![selection.offer.clone()],
        )?;
        assert!(offer_is_current(
            &selection,
            &capabilities,
            &config.worker.pool,
            None,
        ));
        for policy in [
            ExecutionProviderPolicy::Kvm,
            ExecutionProviderPolicy::K8sUserns,
            ExecutionProviderPolicy::K8sKata,
        ] {
            selection.execution_provider = policy;
            assert!(!offer_is_current(
                &selection,
                &capabilities,
                &config.worker.pool,
                None,
            ));
        }
        selection.execution_provider = ExecutionProviderPolicy::Podman;
        assert!(offer_is_current(
            &selection,
            &capabilities,
            &config.worker.pool,
            None,
        ));
        selection.required_features = vec![ExecutionFeature::PesignFollowup];
        assert!(!offer_is_current(
            &selection,
            &capabilities,
            &config.worker.pool,
            None,
        ));
        Ok(())
    }

    #[test]
    fn idle_slot_cannot_claim_an_already_reserved_budget() -> Result<()> {
        let (mut slots, _) = fixture()?;
        slots.entries.push(None);
        let resources = Resources::fixture(vector(1));
        let (outbox, mut rx) = mpsc::channel(4);
        let config = config_fixture(VmType::Kvm);
        slots.assign(
            session_sink(&outbox),
            &resources,
            &config,
            Mode::Accepting,
            assign(JOB + 1, GENERATION, TOKEN),
            unexpected_start,
        )?;
        assert_eq!(
            rx.try_recv()?.body,
            request(Outgoing::RejectJob(RejectJob {
                job_id: JOB + 1,
                attempt: ATTEMPT,
                lease_id: GENERATION,
                reason: RejectReason::InsufficientResources.into(),
            }))
        );
        assert_eq!(slots.free(), 1);
        assert_eq!(slots.remaining(&resources), ResourceVector::default());
        Ok(())
    }

    #[test]
    fn resume_rejects_different_frozen_package_inputs() -> Result<()> {
        let (mut slots, observed) = fixture()?;
        slots.disconnected();
        let (outbox, mut rx) = mpsc::channel(2);
        let mut job = assign(JOB, GENERATION + 1, RENEWED);
        job.buildinfo = buildinfo("different.spec", "Type: spec");
        slots.assign(
            session_sink(&outbox),
            &resource_fixture(),
            &config_fixture(VmType::Kvm),
            Mode::Draining,
            job,
            unexpected_start,
        )?;
        assert_eq!(
            rx.try_recv()?.body,
            request(Outgoing::RejectJob(RejectJob {
                job_id: JOB,
                attempt: ATTEMPT,
                lease_id: GENERATION + 1,
                reason: RejectReason::InvalidGrant.into(),
            }))
        );
        assert!(observed.lease.borrow().is_none());
        assert_eq!(observed.cap.borrow().as_str(), TOKEN);
        Ok(())
    }

    #[test]
    fn reconnect_requires_the_same_yocto_executor_offer() -> Result<()> {
        let selection = yocto_selection();
        let original = capabilities(&selection);
        let mut changed_selection = selection.clone();
        let OfferedWorkload::Yocto { executor, .. } = &mut changed_selection.offer.workload else {
            bail!("missing fixture Yocto offer");
        };
        executor.manifest_digest = "b".repeat(64).try_into()?;
        let changed = capabilities(&changed_selection);
        for (capabilities, resumes) in [(&original, true), (&changed, false)] {
            let (mut slots, observed) = fixture()?;
            let entry = slots.at(0, JOB, ATTEMPT).unwrap();
            entry.yocto_task = Some(Arc::new(crate::yocto::test_task()));
            entry.selection = Some(selection.clone());
            slots.disconnected();
            let mut opening = slots.queue_hello(
                Hello {
                    slots: 1,
                    pool: "test".into(),
                    protocol_revision: WORKER_PROTOCOL_REVISION,
                    ..Hello::default()
                },
                capabilities,
            )?;
            let Some(Outgoing::Hello(hello)) = opening.requests.try_recv()?.body.message else {
                bail!("expected Hello");
            };
            if resumes {
                assert_eq!(hello.resume, [resume_tuple()]);
                assert_eq!(*observed.cancel.borrow(), CancelMode::Unspecified);
            } else {
                assert!(hello.resume.is_empty());
                assert_eq!(*observed.cancel.borrow(), CancelMode::Discard);
            }
        }
        Ok(())
    }

    #[test]
    fn failed_launch_reports_invalid_grant_without_start_or_finish() -> Result<()> {
        let (mut slots, _) = fixture()?;
        slots.at(0, JOB, ATTEMPT).unwrap().start = Start::Pending;
        let (outbox, mut rx) = mpsc::channel(4);
        assert!(slots.reject_start(0, JOB, ATTEMPT, RejectReason::InvalidGrant));
        assert!(!slots.report_starts(&outbox)?);
        slots.report(&outbox)?;
        assert_eq!(
            rx.try_recv()?.body,
            request(Outgoing::RejectJob(RejectJob {
                job_id: JOB,
                attempt: ATTEMPT,
                lease_id: GENERATION,
                reason: RejectReason::InvalidGrant.into(),
            }))
        );
        assert!(rx.try_recv().is_err());
        Ok(())
    }

    #[test]
    fn w2_only_a_newer_assignment_can_resume_an_existing_slot_while_draining() -> Result<()> {
        let (mut slots, observed) = fixture()?;
        let (send, mut receive) = mpsc::channel(1);
        let resources = resource_fixture();
        let config = config_fixture(VmType::Kvm);
        let sink = session_sink(&send);
        let duplicate = assign(JOB, GENERATION + 1, RENEWED);
        slots.disconnected();

        slots.assign(
            sink,
            &resources,
            &config,
            Mode::Draining,
            assign(JOB, GENERATION, RENEWED),
            unexpected_start,
        )?;
        assert_eq!(*observed.lease.borrow(), None);
        let mut changed_selection = parse_selection(&duplicate)?;
        changed_selection.execution_provider = ExecutionProviderPolicy::Auto;
        let mut changed_offer = parse_selection(&duplicate)?;
        changed_offer.offer.disk_classes.push(DiskClass::Fixed {
            bytes: 2 * vector(1).disk_bytes,
        });
        let mut changed_grant = duplicate.clone();
        changed_grant.grant = Some(ResourceGrant {
            charged: Some(vector(2)),
            ..resource_grant()
        });
        for changed in [
            AssignJob {
                selection: Some(changed_selection.to_wire()),
                ..duplicate.clone()
            },
            AssignJob {
                selection: Some(changed_offer.to_wire()),
                ..duplicate.clone()
            },
            changed_grant,
        ] {
            slots.assign(
                sink,
                &resources,
                &config,
                Mode::Draining,
                changed,
                unexpected_start,
            )?;
            assert!(
                matches!(receive.try_recv()?.body.message, Some(Outgoing::RejectJob(job))
                if job.lease_id == GENERATION + 1 && job.reason() == RejectReason::InvalidGrant)
            );
            assert_eq!(*observed.lease.borrow(), None);
        }
        slots.assign(
            sink,
            &resources,
            &config,
            Mode::Draining,
            duplicate,
            unexpected_start,
        )?;

        assert_eq!(
            observed.lease.borrow().map(|lease| lease.id),
            Some(GENERATION + 1)
        );
        assert_eq!(observed.cap.borrow().as_str(), RENEWED);
        assert_eq!(slots.remaining(&resources), vector(1));
        assert!(
            receive.try_recv().is_err(),
            "resume must not report a second JobStarted"
        );
        Ok(())
    }

    #[test]
    fn w2_discard_targets_exact_attempt_and_cannot_be_weakened_or_resumed() -> Result<()> {
        let (mut slots, observed) = fixture()?;
        slots.disconnected();
        let cancel = |attempt, mode: CancelMode| CancelJob {
            job_id: JOB,
            attempt,
            mode: mode.into(),
        };
        slots.cancel(cancel(ATTEMPT - 1, CancelMode::Discard));
        assert_eq!(*observed.cancel.borrow(), CancelMode::Unspecified);

        slots.cancel(cancel(ATTEMPT, CancelMode::Discard));
        slots.cancel(cancel(ATTEMPT, CancelMode::Kill));
        slots.renew(renewed(GENERATION + 1, RENEWED), None)?;
        assert_eq!(*observed.cancel.borrow(), CancelMode::Discard);
        assert_eq!(*observed.lease.borrow(), None);

        let (send, mut receive) = mpsc::channel(1);
        slots.finished(0, finished(false));
        slots.report(&send)?;
        assert_eq!(
            receive.try_recv()?.body,
            request(Outgoing::JobFinished(finished(false)))
        );
        Ok(())
    }

    #[test]
    fn w6_refuses_draining_and_malformed_assignments_without_starting() -> Result<()> {
        let known_job = JOB + 1;
        let resources = resource_fixture();
        let config = config_fixture(VmType::Kvm);
        for (mut slots, mode, token, expected_ready) in [
            (Slots::new(1), Mode::Draining, TOKEN, false),
            (Slots::new(1), Mode::Accepting, "unusable credential!", true),
        ] {
            let (send, mut receive) = mpsc::channel(2);
            slots.assign(
                session_sink(&send),
                &resources,
                &config,
                mode,
                assign(known_job, GENERATION + 1, token),
                unexpected_start,
            )?;
            let expected = JobFinished {
                job_id: known_job,
                ..finished(false)
            };
            assert_eq!(
                receive.try_recv()?.body,
                request(Outgoing::JobFinished(expected))
            );
            if expected_ready {
                assert_eq!(receive.try_recv()?.body, ready(1, vector(2)));
            }
            assert!(
                receive.try_recv().is_err(),
                "refused assignment sent unexpected control messages"
            );
        }
        Ok(())
    }

    #[test]
    fn rejects_before_start_with_lease_checks_first_and_retains_only_admitted_jobs() -> Result<()> {
        let (mut slots, _) = fixture()?;
        let resources = resource_fixture();
        let config = config_fixture(VmType::Kvm);
        let (send, mut receive) = mpsc::channel(2);
        let sink = session_sink(&send);
        let job = JOB + 1;
        let lease = GENERATION + 1;
        for (grant, token, mode, reason) in [
            (
                None,
                TOKEN,
                Mode::Accepting,
                Some(RejectReason::InvalidGrant),
            ),
            (
                Some(ResourceGrant {
                    charged: None,
                    ..resource_grant()
                }),
                TOKEN,
                Mode::Accepting,
                Some(RejectReason::InvalidGrant),
            ),
            (
                Some(ResourceGrant {
                    charged: Some(vector(3)),
                    ..resource_grant()
                }),
                TOKEN,
                Mode::Accepting,
                Some(RejectReason::ExceedsCapacity),
            ),
            (
                Some(resource_grant()),
                TOKEN,
                Mode::Accepting,
                Some(RejectReason::InsufficientResources),
            ),
            (None, "", Mode::Accepting, None),
            (None, TOKEN, Mode::Draining, None),
        ] {
            let mut new = assign(job, lease, token);
            new.grant = grant;
            slots.assign(sink, &resources, &config, mode, new, unexpected_start)?;
            let expected = match reason {
                Some(reason) => Outgoing::RejectJob(RejectJob {
                    job_id: job,
                    attempt: ATTEMPT,
                    lease_id: lease,
                    reason: reason.into(),
                }),
                None => Outgoing::JobFinished(JobFinished {
                    job_id: job,
                    ..finished(false)
                }),
            };
            assert_eq!(receive.try_recv()?.body, request(expected));
            if reason.is_some() {
                assert_eq!(
                    receive.try_recv()?.body,
                    request(Outgoing::Ready(Ready {
                        free_slots: 0,
                        free: Some(vector(1)),
                    }))
                );
            }
            assert!(receive.try_recv().is_err());
            assert_eq!(slots.resume(), [resume_tuple()]);
        }
        Ok(())
    }

    #[test]
    fn assignment_retains_its_grant_charge_until_transport_receipt() -> Result<()> {
        let (mut slots, _) = fixture()?;
        let new = AssignJob {
            grant: Some(ResourceGrant {
                charged: Some(vector(2)),
                cpu_limit_millis: 2_000,
                ..resource_grant()
            }),
            ..assign(JOB, GENERATION, TOKEN)
        };
        let resources = resource_fixture();
        let (send, mut receive) = mpsc::channel(2);
        let handle = take_handle(&mut slots)?;
        slots.assign(
            session_sink(&send),
            &resources,
            &config_fixture(VmType::Kvm),
            Mode::Accepting,
            new,
            |_, _, _, _| handle,
        )?;
        assert_eq!(
            receive.try_recv()?.body,
            request(Outgoing::JobStarted(JobStarted {
                job_id: JOB,
                attempt: ATTEMPT,
                slot: 0
            }))
        );
        assert_eq!(
            receive.try_recv()?.body,
            ready(0, ResourceVector::default())
        );
        slots.finished(0, finished(false));
        slots.report(&send)?;
        assert_eq!(slots.remaining(&resources), ResourceVector::default());
        let frame = receive.try_recv()?;
        assert_eq!(frame.body, request(Outgoing::JobFinished(finished(false))));
        let receipt = frame.receipt.context("completion frame lacks receipt")?;
        assert!(slots.reported(receipt, None)?);
        assert!(!slots.reported(receipt, None)?);
        assert_eq!(slots.remaining(&resources), vector(2));
        Ok(())
    }

    #[test]
    fn w9_drain_still_reports_completion_but_never_readvertises_the_slot() -> Result<()> {
        let (mut slots, observed) = fixture()?;
        let (send, mut receive) = mpsc::channel(2);
        let resources = resource_fixture();
        let sink = session_sink(&send);
        sink.withdraw_capacity()?;
        slots.finished(0, finished(true));
        slots.report(&send)?;

        assert_eq!(
            receive.try_recv()?.body,
            ready(0, ResourceVector::default())
        );
        let frame = receive.try_recv()?;
        assert_eq!(frame.body, request(Outgoing::JobFinished(finished(true))));
        assert!(slots.reported(
            frame.receipt.context("completion frame lacks receipt")?,
            None,
        )?);
        slots.advertise(sink, &resources, Mode::Draining)?;
        assert!(receive.try_recv().is_err());
        assert_eq!(*observed.cancel.borrow(), CancelMode::Unspecified);
        Ok(())
    }

    #[test]
    fn w1_transport_drop_before_transmission_preserves_result_for_next_session() -> Result<()> {
        let (mut slots, _) = fixture()?;
        slots.finished(0, finished(true));
        let (send, receive) = mpsc::channel(1);
        slots.report(&send)?;
        drop(receive);

        slots.disconnected();
        assert_eq!(slots.resume()[0].lease_id, GENERATION);
        slots.renew(renewed(GENERATION + 1, RENEWED), None)?;
        let (send, mut receive) = mpsc::channel(1);
        slots.report(&send)?;
        assert_eq!(
            receive.try_recv()?.body,
            request(Outgoing::JobFinished(finished(true)))
        );
        Ok(())
    }

    #[test]
    fn kube_assignment_charges_physical_capacity_before_advertising_start() -> Result<()> {
        let (mut slots, _) = fixture()?;
        let handle = take_handle(&mut slots)?;
        slots.deferred_start = true;
        let resources = pod_resources();
        let (send, mut receive) = mpsc::channel(2);
        let sink = pod_sink(&send);
        slots.assign(
            sink,
            &resources,
            &config_fixture(VmType::Kube),
            Mode::Accepting,
            kube_assignment(JOB, TOKEN),
            |_, _, _, _| handle,
        )?;
        assert!(receive.try_recv().is_err(), "pod has not scheduled");
        assert_eq!(slots.free(), 0);
        assert_eq!(slots.remaining(&resources), POD_REMAINING);
        slots.advertise(sink, &resources, Mode::Accepting)?;
        assert_eq!(receive.try_recv()?.body, ready(1, POD_FREE));

        slots.started(0, JOB, ATTEMPT);
        assert!(slots.report_starts(sink.outbox)?);
        slots.advertise(sink, &resources, Mode::Accepting)?;
        assert_eq!(receive.try_recv()?.body, started());
        assert_eq!(
            receive.try_recv()?.body,
            ready(0, POD_FREE_WITH_ONE_STARTED)
        );
        slots.disconnected();
        assert_eq!(slots.resume(), [resume_tuple()]);
        Ok(())
    }

    #[test]
    fn kube_recovery_waits_for_fresh_lease_then_replays_start_before_ready() -> Result<()> {
        let resources = pod_resources();
        for start in [Start::Pending, Start::Scheduled] {
            let (mut slots, observed) = fixture()?;
            slots.disconnected();
            let handle = take_handle(&mut slots)?;
            slots.deferred_start = true;
            let mut persisted = kube_assignment(JOB, "");
            persisted.lease_expires_at = 1;
            let selection = parse_selection(&persisted)?;
            slots.recover(
                0,
                persisted,
                Some(selection),
                POD_CHARGE,
                start,
                false,
                |_| handle,
            )?;
            assert_eq!(slots.remaining(&resources), POD_REMAINING);
            slots.expire(None, Instant::now());
            let (send, mut receive) = mpsc::channel(2);
            let sink = pod_sink(&send);
            let mut resume = resume_tuple();
            assert_eq!(slots.resume().as_slice(), std::slice::from_ref(&resume));
            slots.renew(renewed(GENERATION, TOKEN), None)?;
            assert_eq!(*observed.lease.borrow(), None);
            assert!(!slots.report_starts(sink.outbox)?);
            slots.advertise(sink, &resources, Mode::Accepting)?;
            if start == Start::Pending {
                assert_eq!(receive.try_recv()?.body, ready(1, POD_FREE));
            } else {
                assert!(receive.try_recv().is_err(), "start lease is unconfirmed");
            }

            slots.renew(renewed(GENERATION + 1, RENEWED), None)?;
            assert_eq!(observed.cap.borrow().as_str(), RENEWED);
            assert_eq!(
                observed.lease.borrow().as_ref().map(|lease| lease.id),
                Some(GENERATION + 1),
            );
            let reported = slots.report_starts(sink.outbox)?;
            assert_eq!(reported, start == Start::Scheduled);
            if reported {
                slots.advertise(sink, &resources, Mode::Accepting)?;
                assert_eq!(receive.try_recv()?.body, started());
                assert_eq!(
                    receive.try_recv()?.body,
                    ready(0, POD_FREE_WITH_ONE_STARTED)
                );
            }
            assert!(receive.try_recv().is_err());
            slots.disconnected();
            resume.lease_id = GENERATION + 1;
            assert_eq!(slots.resume(), [resume]);
        }
        Ok(())
    }

    #[test]
    fn kube_recovery_rejects_invalid_handles_and_holds_capacity() -> Result<()> {
        let resources = pod_resources();
        let persisted = AssignJob {
            selection: None,
            ..kube_assignment(JOB, "")
        };
        let (mut slots, observed) = fixture()?;
        slots.disconnected();
        let handle = take_handle(&mut slots)?;
        let selection = parse_selection(&persisted).ok();
        slots.recover(
            0,
            persisted,
            selection,
            POD_CHARGE,
            Start::Pending,
            false,
            |_| handle,
        )?;
        assert!(slots.resume().is_empty());
        assert_eq!(*observed.cancel.borrow(), CancelMode::Discard);
        slots.renew(renewed(GENERATION + 1, TOKEN), None)?;
        assert!(observed.lease.borrow().is_none());

        let (outbox, mut rx) = mpsc::channel(1);
        slots.advertise(pod_sink(&outbox), &resources, Mode::Accepting)?;
        assert_eq!(rx.try_recv()?.body, ready(0, POD_FREE_WITH_ONE_STARTED));
        Ok(())
    }

    #[test]
    fn kube_unschedulable_rejects_on_resumed_lease_and_cools_until_deadline() -> Result<()> {
        let (mut slots, _) = fixture()?;
        let handle = take_handle(&mut slots)?;
        slots.deferred_start = true;
        let resources = pod_resources();
        let (send, mut receive) = mpsc::channel(3);
        let sink = pod_sink(&send);
        slots.assign(
            sink,
            &resources,
            &config_fixture(VmType::Kube),
            Mode::Accepting,
            kube_assignment(JOB, TOKEN),
            |_, _, _, _| handle,
        )?;
        let now = Instant::now();
        slots.disconnected();
        assert!(slots.unschedulable(0, JOB, ATTEMPT, now));
        slots.report(sink.outbox)?;
        assert!(
            receive.try_recv().is_err(),
            "must not reject with a stale lease"
        );
        assert_eq!(slots.resume()[0].lease_id, GENERATION);

        slots.renew(renewed(GENERATION + 1, RENEWED), None)?;
        slots.report(sink.outbox)?;
        slots.advertise(sink, &resources, Mode::Accepting)?;
        let frame = receive.try_recv()?;
        assert_eq!(
            frame.body,
            request(Outgoing::RejectJob(RejectJob {
                job_id: JOB,
                attempt: ATTEMPT,
                lease_id: GENERATION + 1,
                reason: RejectReason::InsufficientResources.into(),
            }))
        );
        assert_eq!(
            receive.try_recv()?.body,
            ready(0, ResourceVector::default())
        );
        assert!(slots.reported(
            frame.receipt.context("rejection frame lacks receipt")?,
            None,
        )?);
        assert!(slots.resume().is_empty());
        assert!(
            !slots.clear_elapsed_cooldown(now + UNSCHEDULABLE_COOLDOWN - Duration::from_secs(1))
        );
        assert!(slots.clear_elapsed_cooldown(now + UNSCHEDULABLE_COOLDOWN));
        slots.advertise(sink, &resources, Mode::Accepting)?;
        assert_eq!(receive.try_recv()?.body, ready(1, POD_FREE));
        Ok(())
    }

    #[test]
    fn kube_cooldown_reopens_capacity_when_another_build_finishes() -> Result<()> {
        let (mut slots, _) = fixture()?;
        let (mut pending, _) = fixture()?;
        let handle = take_handle(&mut pending)?;
        slots.at(0, JOB, ATTEMPT).unwrap().charge = POD_CHARGE;
        slots.entries.push(None);
        slots.deferred_start = true;
        let resources = pod_resources();
        let (send, mut receive) = mpsc::channel(2);
        let sink = pod_sink(&send);
        slots.assign(
            sink,
            &resources,
            &config_fixture(VmType::Kube),
            Mode::Accepting,
            kube_assignment(JOB + 1, TOKEN),
            |_, _, _, _| handle,
        )?;
        assert!(slots.unschedulable(1, JOB + 1, ATTEMPT, Instant::now()));
        slots.advertise(sink, &resources, Mode::Accepting)?;
        assert_eq!(
            receive.try_recv()?.body,
            ready(0, ResourceVector::default())
        );

        assert!(slots.finished(0, finished(true)));
        slots.advertise(sink, &resources, Mode::Accepting)?;
        assert_eq!(
            receive.try_recv()?.body,
            ready(1, POD_FREE_WITH_ONE_STARTED)
        );
        Ok(())
    }

    #[test]
    fn upgrade_version_cannot_inject_control_sequences() {
        assert_eq!(printable_version("12.\n3\u{1b}\u{202e}.4"), "12.3.4");
        assert_eq!(printable_version(&"v".repeat(81)), "v".repeat(80));
    }

    #[test]
    fn drain_reason_preserves_spaces_but_rejects_control_sequences() {
        assert_eq!(
            printable_drain_reason("no\n new\u{1b}\u{202e} jobs"),
            "no new jobs"
        );
        assert_eq!(printable_drain_reason(&"r".repeat(81)), "r".repeat(80));
    }
}
