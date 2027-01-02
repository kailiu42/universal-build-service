use std::{
    cell::Cell,
    env,
    future::Future,
    path::PathBuf,
    process::Stdio,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::{
    io::{AsyncBufReadExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{Mutex, mpsc, oneshot},
    time::{Instant, MissedTickBehavior, sleep, timeout},
};
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Streaming, transport::Endpoint};
use uuid::Uuid;

use crate::wire::{
    AssignJob, BeginUploadRequest, CommitResultRequest, CommitResultResponse, CommitResultStatus,
    ExecutionClass, ExecutionDiskClass, ExecutionDiskRange, ExecutionOffer, ExecutionProvider,
    ExecutionProviderPolicy, ExecutionWorkload, Hardware, Heartbeat, Hello, JobFinished,
    JobOutcome, JobStarted, LeaseRenewed, PackageFormat, Ready, ResourceVector, SessionRequest,
    SessionResponse, SlotState, SlotStatus, session_request::Message as Request,
    session_response::Message as Reply, worker_gateway_client::WorkerGatewayClient,
};

use super::xml::Api;

#[path = "provider.rs"]
mod provider;
#[path = "upload.rs"]
mod upload;

// Worker protocol v1: session and leases, authentication and fencing.
const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
const SESSION_REVISION: u32 = 6;
const CAPABILITY_METADATA_KEY: &str = "ubs-capability";

const WIRE_POOL: &str = "qa-drain-protocol";
const WIRE_ARCH: &str = "x86_64";
const SHORT_IDENTITY_CASE: &str = "expiry-control";

const RPC: Duration = Duration::from_secs(6);
const POLL: Duration = Duration::from_millis(300);
const HOOK: Duration = Duration::from_secs(15);
const WORKLOAD: Duration = Duration::from_secs(90);
const EXPIRY: Duration = Duration::from_secs(25);
const MAIN_PACKAGE: &str = "protocol-active";
const NEXT_PACKAGE: &str = "protocol-waiting";
const GENERATION_PACKAGE: &str = "protocol-generation";
static SERIAL: Mutex<()> = Mutex::const_new(());

fn wire_capacity(slots: u32) -> ResourceVector {
    let slots = u64::from(slots);
    ResourceVector {
        cpu_millis: 2_000 * slots,
        memory_bytes: (8 << 30) * slots,
        disk_bytes: (32 << 30) * slots,
    }
}

fn wire_offer() -> ExecutionOffer {
    let mib = 1024 * 1024;
    package_offer(
        WIRE_ARCH,
        PackageFormat::Rpm,
        ExecutionDiskClass {
            fixed_bytes: 0,
            dynamic: Some(ExecutionDiskRange {
                min_bytes: mib,
                max_bytes: 32 * 1024 * mib,
                step_bytes: mib,
            }),
        },
    )
}

fn package_offer(
    arch: &str,
    format: PackageFormat,
    disk_class: ExecutionDiskClass,
) -> ExecutionOffer {
    ExecutionOffer {
        arch: arch.into(),
        workload: ExecutionWorkload::Package.into(),
        format: format.into(),
        disk_classes: vec![disk_class],
        ..Default::default()
    }
}

fn wire_hello(id: &str) -> Hello {
    Hello {
        worker_id: id.into(),
        pool: WIRE_POOL.into(),
        hostarch: WIRE_ARCH.into(),
        buildarch: vec![WIRE_ARCH.into()],
        hardware: Some(Hardware {
            processors: 2,
            jobs: 2,
            ..Default::default()
        }),
        sandbox: "kata".into(),
        worker_version: "1.0.0".into(),
        protocol_revision: SESSION_REVISION,
        slots: 2,
        capacity: Some(wire_capacity(2)),
        execution_class: ExecutionClass::Kata.into(),
        provider: ExecutionProvider::Kubernetes.into(),
        offers: vec![wire_offer()],
        ..Default::default()
    }
}

fn hook(args: &[&str]) -> Result<Command> {
    let mut command = Command::new("bash");
    command
        .arg(env::var_os("UBS_DRAIN_HOOK").context("UBS_DRAIN_HOOK")?)
        .args(args)
        .kill_on_drop(true);
    Ok(command)
}

async fn call(args: &[&str]) -> Result<String> {
    let output = timeout(HOOK, hook(args)?.output())
        .await
        .with_context(|| format!("hook deadline: {args:?}"))?
        .with_context(|| format!("start {args:?}"))?;
    // Token command failures must not include its stdout or stderr in a report.
    ensure!(
        output.status.success(),
        "{args:?} failed ({}): {}",
        output.status,
        if args.starts_with(&["protocol", "token"]) {
            "(credential command output omitted)".into()
        } else {
            String::from_utf8_lossy(&output.stderr)
        }
    );
    Ok(String::from_utf8(output.stdout)?)
}

async fn db<T: DeserializeOwned>(args: &[&str]) -> Result<T> {
    let mut command = vec!["db"];
    command.extend_from_slice(args);
    let output = call(&command).await?;
    serde_json::from_str(&output).with_context(|| format!("invalid database evidence: {args:?}"))
}

type Gateway = WorkerGatewayClient<tonic::transport::Channel>;

struct Replica {
    pod: String,
    gateway: Gateway,
    // Keep both handles so the tunnel is reaped on drop and stdout remains open.
    _forward: Child,
    _output: Lines<BufReader<ChildStdout>>,
}

impl Replica {
    async fn open(pod: &str) -> Result<Self> {
        let mut forward = hook(&["protocol", "forward", pod])?
            .stdout(Stdio::piped())
            .spawn()?;
        let mut output = BufReader::new(forward.stdout.take().context("forward stdout")?).lines();
        let line = timeout(RPC, output.next_line())
            .await??
            .context("port forward exited")?;
        let port: u16 = line
            .strip_prefix("Forwarding from 127.0.0.1:")
            .and_then(|address| address.split_once(" -> "))
            .context("port forward listen address")?
            .0
            .parse()?;
        let channel = Endpoint::from_shared(format!("http://127.0.0.1:{port}"))?
            .connect_timeout(RPC)
            .connect()
            .await
            .with_context(|| format!("connect to dispatcher pod {pod}"))?;
        Ok(Self {
            pod: pod.into(),
            gateway: Gateway::new(channel)
                .max_decoding_message_size(MAX_MESSAGE_BYTES)
                .max_encoding_message_size(MAX_MESSAGE_BYTES),
            _forward: forward,
            _output: output,
        })
    }

    async fn hold(&self) -> Result<Held> {
        // The hook waits on stdin and resumes in its EXIT trap. Let EOF, not
        // kill-on-drop, tear it down if the Rust case returns an error.
        let mut child = hook(&["protocol", "hold", &self.pod])?
            .kill_on_drop(false)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let stdin = child.stdin.take().context("replica hold stdin")?;
        let mut output =
            BufReader::new(child.stdout.take().context("replica hold stdout")?).lines();
        ensure!(
            timeout(RPC, output.next_line()).await??.as_deref() == Some("held"),
            "failed to suspend {}",
            self.pod
        );
        Ok(Held { child, stdin })
    }

    async fn commit_result(
        &self,
        request: tonic::Request<CommitResultRequest>,
    ) -> Result<std::result::Result<CommitResultResponse, tonic::Status>> {
        Ok(timeout(RPC, self.gateway.clone().commit_result(request))
            .await
            .with_context(|| format!("CommitResult deadline on {}", self.pod))?
            .map(tonic::Response::into_inner))
    }
}

struct Held {
    child: Child,
    stdin: ChildStdin,
}

impl Held {
    async fn release(self) -> Result<()> {
        let Self { mut child, stdin } = self;
        drop(stdin);
        ensure!(
            timeout(RPC, child.wait()).await??.success(),
            "resume dispatcher failed"
        );
        Ok(())
    }
}

fn authenticated<T>(body: T, bearer: &str) -> Result<tonic::Request<T>> {
    let mut request = tonic::Request::new(body);
    let mut value = format!("Bearer {bearer}").parse::<tonic::metadata::AsciiMetadataValue>()?;
    value.set_sensitive(true);
    request.metadata_mut().insert("authorization", value);
    Ok(request)
}

fn lease_request<T>(body: T, bearer: &str, cap: &str) -> Result<tonic::Request<T>> {
    let mut request = authenticated(body, bearer)?;
    let mut header = cap
        .parse::<tonic::metadata::AsciiMetadataValue>()
        .context("invalid capability metadata")?;
    header.set_sensitive(true);
    request
        .metadata_mut()
        .insert(CAPABILITY_METADATA_KEY, header);
    Ok(request)
}

struct Worker {
    id: String,
    session: String,
    generation: i64,
    heartbeat_interval: Duration,
    send: mpsc::Sender<SessionRequest>,
    replies: Streaming<SessionResponse>,
}

impl Worker {
    fn send(&self, message: Request) -> Result<()> {
        self.send
            .try_send(SessionRequest {
                message: Some(message),
            })
            .map_err(|_| anyhow::anyhow!("{} worker stream is closed or full", self.id))
    }

    fn ready(&self, slots: u32) -> Result<()> {
        self.send(Request::Ready(Ready {
            free_slots: slots,
            free: Some(wire_capacity(slots)),
        }))
    }

    fn heartbeat(&self, job: Option<&AssignJob>) -> Result<()> {
        let busy = job.map_or_else(
            || SlotStatus {
                state: SlotState::Idle.into(),
                ..Default::default()
            },
            |job| SlotStatus {
                slot: 0,
                state: SlotState::Busy.into(),
                job_id: job.job_id,
                attempt: job.attempt,
            },
        );
        self.send(Request::Heartbeat(Heartbeat {
            slots: vec![
                busy,
                SlotStatus {
                    slot: 1,
                    state: SlotState::Idle.into(),
                    ..Default::default()
                },
            ],
        }))
    }

    async fn reply(&mut self) -> Result<Reply> {
        timeout(RPC, self.replies.message())
            .await
            .with_context(|| format!("{} response deadline", self.id))??
            .and_then(|response| response.message)
            .context("worker stream ended without the expected response")
    }

    async fn assign(&mut self, id: u64) -> Result<AssignJob> {
        let job = self.receive_assignment(id).await?;
        let selection = job
            .selection
            .as_ref()
            .context("missing assignment selection")?;
        ensure!(
            selection.provider == i32::from(ExecutionProvider::Kubernetes)
                && selection.execution_class == i32::from(ExecutionClass::Kata)
                && selection.execution_provider == i32::from(ExecutionProviderPolicy::K8sKata)
                && selection.pool == WIRE_POOL
                && selection.offer.as_ref() == Some(&wire_offer())
                && selection.required_features.is_empty(),
            "assignment did not select the advertised wire offer: {selection:?}"
        );
        Ok(job)
    }

    async fn receive_assignment(&mut self, id: u64) -> Result<AssignJob> {
        match self.reply().await? {
            Reply::AssignJob(job) if job.job_id == id => Ok(job),
            Reply::AssignJob(job) => bail!("{} expected job {id}, got job {}", self.id, job.job_id),
            other => bail!(
                "{} expected AssignJob for {id}, got {}",
                self.id,
                reply_name(&other)
            ),
        }
    }

    fn started(&self, job: &AssignJob) -> Result<()> {
        self.send(Request::JobStarted(JobStarted {
            job_id: job.job_id,
            attempt: job.attempt,
            slot: 0,
        }))
    }

    fn report_committed(&self, job: &AssignJob) -> Result<()> {
        self.send(Request::JobFinished(JobFinished {
            job_id: job.job_id,
            attempt: job.attempt,
            outcome: JobOutcome::Failed.into(),
            committed: true,
        }))
    }

    async fn renew(&mut self, job: &mut AssignJob) -> Result<()> {
        let mut tick = tokio::time::interval(self.heartbeat_interval / 2);
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        timeout(Duration::from_secs(45), async {
            loop {
                tokio::select! {
                    _ = tick.tick() => self.heartbeat(Some(job))?,
                    response = self.replies.message() => {
                        let Some(response) = response?.and_then(|frame| frame.message) else {
                            bail!("{} stream closed while waiting for ordered renewal", self.id);
                        };
                        let Reply::LeaseRenewed(renewed) = response else {
                            bail!("{} unexpected {} before ordered renewal", self.id, reply_name(&response));
                        };
                        return apply_renewal(job, renewed);
                    }
                }
            }
        }).await.context("no ordered LeaseRenewed after Ready(0)")?
    }

    async fn no_assignment(&mut self, job: &mut AssignJob, duration: Duration) -> Result<()> {
        let mut heartbeat = tokio::time::interval(self.heartbeat_interval / 2);
        heartbeat.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let until = Instant::now() + duration;
        loop {
            tokio::select! {
                () = tokio::time::sleep_until(until) => return Ok(()),
                _ = heartbeat.tick() => self.heartbeat(Some(job))?,
                response = self.replies.message() => {
                    let Some(response) = response?.and_then(|frame| frame.message) else {
                        bail!("{} stream closed while draining an active lease", self.id);
                    };
                    let Reply::LeaseRenewed(renewed) = response else {
                        bail!("{} unexpected {} after the zero fence", self.id, reply_name(&response));
                    };
                    apply_renewal(job, renewed)?;
                }
            }
        }
    }

    async fn while_idle<T>(&mut self, work: impl Future<Output = Result<T>>) -> Result<T> {
        let mut heartbeat = tokio::time::interval(self.heartbeat_interval / 2);
        heartbeat.set_missed_tick_behavior(MissedTickBehavior::Skip);
        tokio::pin!(work);
        loop {
            tokio::select! {
                biased;
                response = self.replies.message() => {
                    let Some(response) = response?.and_then(|frame| frame.message) else {
                        bail!("{} worker stream closed during idle observation", self.id);
                    };
                    bail!("{} unexpectedly received {} while idle", self.id, reply_name(&response));
                }
                _ = heartbeat.tick() => self.heartbeat(None)?,
                result = &mut work => return result,
            }
        }
    }
}

struct DrainObserver<'a> {
    lab: &'a Lab,
    id: &'a str,
    away: &'a str,
    down: &'a str,
    baseline: usize,
}

impl DrainObserver<'_> {
    async fn building_withdrawn(&self, stage: &str, initial: bool) -> Result<()> {
        let id = self.id;
        let xml = self.lab.api.snapshot(&format!("{id}-{stage}")).await?;
        xml.withdrawn(id)?;
        ensure!(
            xml.building(id, MAIN_PACKAGE)
                && !xml.away(id)
                && !xml.down(id)
                && xml.away(self.away)
                && xml.down(self.down),
            "withdrawal lost building or changed away/down controls: {xml:?}"
        );
        ensure!(
            !initial || xml.clients == self.baseline + 1,
            "Ready(0) miscounted clients: {xml:?}"
        );
        Ok(())
    }

    async fn watch(
        &self,
        generation: i64,
        session: &str,
        renewed: &Cell<bool>,
        mut stop: oneshot::Receiver<()>,
    ) -> Result<()> {
        timeout(RPC, async {
            loop {
                let intake = self.lab.intake(self.id, generation).await?;
                if intake.advertises(session, false) {
                    return Ok::<_, anyhow::Error>(());
                }
                sleep(POLL).await;
            }
        })
        .await
        .context("Ready(0) never published its generation-fenced withdrawal")??;
        let mut initial = true;
        loop {
            // Keep sampling while the independent wire loop sends heartbeats
            // and validates renewals; a slow XML request cannot stall it.
            let before_renewal = !renewed.get();
            self.building_withdrawn(
                if before_renewal {
                    "fenced-before-renewal"
                } else {
                    "fenced-after-renewal"
                },
                initial,
            )
            .await?;
            ensure!(
                !initial || before_renewal,
                "first fenced XML sample started after lease renewal"
            );
            initial = false;
            tokio::select! {
                _ = &mut stop => return Ok(()),
                () = sleep(POLL) => {}
            }
        }
    }
}

fn reply_name(reply: &Reply) -> &'static str {
    match reply {
        Reply::Welcome(_) => "Welcome",
        Reply::AssignJob(_) => "AssignJob",
        Reply::LeaseRenewed(_) => "LeaseRenewed",
        Reply::CancelJob(_) => "CancelJob",
        Reply::Sysrq(_) => "Sysrq",
        Reply::Drain(_) => "Drain",
        Reply::UpgradeRequired(_) => "UpgradeRequired",
    }
}

fn apply_renewal(job: &mut AssignJob, renewed: LeaseRenewed) -> Result<()> {
    ensure!(
        (renewed.job_id, renewed.attempt, renewed.lease_id)
            == (job.job_id, job.attempt, job.lease_id)
            && renewed.lease_expires_at > job.lease_expires_at
            && !renewed.capability_token.is_empty(),
        "heartbeat must advance the original lease {}/{}/{} without changing ownership",
        job.job_id,
        job.attempt,
        job.lease_id
    );
    job.lease_expires_at = renewed.lease_expires_at;
    job.capability_token = renewed.capability_token;
    Ok(())
}

#[derive(Debug, Deserialize)]
struct Hint {
    session: String,
    accepting: bool,
    free: Option<FreeCapacity>,
}

#[derive(Debug, Deserialize, Serialize)]
struct FreeCapacity {
    cpu_millis: u64,
    memory_bytes: u64,
    disk_bytes: u64,
}

#[derive(Debug, Deserialize)]
struct HeartbeatDocument {
    session: String,
    generation: i64,
    accepting: bool,
}

#[derive(Debug)]
struct Intake {
    heartbeat: Option<HeartbeatDocument>,
    hint: Option<Hint>,
    observed_heartbeat: String,
}

impl Intake {
    fn advertises(&self, session: &str, accepting: bool) -> bool {
        self.hint
            .as_ref()
            .is_some_and(|hint| hint.session == session && hint.accepting == accepting)
    }

    fn confirms(&self, worker: &Worker, accepting: bool) -> bool {
        self.heartbeat.as_ref().is_some_and(|heartbeat| {
            heartbeat.generation == worker.generation && heartbeat.session == worker.session
        }) && self.advertises(&worker.session, accepting)
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct JobRow {
    id: i64,
    attempt: i32,
    observed_at_us: i64,
    lease_id: Option<i64>,
    lease_deadline_us: Option<i64>,
    committed_lease_id: Option<i64>,
    committed_at_us: Option<i64>,
    manifest: Option<serde_json::Value>,
    srcmd5: String,
    session_id: Option<String>,
    state: String,
    result: Option<String>,
}

impl JobRow {
    async fn archive(&self, worker: &str, stage: &str) -> Result<()> {
        archive(worker, stage, serde_json::json!({"job": self})).await
    }

    fn unclaimed(&self) -> Result<()> {
        ensure!(
            self.state == "scheduled"
                && self.attempt == 0
                && self.lease_id.is_none()
                && self.session_id.is_none()
                && self.committed_lease_id.is_none()
                && self.result.is_none(),
            "fixture already has a persisted claim: {self:?}"
        );
        Ok(())
    }

    fn owns(&self, worker: &Worker, job: &AssignJob) -> Result<()> {
        ensure!(
            u64::try_from(self.id)? == job.job_id
                && u32::try_from(self.attempt)? == job.attempt
                && self.lease_id.and_then(|lease| u64::try_from(lease).ok()) == Some(job.lease_id)
                && self
                    .lease_deadline_us
                    .and_then(|deadline| u64::try_from(deadline).ok())
                    .is_some_and(|deadline| deadline / 1_000_000 >= job.lease_expires_at)
                && self.session_id.as_deref() == Some(worker.session.as_str())
                && self.state == "building",
            "job is not in its original building lease: {self:?}"
        );
        Ok(())
    }

    fn settled(&self, job: &AssignJob) -> Result<()> {
        ensure!(
            u64::try_from(self.id)? == job.job_id
                && u32::try_from(self.attempt)? == job.attempt
                && self.committed_lease_id == Some(job.lease_id.try_into()?)
                && self.result.as_deref() == Some("failed")
                && matches!(self.state.as_str(), "finished" | "done"),
            "original attempt did not settle its result: {self:?}"
        );
        Ok(())
    }
}

async fn archive(worker: &str, stage: &str, evidence: impl Serialize) -> Result<()> {
    #[derive(Serialize)]
    struct Evidence<T> {
        observed_at_us: u128,
        #[serde(flatten)]
        data: T,
    }

    let report = PathBuf::from(env::var_os("UBS_DRAIN_REPORT").context("UBS_DRAIN_REPORT")?);
    let path = report.join(format!("{worker}-{stage}.json"));
    let evidence = Evidence {
        observed_at_us: SystemTime::now().duration_since(UNIX_EPOCH)?.as_micros(),
        data: evidence,
    };
    tokio::fs::write(&path, serde_json::to_vec_pretty(&evidence)?)
        .await
        .with_context(|| format!("write evidence {}", path.display()))
}

struct Lab {
    api: Api,
    bearer: String,
    a: Replica,
    b: Replica,
}

impl Lab {
    async fn open() -> Result<Self> {
        Self::open_with_token(&["protocol", "token"]).await
    }

    async fn open_with_token(token_command: &[&str]) -> Result<Self> {
        let pods = call(&["protocol", "dispatchers"]).await?;
        let mut names = pods.lines();
        let a = names.next().context("missing first dispatcher pod")?;
        let b = names.next().context("missing second dispatcher pod")?;
        ensure!(
            a != b && names.next().is_none(),
            "expected exactly two distinct dispatcher pods"
        );
        let (a, b) = tokio::try_join!(Replica::open(a), Replica::open(b))?;
        let bearer = call(token_command).await?;
        Ok(Self {
            api: Api::from_env().await?,
            bearer: bearer.trim().into(),
            a,
            b,
        })
    }

    async fn worker(&self, replica: &Replica, id: &str) -> Result<Worker> {
        self.worker_with_hello(replica, wire_hello(id)).await
    }

    async fn worker_with_hello(&self, replica: &Replica, hello: Hello) -> Result<Worker> {
        let id = hello.worker_id.clone();
        let (send, rx) = mpsc::channel(8);
        send.try_send(SessionRequest {
            message: Some(Request::Hello(hello)),
        })
        .map_err(|_| anyhow::anyhow!("worker Hello enqueue failed"))?;
        let mut replies = timeout(
            RPC,
            replica
                .gateway
                .clone()
                .session(authenticated(ReceiverStream::new(rx), &self.bearer)?),
        )
        .await
        .with_context(|| format!("open worker on {}", replica.pod))??
        .into_inner();
        let Some(Reply::Welcome(welcome)) = timeout(RPC, replies.message())
            .await??
            .and_then(|frame| frame.message)
        else {
            bail!("{} did not send Welcome for {id}", replica.pod);
        };
        ensure!(
            welcome.protocol_revision == SESSION_REVISION && welcome.heartbeat_interval == 3,
            "wrong fixture revision or heartbeat settings on {}",
            replica.pod
        );
        let generation = db(&["generation", &id]).await?;
        Ok(Worker {
            id,
            session: welcome.session_id,
            generation,
            heartbeat_interval: Duration::from_secs(welcome.heartbeat_interval.into()),
            send,
            replies,
        })
    }

    async fn intake(&self, id: &str, generation: i64) -> Result<Intake> {
        let raw = call(&["protocol", "state", id, &generation.to_string()]).await?;
        let mut lines = raw.lines();
        let heartbeat = lines.next().context("missing heartbeat GET result")?;
        let hint = lines
            .next()
            .context("missing generation intake GET result")?;
        Ok(Intake {
            heartbeat: (!heartbeat.is_empty())
                .then(|| serde_json::from_str(heartbeat))
                .transpose()?,
            hint: (!hint.is_empty())
                .then(|| serde_json::from_str(hint))
                .transpose()?,
            observed_heartbeat: heartbeat.into(),
        })
    }

    async fn accepting(
        &self,
        worker: &Worker,
        accepting: bool,
        job: Option<&AssignJob>,
    ) -> Result<Intake> {
        timeout(RPC, async {
            loop {
                worker.heartbeat(job)?;
                let state = self.intake(&worker.id, worker.generation).await?;
                if state.confirms(worker, accepting) {
                    return Ok(state);
                }
                sleep(POLL).await;
            }
        })
        .await
        .with_context(|| {
            format!(
                "{} generation {} did not advertise accepting={accepting}",
                worker.id, worker.generation
            )
        })?
    }

    async fn withdraw_held(&self, held: Held, old: Worker, current: &Worker) -> Result<Intake> {
        let Worker {
            id,
            session,
            generation,
            send,
            replies,
            ..
        } = old;
        drop((send, replies));
        held.release().await?;
        timeout(RPC, async {
            loop {
                let state = self.intake(&id, generation).await?;
                if state.advertises(&session, false) {
                    return Ok::<_, anyhow::Error>(());
                }
                sleep(POLL).await;
            }
        })
        .await
        .with_context(|| {
            format!("{id} generation {generation} did not withdraw after resuming")
        })??;

        // No current heartbeats between withdrawal and inspection: a
        // refresh could repair an incorrectly overwritten current hint.
        self.intake(&id, current.generation).await
    }

    async fn row(&self, project: &str, package: &str) -> Result<Option<JobRow>> {
        let rows: Vec<JobRow> = db(&["job", project, package]).await?;
        Ok(rows.into_iter().next())
    }

    async fn queued(&self, project: &str, package: &str) -> Result<JobRow> {
        timeout(WORKLOAD, async {
            loop {
                if let Some(row) = self.row(project, package).await? {
                    row.unclaimed()
                        .with_context(|| format!("{project}/{package}"))?;
                    return Ok(row);
                }
                sleep(POLL).await;
            }
        })
        .await
        .with_context(|| format!("no scheduled row for {project}/{package}"))?
    }

    async fn building(
        &self,
        project: &str,
        package: &str,
        worker: &Worker,
        job: &AssignJob,
    ) -> Result<JobRow> {
        timeout(RPC, async {
            loop {
                let row = self
                    .row(project, package)
                    .await?
                    .context("claimed job disappeared")?;
                if row.state == "building" {
                    row.owns(worker, job)?;
                    return Ok(row);
                }
                ensure!(
                    row.state == "dispatched",
                    "unexpected state after JobStarted: {row:?}"
                );
                sleep(POLL).await;
            }
        })
        .await
        .with_context(|| format!("{project}/{package} did not start its assigned lease"))?
    }

    async fn stage_result(
        &self,
        replica: &Replica,
        job: &AssignJob,
    ) -> Result<CommitResultRequest> {
        // Workers treat the assignment's capability as an opaque credential.
        let cap = job.capability_token.as_str();
        let begin = lease_request(
            BeginUploadRequest {
                job_id: job.job_id,
                attempt: job.attempt,
            },
            &self.bearer,
            cap,
        )?;
        let target = timeout(RPC, replica.gateway.clone().begin_upload(begin))
            .await
            .context("BeginUpload deadline")?
            .map_err(|status| anyhow::anyhow!("BeginUpload failed: {}", status.code()))?
            .into_inner();
        let staged = timeout(RPC, upload::stage_logfile(&target, cap))
            .await
            .context("stage logfile deadline")??;
        Ok(CommitResultRequest {
            job_id: job.job_id,
            attempt: job.attempt,
            lease_id: job.lease_id,
            outcome: JobOutcome::Failed.into(),
            files: vec![staged],
            ..Default::default()
        })
    }

    fn result_request(
        &self,
        job: &AssignJob,
        result: CommitResultRequest,
    ) -> Result<tonic::Request<CommitResultRequest>> {
        lease_request(result, &self.bearer, &job.capability_token)
    }

    async fn commit(&self, replica: &Replica, worker: &Worker, job: &AssignJob) -> Result<()> {
        let result = self.stage_result(replica, job).await?;
        let response = replica
            .commit_result(self.result_request(job, result)?)
            .await?
            .map_err(|status| anyhow::anyhow!("CommitResult failed: {}", status.code()))?;
        ensure!(
            response.status == i32::from(CommitResultStatus::Accepted),
            "result not accepted for lease {}: status {}",
            job.lease_id,
            response.status
        );
        worker.report_committed(job)
    }
}

fn worker_id(case: &str) -> String {
    format!("qa-drain-{case}")
}

pub(super) async fn prove_token_expiry() -> Result<()> {
    let lab = Lab::open_with_token(&["protocol", "token", "short"]).await?;
    let mut observer = lab.worker(&lab.b, &worker_id(SHORT_IDENTITY_CASE)).await?;
    // No Ready, active lease, or concurrent session for this identity: the
    // raw terminal status distinguishes token expiry from a transport close.
    let mut interval = tokio::time::interval(observer.heartbeat_interval);
    let status = timeout(Duration::from_secs(110), async {
        loop {
            tokio::select! {
                _ = interval.tick() => observer.heartbeat(None)?,
                frame = observer.replies.message() => match frame {
                    Err(status) => return Ok::<_, anyhow::Error>(status),
                    Ok(_) => bail!("unexpected frame or EOF on the token-expiry control stream"),
                }
            }
        }
    })
    .await
    .context("short-lived control session did not expire")??;
    ensure!(
        status.code() == tonic::Code::Unavailable && status.message() == "worker session expired",
        "unexpected terminal status on the token-expiry control stream: {}",
        status.code()
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires the disposable worker-drain kind lab"]
async fn ready_zero_with_spare_slot_preserves_lease() -> Result<()> {
    let _serial = SERIAL.lock().await;
    let lab = Lab::open().await?;
    let project = format!("ubs-e2e:qa-drain-{}", Uuid::new_v4().simple());
    let result = active_case(&lab, &project).await;
    clean_project(&project, result).await
}

async fn clean_project(project: &str, result: Result<()>) -> Result<()> {
    let cleanup = async {
        call(&["lifecycle", "delete", project]).await?;
        timeout(HOOK, async {
            loop {
                let remaining: bool = db(&["runnable", project]).await?;
                if !remaining {
                    return Ok::<_, anyhow::Error>(());
                }
                sleep(POLL).await;
            }
        })
        .await
        .context("deletion left runnable protocol fixture jobs")?
    }
    .await;
    match (result, cleanup) {
        (result, Ok(())) => result,
        (Ok(()), Err(cleanup)) => Err(cleanup).context("delete protocol fixture"),
        (Err(error), Err(cleanup)) => {
            Err(error.context(format!("fixture cleanup also failed: {cleanup:#}")))
        }
    }
}

async fn active_case(lab: &Lab, project: &str) -> Result<()> {
    let id = worker_id("active");
    let label = |stage| format!("{id}-{stage}");
    let away = worker_id("away");
    let down = worker_id("down");
    // Registration alone creates a known worker but cannot create liveness.
    // A disabled registered worker supplies the independent away control.
    drop(lab.worker(&lab.b, &down).await?);
    drop(lab.worker(&lab.b, &away).await?);
    call(&[
        "lifecycle",
        "worker-availability",
        "disable",
        &away,
        "qa-drain-control",
    ])
    .await?;
    let baseline = lab.api.snapshot(&label("baseline")).await?.clients;
    let observer = DrainObserver {
        lab,
        id: &id,
        away: &away,
        down: &down,
        baseline,
    };
    call(&["lifecycle", "project-kata", project]).await?;
    call(&["lifecycle", "submit", project, MAIN_PACKAGE, "fast"]).await?;
    let first = lab.queued(project, MAIN_PACKAGE).await?;
    let mut a = lab.worker(&lab.a, &id).await?;
    a.ready(2)?;
    let mut job = a.assign(first.id.try_into()?).await?;
    a.started(&job)?;
    a.ready(1)?;
    timeout(RPC, async {
        loop {
            a.heartbeat(Some(&job))?;
            let before = lab.api.snapshot(&label("spare-slot")).await?;
            if before.idle(&id) && before.building(&id, MAIN_PACKAGE) {
                ensure!(
                    before.clients == baseline + 2,
                    "expected separate building and idle clients"
                );
                return Ok::<_, anyhow::Error>(());
            }
            sleep(POLL).await;
        }
    })
    .await
    .context("expected a building and idle entry for the partially occupied worker")??;

    a.ready(0)?;
    let generation = a.generation;
    let session = a.session.clone();
    let renewed = Cell::new(false);
    let (finished, stop) = oneshot::channel();
    let drive = async {
        a.renew(&mut job).await?;
        renewed.set(true);
        lab.accepting(&a, false, Some(&job)).await?;
        competing_work(lab, project, &mut a, &mut job).await?;
        let _ = finished.send(());
        Ok(())
    };
    tokio::try_join!(observer.watch(generation, &session, &renewed, stop), drive)?;
    lab.commit(&lab.a, &a, &job).await?;
    timeout(RPC, async {
        loop {
            let last = lab.api.snapshot(&label("last-report")).await?;
            last.withdrawn(&id)?;
            if !last.building(&id, MAIN_PACKAGE) {
                lab.row(project, MAIN_PACKAGE)
                    .await?
                    .context("settled job missing")?
                    .settled(&job)?;
                return Ok::<_, anyhow::Error>(());
            }
            a.heartbeat(None)?;
            sleep(POLL).await;
        }
    })
    .await
    .context("completed original lease still building in XML")??;
    Ok(())
}

async fn competing_work(
    lab: &Lab,
    project: &str,
    a: &mut Worker,
    job: &mut AssignJob,
) -> Result<()> {
    let active = lab
        .row(project, MAIN_PACKAGE)
        .await?
        .context("active job disappeared")?;
    active.owns(a, job)?;
    active.archive(&a.id, "renewed-lease").await?;

    // Publish the competing job only after the gRPC renewal has acknowledged
    // the zero in stream order. The new queue wakeup can race scans on either
    // replica, but no pre-fence scan could have selected this job.
    let submit = async {
        call(&["lifecycle", "submit", project, NEXT_PACKAGE, "fast"]).await?;
        lab.queued(project, NEXT_PACKAGE).await
    };
    tokio::pin!(submit);
    let second = tokio::select! {
        row = &mut submit => row?,
        outcome = a.no_assignment(job, WORKLOAD + HOOK) => {
            outcome?;
            bail!("second package did not reach the queue");
        }
    };
    a.no_assignment(job, Duration::from_secs(4)).await?;
    let unclaimed = lab.queued(project, NEXT_PACKAGE).await?;
    ensure!(
        second.id == unclaimed.id,
        "queued job was unexpectedly replaced"
    );
    let active = lab
        .row(project, MAIN_PACKAGE)
        .await?
        .context("active job disappeared")?;
    active.owns(a, job)?;

    let mut b = lab.worker(&lab.b, &worker_id("control")).await?;
    b.ready(1)?;
    // Leave the offer unread until the second replica has durably claimed it.
    // Withdraw credit after the offer reaches the worker. The controlled client
    // releases that assignment without sending JobStarted.
    let claimed = async {
        timeout(RPC, async {
            loop {
                let row = lab
                    .row(project, NEXT_PACKAGE)
                    .await?
                    .context("probe disappeared")?;
                if row.state == "dispatched" {
                    ensure!(
                        row.session_id.as_deref() == Some(b.session.as_str()),
                        "wrong claimant: {row:?}"
                    );
                    return Ok::<_, anyhow::Error>(row);
                }
                sleep(POLL).await;
            }
        })
        .await
        .context("second replica did not durably claim the probe")?
    };
    let claimed = tokio::select! {
        row = claimed => row?,
        outcome = a.no_assignment(job, RPC * 2) => {
            outcome?;
            bail!("second replica did not dispatch the waiting job");
        }
    };
    let alternative = b.assign(second.id.try_into()?).await?;
    b.ready(0)?;
    ensure!(
        alternative.attempt == 1
            && claimed.attempt == 1
            && claimed.lease_id == Some(alternative.lease_id.try_into()?),
        "the draining worker consumed an attempt or changed the offered lease"
    );
    lab.accepting(&b, false, None).await?;
    b.send(Request::JobFinished(JobFinished {
        job_id: alternative.job_id,
        attempt: alternative.attempt,
        outcome: JobOutcome::Badhost.into(),
        committed: false,
    }))?;
    let released = async {
        timeout(RPC, async {
            loop {
                let row = lab
                    .row(project, NEXT_PACKAGE)
                    .await?
                    .context("probe disappeared")?;
                if row.state == "scheduled" {
                    ensure!(
                        row.attempt == 1
                            && row.lease_id.is_none()
                            && row.committed_lease_id.is_none()
                            && row.result.is_none(),
                        "late offer was not cleanly released: {row:?}"
                    );
                    return Ok::<_, anyhow::Error>(());
                }
                ensure!(
                    row.state == "dispatched",
                    "late offer unexpectedly executed: {row:?}"
                );
                sleep(POLL).await;
            }
        })
        .await
        .context("late offer lease was not released")?
    };
    tokio::select! {
        outcome = released => outcome?,
        outcome = a.no_assignment(job, RPC * 2) => {
            outcome?;
            bail!("late offer did not return to the queue");
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Close {
    QueueZero,
    DropZero,
    Crash,
}

async fn close_case(how: Close, name: &str) -> Result<()> {
    let _serial = SERIAL.lock().await;
    let lab = Lab::open().await?;
    let id = worker_id(name);
    let baseline = lab.api.snapshot(&format!("{id}-baseline")).await?.clients;
    let worker = lab.worker(&lab.a, &id).await?;
    worker.ready(2)?;
    lab.accepting(&worker, true, None).await?;
    let before = lab.api.snapshot(&format!("{id}-accepting")).await?;
    ensure!(
        before.idle(&id) && before.clients == baseline + 1,
        "worker was never idle"
    );
    let generation = worker.generation;
    let session = worker.session.clone();
    match how {
        Close::QueueZero => worker.ready(0)?,
        // Deliberately sever the transport without ever putting the final
        // zero on the outgoing stream. Only disconnect cleanup can revoke it.
        Close::DropZero => {}
        Close::Crash => {
            worker.heartbeat(None)?;
            lab.accepting(&worker, true, None).await?;
            call(&["protocol", "crash", &lab.a.pod]).await?;
        }
    }
    drop(worker);

    let crashed = matches!(how, Close::Crash);
    if crashed {
        let state = lab.intake(&id, generation).await?;
        ensure!(
            state.heartbeat.is_some() && state.hint.as_ref().is_some_and(|hint| hint.accepting),
            "replica crash must leave its positive presence to expire naturally: {state:?}"
        );
        let xml = lab.api.snapshot(&format!("{id}-before-expiry")).await?;
        ensure!(
            xml.idle(&id),
            "crash must not synchronously remove idle presence"
        );
    }
    let cleanup_deadline = Instant::now() + RPC;
    timeout(EXPIRY, async {
        loop {
            let state = lab.intake(&id, generation).await?;
            let xml = lab.api.snapshot(&format!("{id}-closing")).await?;
            if crashed {
                ensure!(
                    state.hint.as_ref().is_none_or(|hint| hint.accepting),
                    "disconnect cleanup ran in the crash case: {state:?}"
                );
                if state.hint.is_none() && state.heartbeat.is_none() && xml.down(&id) {
                    ensure!(
                        !xml.away(&id) && !xml.idle(&id) && xml.clients == baseline,
                        "TTL expiration must be down, not away or idle"
                    );
                    return Ok(());
                }
            } else {
                let revoked = state
                    .hint
                    .as_ref()
                    .is_some_and(|hint| hint.session == session && !hint.accepting);
                if revoked || Instant::now() >= cleanup_deadline {
                    ensure!(
                        state.heartbeat.is_some(),
                        "disconnect incorrectly expired liveness"
                    );
                    xml.withdrawn(&id)?;
                    ensure!(
                        !xml.away(&id) && !xml.down(&id) && xml.clients == baseline,
                        "closed worker changed liveness or is still counted as a client"
                    );
                    ensure!(
                        revoked,
                        "disconnect did not revoke the registered generation: {state:?}"
                    );
                    return Ok(());
                }
            }
            sleep(POLL).await;
        }
    })
    .await
    .with_context(|| format!("{id} did not reach its required close/expiry state"))??;
    if crashed {
        call(&["protocol", "recovery"]).await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires the disposable worker-drain kind lab"]
async fn immediate_close_after_zero() -> Result<()> {
    close_case(Close::QueueZero, "immediate").await
}

#[tokio::test]
#[ignore = "requires the disposable worker-drain kind lab"]
async fn dropped_final_zero_is_revoked_by_disconnect() -> Result<()> {
    close_case(Close::DropZero, "dropped").await
}

#[tokio::test]
#[ignore = "requires the disposable worker-drain kind lab"]
async fn crashed_replica_expires_without_disconnect_cleanup() -> Result<()> {
    close_case(Close::Crash, "crash").await
}

#[tokio::test]
#[ignore = "requires the disposable worker-drain kind lab"]
async fn generations_fence_delayed_intake_across_replicas() -> Result<()> {
    let _serial = SERIAL.lock().await;
    let lab = Lab::open().await?;
    let project = format!("ubs-e2e:qa-drain-{}", Uuid::new_v4().simple());
    let result = generation_case(&lab, &project).await;
    clean_project(&project, result).await
}

async fn generation_case(lab: &Lab, project: &str) -> Result<()> {
    call(&["lifecycle", "project-kata", project]).await?;
    let id = worker_id("generation");
    let label = |stage| format!("{id}-{stage}");
    let baseline = lab.api.snapshot(&label("baseline")).await?.clients;
    let old = lab.worker(&lab.a, &id).await?;
    old.ready(2)?;
    let observed = lab.accepting(&old, true, None).await?;
    ensure!(
        observed.heartbeat.as_ref().is_some_and(|doc| doc.accepting),
        "old stream did not publish a positive heartbeat: {observed:?}"
    );
    ensure!(
        lab.api.snapshot(&label("old-idle")).await?.idle(&id),
        "old replica never became idle"
    );

    let held = lab.a.hold().await?;
    let mut new = lab.worker(&lab.b, &id).await?;
    ensure!(
        new.generation > old.generation && new.session != old.session,
        "cross-replica reconnect must advance the registration generation"
    );
    lab.accepting(&new, false, None).await?;
    // Replay the observed heartbeat to model an old write arriving late, not
    // a frame on the canceled stream. This does not touch either readiness key.
    call(&[
        "protocol",
        "replay-observed-heartbeat",
        &id,
        &observed.observed_heartbeat,
    ])
    .await?;
    let stale = lab.intake(&id, new.generation).await?;
    let old_hint = lab.intake(&id, old.generation).await?;
    ensure!(
        stale
            .heartbeat
            .as_ref()
            .is_some_and(|heartbeat| heartbeat.generation == old.generation
                && heartbeat.session == old.session
                && heartbeat.accepting)
            && old_hint.advertises(&old.session, true)
            && stale.advertises(&new.session, false),
        "expected only the old generation to advertise capacity: old={old_hint:?}, current={stale:?}"
    );
    let before = lab
        .api
        .snapshot(&label("stale-positive-before-ready"))
        .await?;
    ensure!(
        before.down(&id) && !before.idle(&id) && before.clients == baseline,
        "old heartbeat leaked into the new registration"
    );
    lab.accepting(&new, false, None).await?;

    // The real old actor withdraws only after the new generation registered.
    // Resume A before staging the workload, not across the scheduler wait.
    let current = lab.withdraw_held(held, old, &new).await?;
    ensure!(
        current.confirms(&new, false),
        "old withdrawal clobbered current intake: {current:?}"
    );

    let hold_for = new.heartbeat_interval * 3;
    let probe = new
        .while_idle(async {
            call(&["lifecycle", "submit", project, GENERATION_PACKAGE, "fast"]).await?;
            let probe = lab.queued(project, GENERATION_PACKAGE).await?;
            probe.archive(&id, "queued-before-ready").await?;
            let until = Instant::now() + hold_for;
            timeout(hold_for + RPC, async {
                loop {
                    let xml = lab.api.snapshot(&label("queued-before-ready")).await?;
                    xml.withdrawn(&id)?;
                    ensure!(
                        !xml.away(&id) && !xml.down(&id) && xml.clients == baseline,
                        "new generation lost liveness or added a client before Ready: {xml:?}"
                    );
                    let current = lab
                        .row(project, GENERATION_PACKAGE)
                        .await?
                        .context("pre-Ready probe disappeared")?;
                    current.unclaimed()?;
                    ensure!(current.id == probe.id, "pre-Ready probe was replaced");
                    if Instant::now() >= until {
                        current.archive(&id, "still-queued-before-ready").await?;
                        return Ok::<_, anyhow::Error>(probe);
                    }
                    sleep(POLL).await;
                }
            })
            .await
            .context("could not observe the queued probe across pre-Ready heartbeats")?
        })
        .await?;

    new.ready(2)?;
    let job = new.assign(probe.id.try_into()?).await?;
    ensure!(
        job.attempt == 1,
        "new generation did not receive the probe's first attempt"
    );
    new.started(&job)?;
    new.ready(0)?;
    let started = lab
        .building(project, GENERATION_PACKAGE, &new, &job)
        .await?;
    started.archive(&id, "claimed-after-ready").await?;
    lab.accepting(&new, false, Some(&job)).await?;
    lab.commit(&lab.b, &new, &job).await?;
    let settled = lab
        .row(project, GENERATION_PACKAGE)
        .await?
        .context("settled generation probe missing")?;
    settled.settled(&job)?;
    settled.archive(&id, "probe-result").await?;
    lab.api
        .snapshot(&label("new-generation-probe-settled"))
        .await?
        .withdrawn(&id)?;

    // Exercise a late withdrawal against a positive generation too: checking
    // only a negative successor would miss an old write that cleared its Ready.
    new.ready(2)?;
    lab.accepting(&new, true, None).await?;
    let held = lab.b.hold().await?;
    let successor = lab.worker(&lab.a, &id).await?;
    ensure!(
        successor.generation > new.generation && successor.session != new.session,
        "return to the first replica did not register a distinct generation"
    );
    successor.ready(2)?;
    lab.accepting(&successor, true, None).await?;
    ensure!(
        lab.intake(&id, new.generation)
            .await?
            .advertises(&new.session, true),
        "old positive hint did not survive until the successor was ready"
    );
    let current = lab.withdraw_held(held, new, &successor).await?;
    ensure!(
        current.confirms(&successor, true),
        "old withdrawal cleared the successor's positive Ready: {current:?}"
    );
    let after = lab
        .api
        .snapshot(&label("old-withdrawal-after-new-ready"))
        .await?;
    ensure!(
        after.idle(&id) && after.clients == baseline + 1,
        "old withdrawal hid the successor's idle capacity: {after:?}"
    );
    Ok(())
}

const RESULT_PACKAGE: &str = "protocol-result";

async fn staged_attempt(
    lab: &Lab,
    project: &str,
    case: &str,
) -> Result<(Worker, AssignJob, JobRow, CommitResultRequest)> {
    call(&["lifecycle", "project-kata", project]).await?;
    call(&["lifecycle", "submit", project, RESULT_PACKAGE, "fast"]).await?;
    let queued = lab.queued(project, RESULT_PACKAGE).await?;
    let mut worker = lab.worker(&lab.a, &worker_id(case)).await?;
    worker.ready(1)?;
    let job = worker.assign(queued.id.try_into()?).await?;
    ensure!(
        job.attempt == 1 && job.lease_id != 0,
        "expected first live lease"
    );
    worker.started(&job)?;
    worker.ready(0)?;
    let row = lab.building(project, RESULT_PACKAGE, &worker, &job).await?;
    row.archive(&worker.id, "live-before-commit").await?;
    let result = lab.stage_result(&lab.a, &job).await?;
    Ok((worker, job, row, result))
}

fn failed_precondition(
    response: std::result::Result<CommitResultResponse, tonic::Status>,
    label: &str,
) -> Result<()> {
    match response {
        Err(status) if status.code() == tonic::Code::FailedPrecondition => Ok(()),
        Err(status) => bail!(
            "{label}: expected FAILED_PRECONDITION, got {}",
            status.code()
        ),
        Ok(reply) => bail!(
            "{label}: expected FAILED_PRECONDITION, got status {}",
            reply.status
        ),
    }
}

#[tokio::test]
#[ignore = "requires the disposable worker-drain kind lab"]
async fn expired_uncommitted_lease_cannot_submit() -> Result<()> {
    let _serial = SERIAL.lock().await;
    let lab = Lab::open().await?;
    let project = format!("ubs-e2e:qa-drain-{}", Uuid::new_v4().simple());
    let result = expired_commit_case(&lab, &project).await;
    clean_project(&project, result).await
}

async fn expired_commit_case(lab: &Lab, project: &str) -> Result<()> {
    let (worker, job, live, result) = staged_attempt(lab, project, "expired-result").await?;
    let id = worker.id.clone();
    let deadline = live.lease_deadline_us.context("missing lease deadline")?;
    ensure!(live.observed_at_us < deadline, "lease was already expired");

    // A lost transport neither renews nor releases a started Package lease.
    // Wait on the database clock, retaining the original opaque capability and
    // staged manifest. The RPC is within the capability's retry grace period.
    drop(worker);
    let expired = timeout(Duration::from_secs(75), async {
        loop {
            let row = lab
                .row(project, RESULT_PACKAGE)
                .await?
                .context("expired job disappeared")?;
            ensure!(
                row.id == live.id
                    && row.attempt == live.attempt
                    && row.committed_lease_id.is_none()
                    && row.result.is_none(),
                "original uncommitted attempt was replaced: {row:?}"
            );
            match row.state.as_str() {
                "building" => ensure!(
                    row.lease_id == live.lease_id
                        && row.lease_deadline_us == Some(deadline)
                        && row.session_id == live.session_id,
                    "original lease changed without a heartbeat: {row:?}"
                ),
                "scheduled" => ensure!(
                    row.observed_at_us >= deadline
                        && row.lease_id.is_none()
                        && row.session_id.is_none(),
                    "attempt requeued before lease expiry: {row:?}"
                ),
                _ => bail!("unexpected state before expired submission: {row:?}"),
            }
            if row.observed_at_us >= deadline {
                return Ok(row);
            }
            sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .context("original lease did not expire")??;
    expired.archive(&id, "expired-before-commit").await?;

    failed_precondition(
        lab.b
            .commit_result(lab.result_request(&job, result)?)
            .await?,
        "uncommitted expired lease",
    )?;
    let after = lab
        .row(project, RESULT_PACKAGE)
        .await?
        .context("expired job disappeared")?;
    ensure!(
        after.id == live.id
            && after.attempt == live.attempt
            && after.committed_lease_id.is_none()
            && after.committed_at_us.is_none()
            && after.manifest.is_none()
            && after.result.is_none()
            && matches!(after.state.as_str(), "building" | "scheduled"),
        "expired submission changed the result: {after:?}"
    );
    archive(
        &id,
        "expired-commit-rejected",
        serde_json::json!({"project": project, "job": after, "replica": lab.b.pod,
                           "status": "FAILED_PRECONDITION"}),
    )
    .await
}

#[tokio::test]
#[ignore = "requires the disposable worker-drain kind lab"]
async fn concurrent_identical_results_settle_once_and_conflicts_are_fenced() -> Result<()> {
    let _serial = SERIAL.lock().await;
    let lab = Lab::open().await?;
    let project = format!("ubs-e2e:qa-drain-{}", Uuid::new_v4().simple());
    let result = concurrent_commit_case(&lab, &project).await;
    clean_project(&project, result).await
}

async fn concurrent_commit_case(lab: &Lab, project: &str) -> Result<()> {
    use CommitResultStatus::{Accepted, AlreadyCommitted};

    let (worker, job, live, result) = staged_attempt(lab, project, "concurrent-result").await?;
    // Construct both requests from the exact same staged manifest and start
    // both network RPCs together on distinct connected dispatcher replicas.
    let a = lab.result_request(&job, result.clone())?;
    let b = lab.result_request(&job, result.clone())?;
    let (a, b) = tokio::join!(lab.a.commit_result(a), lab.b.commit_result(b));
    let status = |reply: std::result::Result<CommitResultResponse, tonic::Status>| {
        let response =
            reply.map_err(|status| anyhow::anyhow!("CommitResult failed: {}", status.code()))?;
        ensure!(
            response.mismatched.is_empty(),
            "identical submission had a staging mismatch"
        );
        CommitResultStatus::try_from(response.status).context("unknown CommitResult status")
    };
    let statuses = (status(a?)?, status(b?)?);
    ensure!(
        matches!(
            statuses,
            (Accepted, AlreadyCommitted) | (AlreadyCommitted, Accepted)
        ),
        "expected one ACCEPTED and one ALREADY_COMMITTED, got {statuses:?}"
    );
    worker.report_committed(&job)?;

    let committed = lab
        .row(project, RESULT_PACKAGE)
        .await?
        .context("committed job disappeared")?;
    committed.settled(&job)?;
    let committed_at = committed
        .committed_at_us
        .context("accepted result has no settlement time")?;
    let [log] = result.files.as_slice() else {
        bail!("expected one staged logfile");
    };
    let manifest = serde_json::json!([
        {"name": log.name, "size": log.size, "sha256": log.sha256, "md5": log.md5}
    ]);
    ensure!(
        committed.manifest.as_ref() == Some(&manifest)
            && committed.lease_id.is_none()
            && committed.session_id.is_none(),
        "accepted result did not settle the original staged manifest: {committed:?}"
    );
    committed
        .archive(&worker.id, "concurrent-commit-settled")
        .await?;

    // Both replacements are valid result shapes but differ in outcome from
    // the sealed result. They must not be treated as an idempotent retry.
    let mut conflicting = result;
    for (replica, outcome) in [
        (&lab.a, JobOutcome::Succeeded),
        (&lab.b, JobOutcome::Unchanged),
    ] {
        conflicting.outcome = outcome.into();
        failed_precondition(
            replica
                .commit_result(lab.result_request(&job, conflicting.clone())?)
                .await?,
            outcome.as_str_name(),
        )?;
    }

    type History = (i64, i32, String, Option<String>, String);
    let history: Vec<History> = timeout(WORKLOAD, async {
        loop {
            let history: Vec<History> = db(&["history", project, RESULT_PACKAGE]).await?;
            if !history.is_empty() {
                return Ok::<_, anyhow::Error>(history);
            }
            sleep(POLL).await;
        }
    })
    .await
    .context("accepted result did not produce a terminal history entry")??;
    let [(job_id, attempt, code, owner, srcmd5)] = history.as_slice() else {
        bail!("expected exactly one terminal history entry, got {history:?}");
    };
    ensure!(
        *job_id == live.id
            && *attempt == live.attempt
            && code == "failed"
            && owner.as_deref() == Some(worker.id.as_str())
            && srcmd5 == &live.srcmd5,
        "terminal history does not identify the original settled result: {history:?}"
    );
    let after = lab
        .row(project, RESULT_PACKAGE)
        .await?
        .context("settled job disappeared")?;
    after.settled(&job)?;
    ensure!(
        after.committed_at_us == Some(committed_at) && after.manifest.as_ref() == Some(&manifest),
        "a retry rewrote the settlement: {after:?}"
    );
    archive(
        &worker.id,
        "commit-results",
        serde_json::json!({
            "project": project, "job": after, "history": history,
            "race": [
                {"replica": lab.a.pod, "status": statuses.0.as_str_name()},
                {"replica": lab.b.pod, "status": statuses.1.as_str_name()},
            ],
            "conflicts": [
                {"replica": lab.a.pod, "outcome": "succeeded", "status": "FAILED_PRECONDITION"},
                {"replica": lab.b.pod, "outcome": "unchanged", "status": "FAILED_PRECONDITION"},
            ],
        }),
    )
    .await
}
