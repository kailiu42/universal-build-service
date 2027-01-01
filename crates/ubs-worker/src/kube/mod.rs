//! Kubernetes controller; the API identity never leaves this process.

mod execution;
pub(crate) mod manifest;
mod monitor;
mod state;
#[cfg(test)]
mod tests;
mod yocto;

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs, io,
    net::IpAddr,
    os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _},
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use tokio::time::{self, Instant};
use ubs_kube::{Client, Error, METADATA_LIST};
use ubs_proto::worker::v1::{AssignJob, ResourceVector};
use url::Url;

use crate::resources::MIB;

const OWNER: &str = "ubs.build/owner";
const INTENT: &str = "ubs.build/intent";
const POLL: Duration = Duration::from_secs(1);

pub(crate) use execution::{Completion, Report};
pub(crate) use manifest::{JobSpec, Phase, TemporaryVolume};
pub(crate) use monitor::{Observation, Outcome, PhaseState, phase_state};
pub(crate) use yocto::YoctoCompletion;

#[derive(Clone, Debug)]
pub(crate) struct Kubernetes {
    pub(crate) namespace: String,
    pub(crate) owner: String,
    /// Trusted pod-worker image for Package and the Yocto fetch/transfer phases.
    pub(crate) image: String,
    pub(crate) apparmor_profile: Option<String>,
    pub(crate) storage_ip: IpAddr,
    pub(crate) storage_hostname: String,
    pub(crate) node_selector: BTreeMap<String, String>,
    /// A Kata RuntimeClass; omit for Linux user namespaces.
    pub(crate) runtime_class: Option<String>,
    /// Per-Job margin for writable layers and logs, in MiB.
    pub(crate) disk_overhead: u64,
    pub(crate) input_budget: u64,
    pub(crate) output_budget: u64,
}

pub(crate) const fn default_disk_overhead() -> u64 {
    4096
}

fn dns_label(value: &str) -> bool {
    (1..=63).contains(&value.len())
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value.as_bytes()[value.len() - 1].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

impl Kubernetes {
    pub(crate) fn is_kata(&self) -> bool {
        self.runtime_class.is_some()
    }

    pub(crate) fn input_bytes(&self) -> u64 {
        self.input_budget * MIB
    }

    pub(crate) fn output_bytes(&self) -> u64 {
        self.output_budget * MIB
    }

    pub(crate) fn disk_overhead_bytes(&self) -> u64 {
        (self.disk_overhead + self.input_budget + self.output_budget) * MIB
    }

    pub(crate) fn validate(&self, origins: &[String]) -> Result<()> {
        ensure!(
            dns_label(&self.namespace) && dns_label(&self.owner),
            "invalid Kubernetes namespace or owner label"
        );
        ensure!(
            self.runtime_class.as_deref().is_none_or(dns_label),
            "invalid Kubernetes Kata RuntimeClass name"
        );
        ensure!(
            self.is_kata() || self.apparmor_profile.is_some(),
            "userns Kubernetes builds require a Localhost AppArmor profile"
        );
        ensure!(
            self.apparmor_profile
                .as_deref()
                .is_none_or(|name| name == "ubs-pod-build"),
            "Kubernetes AppArmor profile must be ubs-pod-build"
        );
        ensure!(
            crate::config::pinned_image(&self.image),
            "Kubernetes build image must be pinned by SHA-256 digest"
        );
        ensure!(
            self.node_selector
                .get("ubs.io.node-restriction.kubernetes.io/build")
                .is_some_and(|label| !label.is_empty()),
            "Kubernetes requires a dedicated build node selector"
        );
        ensure!(
            self.disk_overhead > 0 && self.input_budget >= 2 && self.output_budget > 0,
            "Kubernetes disk budgets require positive margins and at least 2MiB for input"
        );
        ensure!(
            self.disk_overhead
                .checked_add(self.input_budget)
                .and_then(|total| total.checked_add(self.output_budget))
                .is_some_and(|total| total <= i64::MAX as u64 / MIB),
            "invalid Kubernetes disk budgets: total must fit in a signed byte quantity"
        );
        ensure!(
            self.storage_ip.is_ipv4() && ubs_kube::usable_ip(self.storage_ip),
            "Kubernetes requires a usable pinned IPv4 storage address"
        );
        ensure!(
            self.storage_hostname.len() <= 253
                && self.storage_hostname.split('.').all(dns_label)
                && self.storage_hostname.parse::<IpAddr>().is_err(),
            "invalid Kubernetes storage hostname"
        );
        ensure!(
            !origins.is_empty()
                && origins.iter().all(|origin| Url::parse(origin)
                    .is_ok_and(|url| url.host_str() == Some(self.storage_hostname.as_str())
                        && url.port_or_known_default() == Some(443))),
            "Kubernetes storage origins must use the pinned HTTPS hostname on port 443"
        );
        Ok(())
    }
}

pub(crate) struct Controller {
    client: Client,
    cfg: Kubernetes,
    root: PathBuf,
    _state_writer: fs::File,
    yocto_retiring: Mutex<HashSet<(u32, u64, u32)>>,
}

struct YoctoRetirement<'a> {
    controller: &'a Controller,
    attempt: (u32, u64, u32),
}

impl Drop for YoctoRetirement<'_> {
    fn drop(&mut self) {
        self.controller
            .yocto_retiring
            .lock()
            .expect("Yocto retirement registry")
            .remove(&self.attempt);
    }
}

#[derive(Clone, Copy)]
enum JobLayout<'a> {
    Uniform,
    Yocto { executor: &'a str },
}

impl JobLayout<'_> {
    fn validate_images(self, pod: &Value, trusted_image: &str) -> Result<()> {
        let init = pod["initContainers"].as_array();
        let containers = pod["containers"]
            .as_array()
            .context("missing Kubernetes Job phases")?;
        let mut phases = init.into_iter().flatten().chain(containers);
        let matches = match self {
            Self::Uniform => phases.all(|phase| phase["image"] == trusted_image),
            Self::Yocto { executor } => {
                let expected = [
                    ("fetch", trusted_image),
                    ("build", executor),
                    ("transfer", trusted_image),
                ];
                init.is_some_and(|phases| phases.len() == 2)
                    && containers.len() == 1
                    && crate::config::pinned_image(executor)
                    && phases.zip(expected).all(|(phase, (name, image))| {
                        phase["name"] == name && phase["image"] == image
                    })
            }
        };
        ensure!(
            matches,
            "Kubernetes Job phase does not match its pinned image"
        );
        Ok(())
    }
}

impl Controller {
    pub(crate) async fn new(cfg: &Kubernetes, build_root: PathBuf) -> Result<Self> {
        let client =
            Client::in_cluster(|controller_namespace| controller_namespace != cfg.namespace)
                .await
                .context("loading Kubernetes API credentials")?;
        let controller = Self::with_client(cfg, build_root, client).await?;
        controller.verify_boundary().await?;
        Ok(controller)
    }

    async fn with_client(cfg: &Kubernetes, build_root: PathBuf, client: Client) -> Result<Self> {
        let version = client.get("/version").await?;
        let major = version["major"]
            .as_str()
            .and_then(|s| s.parse::<u32>().ok());
        let minor = version["minor"]
            .as_str()
            .and_then(|s| s.trim_end_matches('+').parse::<u32>().ok());
        ensure!(
            major.zip(minor).is_some_and(|v| v >= (1, 36)),
            "Kubernetes worker requires Kubernetes 1.36 or later"
        );
        let root = build_root.join("kubernetes");
        match fs::DirBuilder::new().mode(0o700).create(&root) {
            Ok(()) => fs::File::open(build_root)?.sync_all()?,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                ensure!(
                    root.symlink_metadata()?.is_dir(),
                    "invalid Kubernetes PVC state directory"
                );
            }
            Err(error) => return Err(error.into()),
        }
        let writer = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(root.join(".controller-writer"))?;
        writer
            .try_lock()
            .context("another controller owns this Kubernetes state")?;
        Ok(Self {
            client,
            cfg: cfg.clone(),
            root,
            _state_writer: writer,
            yocto_retiring: Mutex::default(),
        })
    }

    fn retire_yocto(&self, attempt: (u32, u64, u32)) -> YoctoRetirement<'_> {
        self.yocto_retiring
            .lock()
            .expect("Yocto retirement registry")
            .insert(attempt);
        YoctoRetirement {
            controller: self,
            attempt,
        }
    }

    /// Refuse to recover existing executions under a different worker or environment.
    pub(crate) fn bind_identity(&self, worker: &str, pool: &str) -> Result<()> {
        const IDENTITY: &str = "controller-identity.json";
        let expected = serde_json::to_vec(&(
            worker,
            pool,
            &self.cfg.namespace,
            &self.cfg.owner,
            &self.cfg.runtime_class,
            &self.cfg.apparmor_profile,
            &self.cfg.node_selector,
            &self.cfg.image,
            self.cfg.storage_ip,
            &self.cfg.storage_hostname,
            self.cfg.input_budget,
            self.cfg.output_budget,
            self.cfg.disk_overhead,
        ))?;
        if state::read_optional(&self.root, IDENTITY)?.as_deref() == Some(expected.as_slice()) {
            return Ok(());
        }
        for entry in fs::read_dir(&self.root)? {
            ensure!(
                !entry?
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.parse::<u32>().is_ok()),
                "Kubernetes state belongs to a different controller environment; reconcile it before startup"
            );
        }
        state::atomic(&self.root, IDENTITY, &expected)
    }

    async fn verify_boundary(&self) -> Result<()> {
        let api = "/apis/admissionregistration.k8s.io/v1";
        for policy in ["job", "pod", "input", "ticket", "access"] {
            let name = format!("ubs-build-{}-{policy}", self.cfg.namespace);
            let definition = self
                .client
                .get(&format!("{api}/validatingadmissionpolicies/{name}"))
                .await
                .context("missing build admission policy")?;
            let binding = self
                .client
                .get(&format!("{api}/validatingadmissionpolicybindings/{name}"))
                .await
                .context("missing build admission binding")?;
            ensure!(
                definition["spec"]["failurePolicy"] == "Fail"
                    && definition["status"]["typeChecking"].is_object()
                    && definition["status"]["typeChecking"]["expressionWarnings"]
                        .as_array()
                        .is_none_or(Vec::is_empty)
                    && binding["spec"]["policyName"] == name
                    && binding["spec"]["validationActions"] == json!(["Deny"])
                    && binding["spec"]["matchResources"]["namespaceSelector"]["matchLabels"]["kubernetes.io/metadata.name"]
                        == self.cfg.namespace,
                "Kubernetes build admission policy is not enforced"
            );
        }
        let namespace = &self.cfg.namespace;
        let policy = self
            .client
            .get(&format!(
                "/apis/networking.k8s.io/v1/namespaces/{namespace}/networkpolicies/{namespace}"
            ))
            .await
            .context("missing workload network policy")?;
        let policy = &policy["spec"];
        let cidr = format!("{}/32", self.cfg.storage_ip);
        ensure!(
            policy["podSelector"] == json!({})
                && policy["policyTypes"] == json!(["Ingress", "Egress"])
                && (policy["ingress"].is_null() || policy["ingress"] == json!([]))
                && policy["egress"]
                    == json!([
                        {"to":[{"ipBlock":{"cidr":cidr}}],"ports":[{"port":443,"protocol":"TCP"}]}
                    ]),
            "Kubernetes workload NetworkPolicy differs from the pinned boundary"
        );
        Ok(())
    }

    pub(crate) async fn overhead(&self) -> Result<ResourceVector> {
        let Some(runtime) = &self.cfg.runtime_class else {
            return Ok(ResourceVector::default());
        };
        let class = self
            .client
            .get(&format!("/apis/node.k8s.io/v1/runtimeclasses/{runtime}"))
            .await?;
        let handler = class["handler"]
            .as_str()
            .filter(|handler| dns_label(handler))
            .context("invalid Kata RuntimeClass handler")?;
        ensure!(
            !matches!(handler, "runc" | "crun"),
            "Kata RuntimeClass {runtime:?} uses non-Kata handler {handler:?}; \
             configure a RuntimeClass backed by Kata Containers"
        );
        let fixed = &class["overhead"]["podFixed"];
        let memory_bytes = quantity(
            &fixed["memory"],
            &[("Ki", 1024), ("Mi", 1 << 20), ("Gi", 1 << 30)],
            1,
        )
        .context("unsupported Kata RuntimeClass memory overhead")?;
        ensure!(
            memory_bytes > 0,
            "Kata RuntimeClass must declare guest memory overhead"
        );
        let cpu_millis = quantity(&fixed["cpu"], &[("m", 1)], 1000)
            .context("unsupported Kata RuntimeClass CPU overhead")?;
        Ok(ResourceVector {
            cpu_millis,
            memory_bytes,
            disk_bytes: 0,
        })
    }

    pub(crate) fn slot_root(&self, slot: u32) -> PathBuf {
        self.root.join(slot.to_string())
    }

    pub(crate) fn initialize(&self, slot: u32, assign: &AssignJob) -> Result<()> {
        state::initialize(&self.slot_root(slot), assign)
    }

    pub(crate) fn persist_lease(&self, slot: u32, lease_id: u64) -> Result<()> {
        state::lease(&self.slot_root(slot), lease_id)
    }

    pub(crate) fn forget(&self, slot: u32) -> Result<()> {
        let path = self.slot_root(slot);
        ensure!(
            state::JobIdentity::load(&path)?.is_none_or(|identity| identity.removed)
                && !path.join(state::QUARANTINE).try_exists()?,
            "refusing to retire a slot whose Kubernetes cleanup is incomplete"
        );
        let retired = tempfile::Builder::new()
            .prefix(".retired-")
            .tempdir_in(&self.root)?;
        match fs::rename(path, retired.path().join("slot")) {
            Ok(()) => {
                fs::File::open(&self.root)?.sync_all()?;
                retired.close()?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    pub(crate) async fn recover(&self) -> Result<Vec<(u32, AssignJob, bool)>> {
        let mut slots = Vec::new();
        let mut active = HashMap::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(index) = name.to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            ensure!(
                name == index.to_string().as_str() && entry.file_type()?.is_dir(),
                "unexpected Kubernetes slot state entry"
            );
            let root = entry.path();
            let assign = state::load_assignment(&root)?;
            let identity = state::JobIdentity::load(&root)?;
            let current = identity.as_ref().map_or_else(
                || job_name(assign.job_id, assign.attempt),
                |identity| identity.name.clone(),
            );
            let quarantine = root.join(state::QUARANTINE);
            let quarantined = quarantine.try_exists()?;
            if assign.yocto_task.is_some()
                || quarantined
                || root.join(state::DISCARD).try_exists()?
            {
                // Yocto receipts are never recovered across an incarnation.
                // Complete cleanup before dropping any non-resumable slot.
                self.cancel_job(&root, &current).await?;
                if quarantined {
                    state::atomic(&root, state::DISCARD, b"")?;
                    fs::remove_file(quarantine)?;
                }
                self.forget(index)?;
                continue;
            }
            let progress = state::Progress::load(&root)?;
            let started = progress.started || progress.transfer_started;
            let terminal = state::terminal(&root)?;
            ensure!(
                active
                    .insert(current, (index, identity, started, terminal))
                    .is_none(),
                "duplicate durable Kubernetes execution"
            );
            slots.push((index, assign, started));
        }
        let selector = format!("{OWNER}={}", self.cfg.owner);
        for job in self
            .client
            .list(
                &self.collection("jobs"),
                &[("labelSelector", &selector)],
                None,
            )
            .await?
        {
            let name = name(&job)?;
            self.own(&job, name)?;
            let (index, identity, started, terminal) = active
                .remove(name)
                .context("owned Job has no durable assignment")?;
            ensure!(
                self.matches_workload(name, identity.as_ref(), started, terminal, Some(&job))
                    .await?,
                "owned Kubernetes Job or Pod does not match its durable identity"
            );
            // A pre-start creation intent can recover a lost POST response.
            let mut identity = identity.context("owned Job has no durable creation intent")?;
            identity.record_uid(&self.slot_root(index), &job)?;
        }
        for (name, (_, identity, started, terminal)) in active {
            ensure!(
                self.matches_workload(&name, identity.as_ref(), started, terminal, None)
                    .await?,
                "recorded Kubernetes Job is missing"
            );
        }
        slots.sort_unstable_by_key(|(slot, _, _)| *slot);
        Ok(slots)
    }

    pub(crate) async fn can_resume(
        &self,
        slot: u32,
        job_id: u64,
        attempt: u32,
        lease_id: u64,
    ) -> Result<bool> {
        let root = self.slot_root(slot);
        let assignment = match state::load_assignment(&root) {
            Ok(assignment) => assignment,
            Err(error)
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|error| error.kind() == io::ErrorKind::NotFound) =>
            {
                return Ok(false);
            }
            Err(error) => return Err(error),
        };
        if (assignment.job_id, assignment.attempt, assignment.lease_id)
            != (job_id, attempt, lease_id)
            || root.join(state::DISCARD).try_exists()?
            || root.join(state::QUARANTINE).try_exists()?
        {
            return Ok(false);
        }
        let identity = state::JobIdentity::load(&root)?;
        let current;
        let name = match &identity {
            Some(identity) => {
                ensure!(
                    dns_label(&identity.name),
                    "invalid durable Kubernetes Job name"
                );
                identity.name.as_str()
            }
            None => {
                current = job_name(job_id, attempt);
                &current
            }
        };
        let progress = state::Progress::load(&root)?;
        // The running controller may still hold a receipt while reconnecting
        // after cleanup. recover() retires these slots on process startup.
        let terminal = state::terminal(&root)?
            || (assignment.yocto_task.is_some()
                && identity.as_ref().is_some_and(|identity| identity.removed));
        let job = self.get_if_present("jobs", name).await?;
        if assignment.yocto_task.is_some()
            && !terminal
            && job.is_none()
            && let Some(identity) = identity.as_ref()
            && identity.uid.is_some()
            && identity.pod_uid.is_some()
        {
            // Foreground deletion may remove the API object before the
            // in-process executor can record confirmed dependent cleanup.
            // Resuming the lease does not release that publication gate.
            let retiring = self
                .yocto_retiring
                .lock()
                .expect("Yocto retirement registry")
                .contains(&(slot, job_id, attempt));
            if retiring {
                return Ok(true);
            }
            return Ok(state::JobIdentity::load(&root)?.is_some_and(|completed| {
                completed.removed
                    && completed.uid == identity.uid
                    && completed.pod_uid == identity.pod_uid
            }));
        }
        self.matches_workload(
            name,
            identity.as_ref(),
            progress.started || progress.transfer_started,
            terminal,
            job.as_ref(),
        )
        .await
    }

    async fn matches_workload(
        &self,
        job_name: &str,
        identity: Option<&state::JobIdentity>,
        started: bool,
        terminal: bool,
        job: Option<&Value>,
    ) -> Result<bool> {
        if started && identity.is_none_or(|id| id.uid.is_none() || id.pod_uid.is_none()) {
            return Ok(false);
        }
        if terminal {
            // A completed attempt can have a result to report after foreground deletion.
            return Ok(job.is_none() && identity.is_none_or(|id| id.removed));
        }
        let Some(job) = job else {
            return Ok(!started && identity.is_none_or(|id| !id.removed && id.uid.is_none()));
        };
        let Some(identity) = identity else {
            return Ok(false);
        };
        if self.own(job, job_name).is_err() || identity.check(job).is_err() {
            return Ok(false);
        }
        let pods = self.job_pods(job_name, uid(job)?).await?;
        match pods.as_slice() {
            [pod] => Ok(name(pod).is_ok_and(|name| self.own(pod, name).is_ok())
                && uid(pod)
                    .is_ok_and(|uid| identity.pod_uid.as_deref().is_none_or(|id| id == uid))
                && manifest::validate_pod_mode(&self.cfg, pod).is_ok()),
            [] => Ok(!started && identity.pod_uid.is_none()),
            _ => Ok(false),
        }
    }

    fn collection(&self, kind: &str) -> String {
        let api = if kind == "jobs" {
            "/apis/batch/v1"
        } else {
            "/api/v1"
        };
        format!("{api}/namespaces/{}/{kind}", self.cfg.namespace)
    }

    fn resource(&self, kind: &str, name: &str) -> String {
        format!("{}/{name}", self.collection(kind))
    }

    fn own(&self, object: &Value, expected: &str) -> Result<()> {
        ensure!(
            name(object)? == expected && is_owned(object, &self.cfg.owner),
            "Kubernetes object is not owned by this controller"
        );
        Ok(())
    }

    async fn get(&self, kind: &str, expected: &str) -> Result<Option<Value>> {
        let object = self.get_if_present(kind, expected).await?;
        if let Some(object) = &object {
            self.own(object, expected)?;
        }
        Ok(object)
    }

    async fn get_if_present(&self, kind: &str, expected: &str) -> Result<Option<Value>> {
        match self.client.get(&self.resource(kind, expected)).await {
            Ok(object) => Ok(Some(object)),
            Err(Error::Status(StatusCode::NOT_FOUND)) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    async fn create(&self, kind: &str, expected: &str, body: &Value) -> Result<Value> {
        match self
            .client
            .request(Method::POST, &self.collection(kind), &[], Some(body), None)
            .await
        {
            Ok(response) => {
                let object = ubs_kube::decode(response).await?;
                self.own(&object, expected)?;
                Ok(object)
            }
            Err(Error::Status(StatusCode::CONFLICT)) => self
                .get(kind, expected)
                .await?
                .context("Kubernetes object disappeared during creation"),
            Err(error) => Err(error.into()),
        }
    }

    /// Creates one Job, or recovers its original UID. Serialize lifecycle
    /// operations for each state root, and let creation finish before cancelling.
    pub(crate) async fn create_job(
        &self,
        root: &Path,
        spec: &JobSpec<'_>,
        render: impl FnOnce(&Kubernetes, &JobSpec<'_>) -> Result<Value>,
    ) -> Result<Value> {
        self.create_job_with_layout(root, spec, JobLayout::Uniform, render)
            .await
    }

    async fn create_job_with_layout(
        &self,
        root: &Path,
        spec: &JobSpec<'_>,
        layout: JobLayout<'_>,
        render: impl FnOnce(&Kubernetes, &JobSpec<'_>) -> Result<Value>,
    ) -> Result<Value> {
        ensure!(dns_label(spec.name), "invalid Kubernetes Job name");
        ensure!(
            spec.phases
                .iter()
                .all(|Phase { name, args }| dns_label(name) && args.is_object())
                && spec.temporary_volumes.iter().all(
                    |TemporaryVolume {
                         name,
                         size_limit_bytes,
                     }| {
                        dns_label(name) && (1..=i64::MAX as u64).contains(size_limit_bytes)
                    }
                ),
            "invalid Kubernetes Job phase or temporary volume"
        );
        let mut identity = state::JobIdentity::begin(root, spec.name)?;
        ensure!(!identity.removed, "Kubernetes Job was already removed");
        let object = match self.get("jobs", spec.name).await? {
            Some(object) => object,
            None => {
                ensure!(
                    identity.uid.is_none(),
                    "registered Kubernetes Job disappeared"
                );
                let mut body = render(&self.cfg, spec)?;
                self.validate_job_template(spec, &body, layout)?;
                body["metadata"]["annotations"][INTENT] = json!(identity.intent);
                self.create("jobs", spec.name, &body).await?
            }
        };
        identity.record_uid(root, &object)?;
        Ok(object)
    }

    fn validate_job_template(
        &self,
        spec: &JobSpec<'_>,
        body: &Value,
        layout: JobLayout<'_>,
    ) -> Result<()> {
        self.own(body, spec.name)?;
        let template = &body["spec"]["template"];
        let pod = &template["spec"];
        let containers = pod["containers"]
            .as_array()
            .context("missing Kubernetes Job phases")?;
        ensure!(
            body["metadata"]["namespace"] == self.cfg.namespace
                && body["spec"]["parallelism"] == 1
                && body["spec"]["completions"] == 1
                && body["spec"]["backoffLimit"] == 0
                && body["spec"]["podReplacementPolicy"] == "Failed"
                && body["spec"]["activeDeadlineSeconds"] == spec.deadline_seconds
                && (1..=i64::MAX as u64).contains(&spec.deadline_seconds)
                && pod["restartPolicy"] == "Never"
                && template["metadata"]["labels"][OWNER] == self.cfg.owner
                && containers.len() == 1
                && crate::config::pinned_image(spec.image)
                && spec.charged_cpu_millis > 0
                && spec.charged_cpu_millis <= spec.cpu_limit_millis
                && (1..=i64::MAX as u64).contains(&spec.memory_bytes)
                && (1..=i64::MAX as u64).contains(&spec.disk_bytes),
            "Kubernetes Job template does not match its execution limits"
        );
        manifest::validate_pod_mode(&self.cfg, template)?;
        layout.validate_images(pod, spec.image)?;
        let cpu_request = format!("{}m", spec.charged_cpu_millis);
        let cpu_limit = format!("{}m", spec.cpu_limit_millis);
        let memory = spec.memory_bytes.to_string();
        let disk = spec.disk_bytes.to_string();
        for container in pod["initContainers"]
            .as_array()
            .into_iter()
            .flatten()
            .chain(containers)
        {
            let requests = &container["resources"]["requests"];
            let limits = &container["resources"]["limits"];
            ensure!(
                requests["cpu"] == cpu_request
                    && limits["cpu"] == cpu_limit
                    && requests["memory"] == memory
                    && limits["memory"] == memory
                    && requests["ephemeral-storage"] == disk
                    && limits["ephemeral-storage"] == disk,
                "Kubernetes Job phase does not match its resource limits"
            );
        }
        let temporary_bytes = pod["volumes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|volume| !volume["emptyDir"].is_null())
            .try_fold(0_u64, |total, volume| {
                let disk = &volume["emptyDir"];
                if !disk["medium"].is_null() {
                    return None;
                }
                let limit = disk["sizeLimit"].as_str()?.parse::<u64>().ok()?;
                (1..=spec.disk_bytes).contains(&limit).then_some(())?;
                match layout {
                    JobLayout::Uniform => total.checked_add(limit),
                    // Yocto uses separate mounts with shared input and
                    // transient staging budgets. The Pod storage limit is
                    // the aggregate ceiling even when volume caps overlap.
                    JobLayout::Yocto { .. } => Some(total.max(limit)),
                }
            });
        ensure!(
            temporary_bytes.is_some_and(|bytes| bytes <= spec.disk_bytes),
            "Kubernetes Job temporary storage exceeds its disk budget"
        );
        Ok(())
    }

    /// Observe only the admitted Pod bound to this execution's durable identity.
    pub(crate) async fn observe_job(
        &self,
        root: &Path,
        job: &Value,
        phases: &[&str],
    ) -> Result<Observation> {
        let job_name = name(job)?;
        let job_uid = uid(job)?;
        self.own(job, job_name)?;
        let mut identity =
            state::JobIdentity::load(root)?.context("missing Kubernetes Job identity")?;
        ensure!(
            identity.name == job_name && identity.uid.as_deref() == Some(job_uid),
            "Kubernetes Job does not have the recorded UID"
        );
        if identity.removed {
            return Ok(Observation::Missing);
        }
        identity.check(job)?;
        let Some(current) = self.get("jobs", job_name).await? else {
            return Ok(Observation::Missing);
        };
        identity.check(&current)?;
        if monitor::deadline_exceeded(&current) {
            return Ok(Observation::DeadlineExceeded);
        }
        let mut pods = self.job_pods(job_name, job_uid).await?;
        ensure!(
            pods.len() <= 1,
            "multiple Pods for one Kubernetes execution"
        );
        let Some(pod) = pods.pop() else {
            return Ok(if identity.pod_uid.is_some() {
                Observation::Missing
            } else {
                Observation::WaitingForPod
            });
        };
        self.own(&pod, name(&pod)?)?;
        manifest::validate_pod_mode(&self.cfg, &pod)?;
        identity.record_pod_uid(root, &pod)?;
        let status = monitor::classify(&pod, phases);
        Ok(Observation::Pod(pod, status))
    }

    async fn job_pods(&self, job_name: &str, job_uid: &str) -> Result<Vec<Value>> {
        let selector = format!(
            "batch.kubernetes.io/job-name={job_name},{OWNER}={}",
            self.cfg.owner
        );
        let mut pods = self
            .client
            .list(
                &self.collection("pods"),
                &[("labelSelector", &selector)],
                None,
            )
            .await?;
        pods.retain(|pod| has_owner(pod, job_uid));
        Ok(pods)
    }

    /// Foreground deletion uses the original API UID and retains a tombstone
    /// so a completed attempt cannot create or adopt another same-name Job.
    pub(crate) async fn cancel_job(&self, root: &Path, name: &str) -> Result<()> {
        ensure!(dns_label(name), "invalid Kubernetes Job name");
        let identity = state::JobIdentity::load(root)?;
        if let Some(identity) = &identity {
            ensure!(identity.name == name, "Kubernetes Job name changed");
            if identity.removed {
                return Ok(());
            }
        }
        let object = self.get_if_present("jobs", name).await?;
        let Some(mut identity) = identity else {
            ensure!(
                object.is_none_or(|object| !is_owned(&object, &self.cfg.owner)),
                "owned Job has no durable creation intent"
            );
            return Ok(());
        };
        if let Some(object) = object {
            let actual_uid = uid(&object)?;
            if identity.uid.is_none() {
                self.own(&object, name)?;
                identity.record_uid(root, &object)?;
            }
            if identity.uid.as_deref() == Some(actual_uid) {
                self.delete_uid("jobs", name, actual_uid).await?;
            }
        }
        if let Some(uid) = &identity.uid {
            let deadline = Instant::now() + Duration::from_secs(60);
            while !self.cleanup_finished(name, uid).await? {
                ensure!(
                    Instant::now() < deadline,
                    "Kubernetes Job or dependent deletion did not complete"
                );
                time::sleep(POLL).await;
            }
        }
        identity.removed = true;
        identity.save(root)
    }

    async fn delete_uid(&self, kind: &str, name: &str, uid: &str) -> Result<()> {
        let options = json!({"propagationPolicy":"Foreground", "preconditions":{"uid":uid}});
        match self
            .client
            .request(
                Method::DELETE,
                &self.resource(kind, name),
                &[],
                Some(&options),
                None,
            )
            .await
        {
            Ok(_) | Err(Error::Status(StatusCode::NOT_FOUND | StatusCode::CONFLICT)) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    async fn cleanup_finished(&self, job: &str, job_uid: &str) -> Result<bool> {
        if let Some(object) = self.get_if_present("jobs", job).await?
            && uid(&object)? == job_uid
        {
            return Ok(false);
        }
        let selector = format!("batch.kubernetes.io/job-name={job}");
        let mut done = !self
            .client
            .list(
                &self.collection("pods"),
                &[("labelSelector", &selector)],
                Some(METADATA_LIST),
            )
            .await?
            .iter()
            .any(|pod| has_owner(pod, job_uid));
        let owner = format!("{OWNER}={}", self.cfg.owner);
        for kind in ["configmaps", "secrets"] {
            for object in self
                .client
                .list(
                    &self.collection(kind),
                    &[("labelSelector", &owner)],
                    Some(METADATA_LIST),
                )
                .await?
                .into_iter()
                .filter(|object| has_owner(object, job_uid))
            {
                let name = name(&object)?;
                self.own(&object, name)?;
                self.delete_uid(kind, name, uid(&object)?).await?;
                done = false;
            }
        }
        Ok(done)
    }
}

fn job_name(job: u64, attempt: u32) -> String {
    format!("ubsb-{job:x}-{attempt:x}")
}

fn name(object: &Value) -> Result<&str> {
    object["metadata"]["name"]
        .as_str()
        .filter(|name| dns_label(name))
        .context("invalid Kubernetes object name")
}

fn uid(object: &Value) -> Result<&str> {
    object["metadata"]["uid"]
        .as_str()
        .filter(|value| !value.is_empty())
        .context("missing Kubernetes object UID")
}

fn is_owned(object: &Value, controller: &str) -> bool {
    object["metadata"]["labels"][OWNER].as_str() == Some(controller)
}

fn has_owner(object: &Value, owner: &str) -> bool {
    object["metadata"]["ownerReferences"]
        .as_array()
        .is_some_and(|refs| {
            refs.iter().any(|reference| {
                reference["uid"].as_str() == Some(owner) && reference["kind"] == "Job"
            })
        })
}

fn quantity(value: &Value, suffixes: &[(&str, u64)], base: u64) -> Option<u64> {
    if value.is_null() {
        return Some(0);
    }
    let text = value.as_str()?;
    let (digits, scale) = suffixes
        .iter()
        .find_map(|(suffix, factor)| text.strip_suffix(suffix).map(|n| (n, *factor)))
        .unwrap_or((text, base));
    digits.parse::<u64>().ok()?.checked_mul(scale)
}
