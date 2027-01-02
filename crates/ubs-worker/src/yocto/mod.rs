//! Yocto job preparation and publication inputs, independent of obs-build.

pub(crate) mod cache;
pub(crate) mod phase_log;
mod prepare;
pub(crate) mod results;
pub(crate) mod workspace;

use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    future::Future,
    io::{self, Read as _},
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Component, Path, PathBuf},
    time::{Duration, SystemTime},
};

use anyhow::{Context, Result, ensure};
use prost::Message as _;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncBufReadExt as _, AsyncReadExt as _, BufReader},
    net::UnixListener,
    time::{self, Instant, MissedTickBehavior},
};
use ubs_builder::log_phase::Phase;
use ubs_model::types::{ExecutionProvider, MultibuildName, ProjectName};
use ubs_proto::{
    worker::v1::{
        AssignJob, CancelMode, JobOutcome, RejectReason, ResourceTelemetry, YoctoBuildOutput,
        YoctoCheckOverride, YoctoExecution, YoctoLayerSnapshot, YoctoPrepareStage,
        YoctoPrepareTask, YoctoRelease, YoctoTask,
    },
    yocto::{validate_prepare, validate_task},
};
use ubs_storage_client::{
    layer_tree::{LayerCache, LayerCacheError, LayerTree},
    worker::{
        CacheClient, CacheError, CapabilitySource, DataPlaneError, TrustedOrigins, WorkerDataPlane,
        WorkerLayerSource,
    },
};
use url::{Origin, Url};

pub(crate) use crate::provider::kvm::MEMORY_OVERHEAD as KVM_MEMORY_OVERHEAD;
use crate::{
    cgroup::SetupCleanupFailed,
    config::WorkerConfig,
    executor::{self, VmType},
    provider::{
        SourceNetwork,
        kvm::{Budget, Channels, Kvm, Mount, Run, RunResult, Stage, UnreapedProcess},
        podman::Podman,
        podman_yocto::{self, PodmanYocto},
    },
    slot::{DrainCause, Job, Progress, SstateCounts},
};
use phase_log::PhaseLog;
pub(crate) use results::MAX_REPORT_BYTES;
#[cfg(test)]
pub(crate) use tests::{host as test_host, task as test_task};

const CACHE_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const GC_PERIOD: Duration = Duration::from_secs(600);
const PROGRESS_LINE_BYTES: usize = 4096;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(50);
const INPUT_COPY_CHUNK: u64 = 4 * 1024 * 1024;
// Leave room for the host collection's start and end even if the streamed
// runner output and the appended unit logs exhaust their respective caps.
const ARTIFACT_PHASE_RESERVE: u64 = 512;
const ARTIFACT_END_RESERVE: u64 = 160;
const ARTIFACT_PHASE_MIN_LOG: u64 = 2 * ARTIFACT_PHASE_RESERVE;

fn runner_log_limit(limit: u64) -> u64 {
    if limit >= ARTIFACT_PHASE_MIN_LOG {
        limit - ARTIFACT_PHASE_RESERVE
    } else {
        limit
    }
}

fn artifact_phase<'a>(
    root: &'a Path,
    limit: u64,
    provider: &'static str,
) -> (Option<PhaseLog<'a>>, u64) {
    if limit < ARTIFACT_PHASE_MIN_LOG {
        return (None, limit);
    }
    let phase = PhaseLog::start(
        root,
        limit,
        Phase::ArtifactsCollect,
        provider,
        "Verify and stage Yocto results for upload",
    );
    (Some(phase), limit - ARTIFACT_END_RESERVE)
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    /// Dedicated local ext4/xfs directory for disposable KVM workspaces.
    pub(crate) workspace_dir: PathBuf,
    /// Trusted daemon-only cache directory, on the workspace filesystem.
    cache_dir: PathBuf,
    /// KVM only: path to the host's rootless virtiofs daemon.
    #[serde(default = "virtiofsd")]
    virtiofsd: PathBuf,
    /// Soft size limit for the shared trees and download blobs.
    #[serde(default = "cache_max")]
    cache_max_bytes: u64,
    /// Allowed source shard HTTPS origins.
    #[schemars(length(min = 1))]
    trusted_origins: Vec<String>,
    cachestore_url: String,
    cachestore_ca_file: Option<PathBuf>,
    executors: BTreeMap<Release, Image>,
    /// Deployment-owned source networks, keyed by write domain and worker slot.
    #[serde(default)]
    source_networks: BTreeMap<i64, BTreeMap<u32, SourceNetwork>>,
    /// Optional administrator-provisioned credential manifests by write domain.
    #[serde(default)]
    source_credentials: BTreeMap<i64, PathBuf>,
    /// Minimum free workspace disk space, from 1 byte to `u64::MAX` bytes.
    #[serde(default = "disk_reserve", with = "crate::config::size_text::bytes_u64")]
    #[schemars(schema_with = "crate::config::size_text::bytes_u64_schema")]
    pub(crate) disk_reserve: u64,
    #[serde(default = "free_inodes")]
    min_free_inodes: u64,
    #[serde(default = "cache_age")]
    cache_retention_seconds: u64,
    #[serde(default = "unit_log_limit")]
    unit_log_bytes: u64,
    #[serde(default = "cache_object_limit")]
    cache_object_bytes: u64,
}

fn disk_reserve() -> u64 {
    8 * 1024 * 1024 * 1024
}

fn virtiofsd() -> PathBuf {
    "/usr/libexec/virtiofsd".into()
}
fn free_inodes() -> u64 {
    100_000
}
fn cache_age() -> u64 {
    7 * 86_400
}
fn cache_max() -> u64 {
    32 * 1024 * 1024 * 1024
}
fn unit_log_limit() -> u64 {
    1024 * 1024
}
fn cache_object_limit() -> u64 {
    2 * 1024 * 1024 * 1024
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, Eq, Ord, PartialEq, PartialOrd)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Release {
    Scarthgap,
}

impl Release {
    fn name(self) -> &'static str {
        match self {
            Self::Scarthgap => "scarthgap",
        }
    }

    fn from_wire(value: i32) -> Option<Self> {
        match YoctoRelease::try_from(value).ok()? {
            YoctoRelease::Scarthgap => Some(Self::Scarthgap),
            _ => None,
        }
    }

    fn wire(self) -> YoctoRelease {
        match self {
            Self::Scarthgap => YoctoRelease::Scarthgap,
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, untagged)]
enum Image {
    Kvm { manifest: PathBuf, digest: String },
    Container { image: String },
}

impl Settings {
    pub(crate) fn validate(&self, vm: VmType) -> Result<()> {
        for path in [&self.workspace_dir, &self.cache_dir] {
            ensure!(
                path.is_absolute()
                    && path.file_name().is_some()
                    && !path
                        .components()
                        .any(|component| component == Component::ParentDir)
                    && path.to_str().is_some_and(|path| {
                        !path
                            .chars()
                            .any(|ch| ch.is_control() || matches!(ch, ',' | ':'))
                    }),
                "yocto directories must be absolute and safe as mount arguments"
            );
        }
        ensure!(
            !self.workspace_dir.starts_with(&self.cache_dir)
                && !self.cache_dir.starts_with(&self.workspace_dir),
            "yocto workspace and cache must be disjoint"
        );
        ensure!(
            !self.trusted_origins.is_empty(),
            "yocto.trusted_origins is empty"
        );
        TrustedOrigins::new(self.trusted_origins.iter().map(String::as_str))?;
        let _ = CacheClient::builder(&self.cachestore_url)?;
        ensure!(
            !self.executors.is_empty(),
            "yocto.executors requires at least one release"
        );
        match vm {
            VmType::Podman => ensure!(
                self.executors.values().all(|image| matches!(
                    image,
                    Image::Container { image } if !image.contains('@') && crate::config::image_reference(image)
                )),
                "Podman Yocto executors require local image references without a configured digest"
            ),
            VmType::Kvm => ensure!(
                self.virtiofsd.is_absolute()
                    && self.executors.values().all(|image| matches!(
                        image,
                        Image::Kvm { manifest, digest } if manifest.is_absolute()
                            && manifest.file_name().is_some() && valid_digest(digest)
                    )),
                "KVM Yocto executors require absolute release manifest and virtiofsd paths and SHA-256 OCI manifest digests"
            ),
            VmType::Kube => {
                ensure!(
                    self.executors.values().all(|image| matches!(
                        image,
                        Image::Container { image } if crate::config::pinned_image(image)
                    )),
                    "Kubernetes Yocto executors require SHA-256 pinned images"
                );
                ensure!(
                    self.source_networks.is_empty() && self.source_credentials.is_empty(),
                    "Kubernetes Yocto runs build assignments only"
                );
            }
        }
        let mut taps = HashSet::new();
        let mut podman_domains = BTreeMap::new();
        ensure!(
            self.source_credentials.iter().all(|(domain, path)| {
                self.source_networks.contains_key(domain) && path.is_absolute()
            }),
            "Yocto source credentials require a configured write domain and absolute file"
        );
        for (&domain, slots) in &self.source_networks {
            ensure!(
                domain > 0 && !slots.is_empty(),
                "invalid Yocto source-network domain"
            );
            for network in slots.values() {
                let provider = match vm {
                    VmType::Kvm => ExecutionProvider::Kvm,
                    VmType::Podman => ExecutionProvider::Podman,
                    VmType::Kube => ExecutionProvider::Kubernetes,
                };
                network.validate_for(provider)?;
                match network {
                    SourceNetwork::Kvm { tap, .. } => {
                        ensure!(taps.insert(tap), "Yocto source TAP must be exclusive");
                    }
                    SourceNetwork::Podman { network, .. } => {
                        ensure!(
                            *podman_domains.entry(network).or_insert(domain) == domain,
                            "Yocto source network cannot be reused across domains"
                        );
                    }
                }
            }
        }
        ensure!(
            self.min_free_inodes > 0
                && self.cache_retention_seconds > 0
                && self.cache_max_bytes > 0
                && self.unit_log_bytes > 0
                && self.cache_object_bytes > 0,
            "invalid Yocto workspace or cache limits"
        );
        Ok(())
    }

    pub(crate) fn validate_pod_storage(&self, hostname: &str) -> Result<()> {
        ensure!(
            std::iter::once(&self.cachestore_url)
                .chain(&self.trusted_origins)
                .all(|origin| Url::parse(origin).is_ok_and(|url| {
                    url.scheme() == "https"
                        && url.host_str() == Some(hostname)
                        && url.port_or_known_default() == Some(443)
                })),
            "Kubernetes Yocto storage must use the configured HTTPS storage hostname"
        );
        Ok(())
    }

    pub(crate) fn pod_payload(
        &self,
        job: &Job,
        task: &YoctoTask,
    ) -> Result<crate::pod::YoctoPayload> {
        let config = &job.runtime.config;
        let kube = config.kubernetes().context("missing Kubernetes settings")?;
        let grant = job.grant.as_ref().context("missing Yocto grant")?;
        let budget = grant
            .charged
            .as_ref()
            .context("missing Yocto resource limits")?;
        let context = task.execution.as_ref().context("missing Yocto execution")?;
        let (_, storage_ca) = config.pod_storage()?;
        Ok(crate::pod::YoctoPayload {
            task: task.encode_to_vec(),
            request: serde_json::to_vec(&request(Workload::Build(task), context, grant.jobs)?)?,
            trusted_origins: self.trusted_origins.clone(),
            storage_ca,
            cachestore_url: self.cachestore_url.clone(),
            cachestore_ca: self
                .cachestore_ca_file
                .as_ref()
                .map(fs::read_to_string)
                .transpose()?,
            disk_bytes: budget.disk_bytes,
            input_bytes: kube.input_bytes(),
            output_bytes: kube.output_bytes(),
            log_bytes: config.build.logsizelimit,
            unit_log_bytes: self.unit_log_bytes,
            cache_object_bytes: self.cache_object_bytes,
            job_id: job.id,
            attempt: job.attempt,
        })
    }

    pub(crate) fn clients(
        &self,
        config: &WorkerConfig,
    ) -> Result<(
        HashSet<Origin>,
        WorkerDataPlane,
        CacheClient,
        reqwest::Client,
    )> {
        let trust = TrustedOrigins::new(self.trusted_origins.iter().map(String::as_str))?;
        let plane = config.plane_with_origins(trust)?;
        let origins = self
            .trusted_origins
            .iter()
            .map(|origin| Url::parse(origin).map(|url| url.origin()))
            .collect::<Result<_, _>>()?;
        let mut cache = CacheClient::builder(&self.cachestore_url)?;
        let mut probe = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(CACHE_PROBE_TIMEOUT);
        let pem = self
            .cachestore_ca_file
            .as_ref()
            .map(fs::read)
            .transpose()
            .context("reading yocto.cachestore_ca_file")?;
        if let Some(pem) = &pem {
            cache = cache.ca_pem(pem);
            probe = probe.tls_certs_only(reqwest::Certificate::from_pem_bundle(pem)?);
        }
        Ok((origins, plane, cache.build()?, probe.build()?))
    }
}

fn valid_digest(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|digest| {
        digest.len() == 64
            && digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

pub(crate) struct Host {
    trust: HashSet<Origin>,
    plane: WorkerDataPlane,
    cache: CacheClient,
    layers: LayerCache,
    executors: BTreeMap<Release, Backend>,
    workspaces: PathBuf,
    cache_dir: PathBuf,
    disk_reserve_bytes: u64,
    min_free_inodes: u64,
    podman_build_root: Option<PathBuf>,
    supports_preparation: bool,
    _workspace_lock: File,
    _cache_lock: File,
    _gc: tokio_util::task::AbortOnDropHandle<()>,
}

enum Backend {
    Kvm(Kvm),
    Podman(PodmanYocto),
    Kubernetes { image: String, digest: String },
}

impl Backend {
    fn digest(&self) -> &str {
        match self {
            Self::Kvm(executor) => executor.digest(),
            Self::Podman(executor) => executor.digest(),
            Self::Kubernetes { digest, .. } => digest,
        }
    }
}

impl Host {
    pub(crate) async fn open(
        settings: &Settings,
        config: &WorkerConfig,
        podman: Option<&Podman>,
    ) -> Result<Self> {
        let (trust, plane, cache, probe) = settings.clients(config)?;
        let workspace_lock = private_dir(&settings.workspace_dir)?;
        let cache_lock = private_dir(&settings.cache_dir)?;
        let workspaces = settings.workspace_dir.canonicalize()?;
        let cache_dir = settings.cache_dir.canonicalize()?;
        let build_root = config.build.root_dir.canonicalize()?;
        ensure!(
            !paths_overlap(&workspaces, &build_root) && !paths_overlap(&cache_dir, &build_root),
            "yocto directories must not overlap build.root_dir"
        );
        ensure!(
            !paths_overlap(&workspaces, &cache_dir),
            "yocto workspace and cache must be disjoint"
        );
        let mut executors = BTreeMap::new();
        let podman_build_root = match config.vm_type() {
            VmType::Kvm => {
                ensure!(
                    workspace_lock.metadata()?.dev() == cache_lock.metadata()?.dev(),
                    "yocto cache and workspace must share a filesystem for download hard links"
                );
                Kvm::probe(&settings.virtiofsd).await?;
                for (&release, image) in &settings.executors {
                    let Image::Kvm { manifest, digest } = image else {
                        anyhow::bail!("missing KVM release manifest");
                    };
                    let (manifest, digest) = (manifest.clone(), digest.clone());
                    let virtiofsd = settings.virtiofsd.clone();
                    let executor = tokio::task::spawn_blocking(move || {
                        Kvm::load(&manifest, &digest, release, virtiofsd)
                    })
                    .await??;
                    executors.insert(release, Backend::Kvm(executor));
                }
                None
            }
            VmType::Podman => {
                let podman = podman.context("missing qualified Yocto Podman runtime")?;
                for (&release, image) in &settings.executors {
                    let Image::Container { image } = image else {
                        anyhow::bail!("missing Podman Yocto image");
                    };
                    match PodmanYocto::qualify(podman, image).await {
                        Ok(executor) => {
                            executors.insert(release, Backend::Podman(executor));
                        }
                        Err(error) => {
                            tracing::warn!(
                                release = release.name(),
                                error = %error,
                                "skipping unqualified Podman Yocto release"
                            );
                        }
                    }
                }
                ensure!(
                    !executors.is_empty(),
                    "no configured Podman Yocto releases qualified"
                );
                let mirrors = cache_dir.join("podman-mirrors");
                match fs::remove_dir_all(&mirrors) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(error).context("cleaning abandoned Podman Yocto input staging");
                    }
                }
                fs::DirBuilder::new().mode(0o700).create(&mirrors)?;
                Some(build_root)
            }
            VmType::Kube => {
                for (&release, image) in &settings.executors {
                    let Image::Container { image } = image else {
                        anyhow::bail!("missing Kubernetes Yocto image");
                    };
                    let (_, digest) = image
                        .split_once('@')
                        .context("missing Yocto image digest")?;
                    executors.insert(
                        release,
                        Backend::Kubernetes {
                            image: image.clone(),
                            digest: digest.to_owned(),
                        },
                    );
                }
                None
            }
        };
        let response = probe
            .get(&settings.cachestore_url)
            .send()
            .await
            .map_err(|error| error.without_url())
            .context("connecting to the configured Yocto cachestore")?;
        ensure!(
            !response.status().is_server_error(),
            "Yocto cachestore is unavailable"
        );
        let layers = LayerCache::open(cache_dir.join("layers")).await?;
        let collector = layers.clone();
        let age = Duration::from_secs(settings.cache_retention_seconds);
        let limit = settings.cache_max_bytes;
        let gc_dir = cache_dir.clone();
        let gc = tokio::spawn(async move {
            let mut ticks = time::interval(GC_PERIOD);
            ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
            loop {
                ticks.tick().await;
                if collect_cache(&collector, &gc_dir, age, limit)
                    .await
                    .is_err()
                {
                    tracing::warn!("Yocto layer cache garbage collection failed");
                }
            }
        });
        Ok(Self {
            trust,
            plane,
            cache,
            layers,
            executors,
            workspaces,
            cache_dir,
            disk_reserve_bytes: settings.disk_reserve,
            min_free_inodes: settings.min_free_inodes,
            podman_build_root,
            supports_preparation: !settings.source_networks.is_empty(),
            _workspace_lock: workspace_lock,
            _cache_lock: cache_lock,
            _gc: tokio_util::task::AbortOnDropHandle::new(gc),
        })
    }

    pub(crate) fn cleanup_workspaces(&self) -> Result<()> {
        if self
            .executors
            .values()
            .any(|backend| matches!(backend, Backend::Kubernetes { .. }))
        {
            // The Kubernetes controller owns and reaps all attempt workspaces.
            return Ok(());
        }
        if self.podman_build_root.is_none() {
            for entry in fs::read_dir(&self.workspaces)? {
                let entry = entry?;
                let name = entry.file_name();
                if let Some(slot) = name.to_str().and_then(|s| s.parse::<u32>().ok())
                    && name == slot.to_string().as_str()
                {
                    workspace::cleanup(&entry.path())?;
                }
            }
        }
        ensure!(
            self.workspace_available(0)?,
            "yocto workspace has insufficient disk space or inodes"
        );
        Ok(())
    }

    fn workspace_available(&self, charged_disk: u64) -> Result<bool> {
        if let Some(root) = &self.podman_build_root {
            let Some(required) = charged_disk.checked_add(self.disk_reserve_bytes) else {
                return Ok(false);
            };
            workspace::reserve_available(root, required, self.min_free_inodes)
        } else {
            workspace::check(
                &self.workspaces,
                charged_disk,
                self.disk_reserve_bytes,
                self.min_free_inodes,
            )
        }
    }

    pub(crate) fn admit(
        &self,
        assignment: &AssignJob,
        charged_disk: u64,
    ) -> Result<(), RejectReason> {
        let invalid = RejectReason::InvalidGrant;
        let task = match (&assignment.yocto_task, &assignment.yocto_prepare) {
            (Some(build), None) => Workload::Build(build),
            (None, Some(prepare)) => Workload::Prepare(prepare),
            _ => return Err(invalid),
        };
        if !assignment.buildinfo.is_empty() {
            return Err(invalid);
        }
        let execution = task.context().ok_or(invalid)?;
        let grant = assignment.grant.as_ref().ok_or(invalid)?;
        match self.executor(execution).ok_or(invalid)? {
            Backend::Kvm(_) => {
                Budget::from_grant(grant).map_err(|_| invalid)?;
            }
            Backend::Podman(_) => {
                // Resources validated the class and adds no extra disk charge
                // to a Podman grant.
                PodmanYocto::budget(grant, charged_disk).map_err(|_| invalid)?;
            }
            Backend::Kubernetes { .. } => {
                return if matches!(task, Workload::Build(_)) {
                    Ok(())
                } else {
                    Err(invalid)
                };
            }
        }
        match self.workspace_available(charged_disk) {
            Ok(true) => Ok(()),
            Ok(false) | Err(_) => Err(RejectReason::InsufficientResources),
        }
    }

    pub(crate) fn validate(&self, task: &YoctoTask) -> Result<()> {
        let context = validate_context(task, &self.trust)?;
        ensure!(self.executor(context).is_some(), "missing Yocto executor");
        Ok(())
    }

    pub(crate) fn kubernetes_image(&self, task: &YoctoTask) -> Option<&str> {
        match self.executor(task.execution.as_ref()?)? {
            Backend::Kubernetes { image, .. } => Some(image),
            _ => None,
        }
    }

    pub(crate) fn supports_preparation(&self) -> bool {
        self.supports_preparation
    }

    pub(crate) fn validate_preparation(&self, task: &YoctoPrepareTask) -> Result<()> {
        validate_prepare(task)?;
        let execution = task.execution.as_ref().context("missing Yocto execution")?;
        let bitbake = execution
            .bitbake
            .as_ref()
            .context("missing BitBake snapshot")?;
        trusted_url(&bitbake.storage_url, &self.trust)?;
        for layer in &task.layers {
            trusted_url(&layer.storage_url, &self.trust)?;
        }
        ensure!(
            self.supports_preparation && self.executor(execution).is_some(),
            "unqualified Yocto preparation executor"
        );
        Ok(())
    }

    pub(crate) fn verified_executors(&self) -> impl Iterator<Item = (YoctoRelease, &str)> + '_ {
        self.executors
            .iter()
            .map(|(&release, executor)| (release.wire(), executor.digest()))
    }

    fn executor(&self, context: &YoctoExecution) -> Option<&Backend> {
        let executor = self.executors.get(&Release::from_wire(context.release)?)?;
        (executor.digest() == context.executor_image).then_some(executor)
    }

    async fn tree(
        &self,
        url: &str,
        project: &str,
        snapshot: i64,
        cap: &impl CapabilitySource,
    ) -> Result<LayerTree, PreparationFailure> {
        let url = trusted_url(url, &self.trust).map_err(|_| PreparationFailure::Input)?;
        let project = ProjectName::try_from(project).map_err(|_| PreparationFailure::Input)?;
        let manifest = self
            .plane
            .layer_manifest(&url, &project, snapshot, cap)
            .await
            .map_err(|_| PreparationFailure::Input)?;
        let source = WorkerLayerSource::new(&self.plane, &url, &project, snapshot, cap, &manifest);
        self.layers
            .assemble(manifest, &source)
            .await
            .map_err(|error| match error {
                LayerCacheError::Io(_)
                | LayerCacheError::CrossDevice
                | LayerCacheError::LinkLimit => PreparationFailure::Host(error.into()),
                _ => PreparationFailure::Input,
            })
    }
}

async fn collect_cache(cache: &LayerCache, root: &Path, age: Duration, limit: u64) -> Result<()> {
    let root = root.to_owned();
    let cutoff = tokio::task::spawn_blocking(move || -> Result<_> {
        let overflow = workspace::usage(&root)? > limit;
        let now = SystemTime::now();
        let cutoff = if overflow {
            now
        } else {
            now.checked_sub(age).unwrap_or(SystemTime::UNIX_EPOCH)
        };
        let blobs = root.join("download-blobs");
        if blobs.try_exists()? {
            for entry in fs::read_dir(blobs)? {
                let entry = entry?;
                let metadata = entry.path().symlink_metadata()?;
                if metadata.is_file()
                    && metadata.nlink() == 1
                    && metadata.modified()? < cutoff
                    && entry.file_name().as_encoded_bytes().len() == 64
                {
                    fs::remove_file(entry.path())?;
                }
            }
        }
        Ok(cutoff)
    })
    .await??;
    cache.gc(cutoff).await?;
    Ok(())
}

fn paths_overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

fn private_dir(path: &Path) -> Result<File> {
    if !path.try_exists()? {
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(path)?;
    }
    let metadata = path.symlink_metadata()?;
    ensure!(
        metadata.is_dir()
            && metadata.permissions().mode() & 0o077 == 0
            && metadata.uid() == rustix::process::geteuid().as_raw(),
        "Yocto storage requires a worker-owned private directory"
    );
    let file = File::open(path)?;
    file.try_lock()?;
    Ok(file)
}

fn trusted_url(raw: &str, trust: &HashSet<Origin>) -> Result<Url> {
    // validate_task checks the base URL's lexical constraints; the same
    // allowlist also gates the Client immediately before sending credentials.
    let url = Url::parse(raw).map_err(|_| anyhow::anyhow!("invalid Yocto storage origin"))?;
    ensure!(
        trust.contains(&url.origin()),
        "untrusted Yocto storage origin"
    );
    Ok(url)
}

fn validate_context<'a>(
    task: &'a YoctoTask,
    trust: &HashSet<Origin>,
) -> Result<&'a YoctoExecution> {
    validate_task(task)?;
    for unit in &task.units {
        MultibuildName::try_from(unit.as_str())?;
    }
    let execution = task.execution.as_ref().context("missing Yocto execution")?;
    let bitbake = execution
        .bitbake
        .as_ref()
        .context("missing BitBake snapshot")?;
    trusted_url(&bitbake.storage_url, trust)?;
    for layer in &task.layers {
        trusted_url(&layer.storage_url, trust)?;
    }
    Ok(execution)
}

#[derive(Serialize)]
struct Request<'a> {
    schema_version: u32,
    bitbake_commit: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    core_project: Option<&'a str>,
    machine: &'a str,
    distro: &'a str,
    targets: &'a [String],
    local_conf: &'a str,
    revisions: &'a BTreeMap<String, String>,
    layers: Vec<Layer<'a>>,
    #[serde(skip_serializing_if = "<[String]>::is_empty")]
    units: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    check_policy: Option<CheckPolicy<'a>>,
    jobs: u32,
}

#[derive(Serialize)]
struct CheckPolicy<'a> {
    project_enabled: bool,
    #[serde(serialize_with = "serialize_overrides")]
    overrides: &'a [YoctoCheckOverride],
}

fn serialize_overrides<S: serde::Serializer>(
    overrides: &[YoctoCheckOverride],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    struct Override<'a> {
        layer: &'a str,
        recipe_path: &'a str,
        enabled: bool,
    }

    serializer.collect_seq(overrides.iter().map(|entry| Override {
        layer: &entry.layer,
        recipe_path: &entry.recipe_path,
        enabled: entry.enabled,
    }))
}

#[derive(Serialize)]
struct Layer<'a> {
    project: &'a str,
    mount: &'a str,
    subdir: &'a str,
    commit: &'a str,
}

#[derive(Clone, Copy)]
pub(crate) enum Workload<'a> {
    Build(&'a YoctoTask),
    Prepare(&'a YoctoPrepareTask),
}

impl<'a> Workload<'a> {
    fn context(self) -> Option<&'a YoctoExecution> {
        match self {
            Self::Build(task) => task.execution.as_ref(),
            Self::Prepare(task) => task.execution.as_ref(),
        }
    }

    fn layers(self) -> &'a [YoctoLayerSnapshot] {
        match self {
            Self::Build(task) => &task.layers,
            Self::Prepare(task) => &task.layers,
        }
    }

    fn units(self) -> &'a [String] {
        match self {
            Self::Build(task) => &task.units,
            Self::Prepare(_) => &[],
        }
    }

    fn stage(self) -> Result<Stage> {
        match self {
            Self::Build(_) => Ok(Stage::Build),
            Self::Prepare(task) => match YoctoPrepareStage::try_from(task.stage)? {
                YoctoPrepareStage::Resolve => Ok(Stage::Resolve),
                YoctoPrepareStage::Plan => Ok(Stage::Plan),
                YoctoPrepareStage::Fetch => Ok(Stage::Fetch),
                YoctoPrepareStage::Unspecified => anyhow::bail!("missing Yocto prepare stage"),
            },
        }
    }
}

fn request<'a>(task: Workload<'a>, context: &'a YoctoExecution, jobs: u32) -> Result<Request<'a>> {
    let bitbake = context
        .bitbake
        .as_ref()
        .context("missing BitBake snapshot")?;
    tracing::debug!(jobs, "applying granted Yocto parallelism");
    let (schema_version, check_policy) = match task {
        Workload::Build(task) => {
            let policy = task
                .check_policy
                .as_ref()
                .context("missing Yocto check policy")?;
            let project_enabled = policy
                .project_enabled
                .context("missing Yocto project check default")?;
            (
                1,
                Some(CheckPolicy {
                    project_enabled,
                    overrides: &policy.overrides,
                }),
            )
        }
        Workload::Prepare(task) => (task.schema_version, None),
    };
    Ok(Request {
        schema_version,
        bitbake_commit: &bitbake.commit,
        core_project: context.core_project.as_deref(),
        machine: &context.machine,
        distro: &context.distro,
        targets: &context.targets,
        local_conf: &context.local_conf,
        revisions: &context.revisions,
        layers: task
            .layers()
            .iter()
            .map(|layer| Layer {
                project: &layer.project,
                mount: &layer.mount,
                subdir: if layer.subdir.is_empty() {
                    "."
                } else {
                    &layer.subdir
                },
                commit: &layer.commit,
            })
            .collect(),
        units: task.units(),
        check_policy,
        jobs,
    })
}

#[cfg(test)]
fn encode_request(task: &YoctoTask, context: &YoctoExecution, jobs: u32) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(&request(
        Workload::Build(task),
        context,
        jobs,
    )?)?)
}

pub(crate) struct Completion {
    pub(crate) outcome: JobOutcome,
    pub(crate) output: Option<YoctoBuildOutput>,
    pub(crate) files: BTreeMap<String, PathBuf>,
    pub(crate) telemetry: Option<ResourceTelemetry>,
    pub(crate) drain: Option<DrainCause>,
    pub(crate) quarantined: bool,
}

impl Completion {
    fn failure(outcome: JobOutcome) -> Self {
        Self {
            outcome,
            output: None,
            files: BTreeMap::new(),
            telemetry: None,
            drain: None,
            quarantined: false,
        }
    }

    fn quarantined(cause: DrainCause, telemetry: Option<ResourceTelemetry>) -> Self {
        Self {
            drain: Some(cause),
            telemetry,
            quarantined: true,
            ..Self::failure(JobOutcome::Badhost)
        }
    }

    fn podman_disk_exhausted(mut self, error: anyhow::Error) -> Self {
        self.outcome = JobOutcome::Badhost;
        self.drain = Some(DrainCause::with_error("yocto_host_reserve", error));
        self
    }
}

fn backend_completion(finish: &mut RunResult, cleanup: Result<()>) -> Completion {
    let telemetry = Some(std::mem::take(&mut finish.telemetry));
    match cleanup {
        Ok(()) => Completion {
            telemetry,
            drain: finish.drain.take(),
            ..Completion::failure(finish.outcome)
        },
        Err(error) => {
            Completion::quarantined(DrainCause::with_error("cgroup_cleanup", error), telemetry)
        }
    }
}

pub(crate) async fn execute(
    job: &Job,
    task: Workload<'_>,
    progress: Option<Progress>,
) -> Completion {
    match execute_job(job, task, progress).await {
        Ok(result) => result,
        Err(failure) => {
            let _ = executor::note(&job.root, failure.message).await;
            Completion {
                drain: Some(failure.cause),
                ..Completion::failure(JobOutcome::Badhost)
            }
        }
    }
}

struct ExecuteFailure {
    message: &'static str,
    cause: DrainCause,
}

impl ExecuteFailure {
    fn with_error(
        reason: &'static str,
        message: &'static str,
        error: impl Into<anyhow::Error>,
    ) -> Self {
        Self {
            message,
            cause: DrainCause::with_error(reason, error),
        }
    }
}

impl From<&'static str> for ExecuteFailure {
    fn from(message: &'static str) -> Self {
        Self {
            message,
            cause: DrainCause::with_error("yocto_setup", anyhow::anyhow!(message)),
        }
    }
}

async fn execute_job(
    job: &Job,
    task: Workload<'_>,
    progress: Option<Progress>,
) -> Result<Completion, ExecuteFailure> {
    let runtime = &job.runtime;
    let host = runtime
        .yocto
        .as_ref()
        .ok_or("missing Yocto host configuration")?;
    let config = &runtime.config;
    let settings = config.yocto().ok_or("missing Yocto settings")?;
    let context = task.context().ok_or("missing Yocto execution")?;
    let stage = task
        .stage()
        .map_err(|error| ExecuteFailure::with_error("yocto_setup", "invalid Yocto stage", error))?;
    let network = match source_network(stage, context, job.slot, &settings.source_networks) {
        Ok(network) => network,
        Err(_) => {
            let _ = executor::note(
                &job.root,
                "Yocto source network unavailable for this domain and slot",
            )
            .await;
            return Ok(Completion::failure(JobOutcome::Failed));
        }
    };
    let source_credentials = network.and_then(|_| {
        context
            .domain_chain
            .first()
            .and_then(|domain| settings.source_credentials.get(domain))
            .map(PathBuf::as_path)
    });
    let backend = host.executor(context).ok_or("missing Yocto executor")?;
    if let Some(network) = network {
        let checked = match backend {
            Backend::Kvm(backend) => backend.check_source_network(network),
            Backend::Podman(_) => {
                let podman = runtime
                    .podman
                    .as_ref()
                    .ok_or("missing Podman runtime")?
                    .clone();
                let network = network.clone();
                tokio::task::spawn_blocking(move || podman.check_source_network(&network))
                    .await
                    .map_err(|error| {
                        ExecuteFailure::with_error(
                            "yocto_setup",
                            "could not validate Yocto source network",
                            error,
                        )
                    })?
            }
            Backend::Kubernetes { .. } => {
                Err(anyhow::anyhow!("Kubernetes Yocto has no source network"))
            }
        };
        if checked.is_err() {
            let _ = executor::note(&job.root, "Yocto source network is not usable").await;
            return Ok(Completion::failure(JobOutcome::Failed));
        }
    }
    let backend = match backend {
        Backend::Podman(backend) => {
            return execute_podman(
                host,
                backend,
                job,
                task,
                network,
                source_credentials,
                progress,
            )
            .await;
        }
        Backend::Kvm(backend) => backend,
        Backend::Kubernetes { .. } => {
            return Err("Kubernetes Yocto requires the Job controller".into());
        }
    };
    let groups = runtime.cgroups.as_ref().ok_or(ExecuteFailure {
        message: "missing Yocto cgroup delegation",
        cause: DrainCause::new("cgroup_setup"),
    })?;
    let grant = job.grant.as_ref().ok_or("missing Yocto resource grant")?;
    let charged = grant
        .charged
        .as_ref()
        .ok_or("missing Yocto resource limits")?;
    let input_phase = PhaseLog::start(
        &job.root,
        config.build.logsizelimit,
        Phase::InputsFetch,
        "kvm",
        "Fetch and stage pinned Yocto inputs",
    );
    let directory = host.workspaces.join(job.slot.to_string());
    workspace::create(&directory).map_err(|error| {
        ExecuteFailure::with_error("yocto_workspace", "could not create Yocto workspace", error)
    })?;
    let work = directory.join("work");
    let result = async {
        let mut stop = job.cancel.clone();
        let prepared = tokio::select! {
            biased;
            _ = stop.wait_for(|mode| *mode != CancelMode::Unspecified) => {
                return Ok(Completion::failure(JobOutcome::Failed));
            }
            result = Prepared::new(host, job, task, context, &directory, &work, charged.disk_bytes) => result,
        };
        let mut prepared = match prepared {
            Ok(prepared) => prepared,
            Err(failure) => {
                let (completion, reason) = failure.settlement();
                let _ = executor::note(&job.root, reason).await;
                return Ok(completion);
            }
        };
        if let Some(source) = source_credentials {
            let auth = directory.join("source-auth");
            if let Err(error) = prepare::credentials(source, &auth) {
                tracing::debug!(%error, "could not prepare Yocto source credentials");
                let _ = executor::note(&job.root, "Yocto source credentials unavailable").await;
                return Ok(Completion::failure(JobOutcome::Failed));
            }
            prepared.mounts.push(Mount {
                source: auth,
                destination: "/ubs/source-auth".into(),
                readonly: true,
            });
        }
        let sockets = directory.join("sockets");
        let spool = directory.join("spool");
        let progress = progress.and_then(|progress| match cache::bind(&sockets, "progress") {
            Ok(listener) => Some((listener, progress)),
            Err(error) => {
                tracing::debug!(%error, "could not open Yocto progress relay");
                None
            }
        });
        let progress = async {
            if let Some((listener, progress)) = progress {
                report_progress(listener, task.units(), progress).await;
            }
            std::future::pending::<()>().await;
        };
        let channels = Channels::bind().map_err(|error| {
            ExecuteFailure::with_error("yocto_setup", "could not open Yocto guest channels", error)
        })?;
        let previous = directory.join("previous");
        let request = prepare::encode(host, job, task, context, grant.jobs, prepare::InputSpace {
            work: &work, previous: &previous, mirror: &directory.join("sstate-mirror"),
            available: charged.disk_bytes.saturating_sub(workspace::usage(&directory)
              .map_err(|error| ExecuteFailure::with_error("yocto_workspace", "could not measure Yocto inputs", error))?),
        }).await
            .map_err(|error| {
                ExecuteFailure::with_error("yocto_setup", "could not encode Yocto request", error)
            })?;
        if previous.is_dir() {
            prepared.mounts.push(Mount { source: previous, destination: "/ubs/previous".into(), readonly: true });
        }
        input_phase.finish(true);
        let memory_limit = charged.memory_bytes
            .checked_add(KVM_MEMORY_OVERHEAD)
            .ok_or("Yocto memory grant exceeds accounting")?;
        let group = match groups.create(job.slot, Some(grant.cpu_limit_millis), Some(memory_limit)) {
            Ok(group) => group,
            Err(error) if error.is::<SetupCleanupFailed>() => {
                let _ = executor::note(&job.root, "Yocto cgroup setup cleanup failed; draining").await;
                return Ok(Completion::quarantined(
                    DrainCause::with_error("cgroup_cleanup", error),
                    None,
                ));
            }
            Err(error) => return Err(ExecuteFailure::with_error(
                "cgroup_setup", "could not set up Yocto job cgroup", error,
            )),
        };
        let run = backend.run(Run {
            stage,
            network,
            root: &job.root,
            workspace: &directory,
            mounts: &prepared.mounts,
            request: &request,
            grant,
            group: &group,
            build_timeout: config.build.timeout,
            kill_grace: config.build.kill_grace,
            reserve_bytes: settings.disk_reserve,
            reserve_inodes: settings.min_free_inodes,
            log_limit: runner_log_limit(config.build.logsizelimit),
        }, &channels, job.cancel.clone());
        tokio::pin!(run);
        let finished = tokio::select! {
            biased;
            result = &mut run => result,
            () = progress => unreachable!("progress relay stays idle when unavailable"),
        };
        let cleanup = group.cleanup(config.build.kill_grace).await;
        if cleanup.is_err() {
            let _ = executor::note(&job.root, "Yocto cgroup cleanup failed; draining").await;
        }
        let mut finish = match finished {
            Ok(finish) => finish,
            Err(error) => {
                let (cause, quarantined) = if let Err(cleanup) = cleanup {
                    (DrainCause::with_error("cgroup_cleanup", cleanup.context(error)), true)
                } else if error.is::<UnreapedProcess>() {
                    (DrainCause::with_error("unreaped_process", error), true)
                } else {
                    (DrainCause::with_error("yocto_execution", error), false)
                };
                if quarantined {
                    let _ = executor::note(&job.root, "Yocto execution teardown failed; draining").await;
                    return Ok(Completion::quarantined(cause, None));
                }
                return Err(ExecuteFailure {
                    message: "Yocto execution or teardown failed",
                    cause,
                });
            }
        };
        let mut completion = backend_completion(&mut finish, cleanup);
        if completion.drain.is_some() || finish.cancelled {
            return Ok(completion);
        }
        let Workload::Build(task) = task else {
            let phase = if completion.outcome == JobOutcome::Succeeded {
                artifact_phase(&job.root, config.build.logsizelimit, "kvm").0
            } else {
                None
            };
            return Ok(prepare::collect(
                job,
                stage,
                &work,
                finish.stdout,
                completion,
                charged.disk_bytes,
                phase,
            )
            .await);
        };
        if !finish.stdout.is_empty() {
            let (phase, log_limit) = artifact_phase(&job.root, config.build.logsizelimit, "kvm");
            let report = results::collect(
                task,
                &work,
                &job.root,
                &finish.stdout,
                settings.unit_log_bytes,
                log_limit,
                charged.disk_bytes,
            )
            .await;
            if let Some(phase) = phase {
                phase.finish(report.is_ok());
            }
            match report {
                Ok(report) => {
                    if !finish_cache(host, job, task, &work, &spool, settings.cache_object_bytes).await {
                        return Ok(Completion::failure(JobOutcome::Failed));
                    }
                    completion.outcome = report.outcome;
                    completion.files = report.files;
                    completion.output = Some(report.output);
                    return Ok(completion);
                }
                Err(_) => {
                    completion.outcome = JobOutcome::Failed;
                    let _ = executor::note(&job.root, "invalid Yocto result report").await;
                }
            }
        } else {
            completion.outcome = JobOutcome::Failed;
        }
        let _ = results::logs(task, &work, &job.root, settings.unit_log_bytes, config.build.logsizelimit).await;
        Ok(completion)
    }.await;
    // Never clean a workspace that may still back a live VM or virtiofs daemon.
    if result
        .as_ref()
        .is_ok_and(|completion| completion.quarantined)
    {
        return result;
    }
    if let Err(error) = workspace::cleanup(&directory) {
        let _ = executor::note(&job.root, "Yocto workspace cleanup failed; draining").await;
        let telemetry = result.ok().and_then(|completion| completion.telemetry);
        return Ok(Completion::quarantined(
            DrainCause::with_error("yocto_workspace_cleanup", error),
            telemetry,
        ));
    }
    result
}

fn source_network<'a>(
    stage: Stage,
    context: &YoctoExecution,
    slot: u32,
    networks: &'a BTreeMap<i64, BTreeMap<u32, SourceNetwork>>,
) -> Result<Option<&'a SourceNetwork>> {
    if !stage.needs_source_network() {
        return Ok(None);
    }
    let network = context
        .domain_chain
        .first()
        .and_then(|domain| networks.get(domain))
        .and_then(|slots| slots.get(&slot))
        .context("source network unavailable");
    network.map(Some)
}

async fn execute_podman(
    host: &Host,
    backend: &PodmanYocto,
    job: &Job,
    task: Workload<'_>,
    network: Option<&SourceNetwork>,
    source_credentials: Option<&Path>,
    progress: Option<Progress>,
) -> Result<Completion, ExecuteFailure> {
    let runtime = &job.runtime;
    let config = &runtime.config;
    let settings = config.yocto().ok_or("missing Yocto settings")?;
    let context = task.context().ok_or("missing Yocto execution")?;
    let stage = task
        .stage()
        .map_err(|error| ExecuteFailure::with_error("yocto_setup", "invalid Yocto stage", error))?;
    let podman = runtime.podman.as_ref().ok_or("missing Podman runtime")?;
    let expected_disk = runtime
        .resources
        .podman_slot_disk()
        .ok_or("missing Podman disk class")?;
    let budget = PodmanYocto::budget(
        job.grant.as_ref().ok_or("missing Podman Yocto grant")?,
        expected_disk,
    )
    .map_err(|error| {
        ExecuteFailure::with_error("yocto_grant", "invalid Podman Yocto grant", error)
    })?;
    if podman_yocto::cancellation(&job.cancel).is_some() {
        return Ok(Completion::failure(JobOutcome::Failed));
    }
    // The final Podman log cap depends on the measured size of staged inputs.
    let input_phase = PhaseLog::deferred(
        &job.root,
        config.build.logsizelimit,
        Phase::InputsFetch,
        "podman",
        "Fetch and stage pinned Yocto inputs",
    );
    let workspace_error = |error| {
        ExecuteFailure::with_error(
            "yocto_workspace",
            "could not create Podman Yocto workspace",
            error,
        )
    };
    let slot = podman.slot_root(job.slot).map_err(workspace_error)?;
    let paths = podman_yocto::Paths::create(slot).map_err(workspace_error)?;
    if let Some(source) = source_credentials
        && let Err(error) = prepare::credentials(source, &paths.source_auth)
    {
        tracing::debug!(%error, "could not prepare Yocto source credentials");
        let _ = executor::note(&job.root, "Yocto source credentials unavailable").await;
        return Ok(Completion::failure(JobOutcome::Failed));
    }
    // Leave headroom for publication even when staging needs its full limit.
    let available = budget
        .disk_bytes
        .saturating_sub(results::MAX_LOG_INDEX_BYTES);
    let (layers, staged_bytes) =
        match prepare_podman(host, job, task, context, &paths, available / 2).await {
            Ok(prepared) => prepared,
            Err(PreparationFailure::Host(error)) if podman_yocto::space_exhausted(&error) => {
                return Ok(Completion::failure(JobOutcome::Badhost).podman_disk_exhausted(error));
            }
            Err(failure) => {
                let (completion, reason) = failure.settlement();
                let _ = executor::note(&job.root, reason).await;
                return Ok(completion);
            }
        };
    if podman_yocto::cancellation(&job.cancel).is_some() {
        return Ok(Completion::failure(JobOutcome::Failed));
    }
    let measure_inputs = || {
        workspace::usage(slot).map_err(|error| {
            ExecuteFailure::with_error(
                "yocto_workspace",
                "could not measure Podman Yocto inputs",
                error,
            )
        })
    };
    let input_bytes = staged_bytes.max(measure_inputs()?);
    let progress = progress.and_then(|progress| {
        match cache::bind(&paths.sockets, "progress").and_then(|listener| {
            fs::set_permissions(
                paths.sockets.join("progress"),
                fs::Permissions::from_mode(0o600),
            )?;
            Ok(listener)
        }) {
            Ok(listener) => Some((listener, progress)),
            Err(error) => {
                tracing::debug!(%error, "could not open Yocto progress relay");
                None
            }
        }
    });
    let progress = async {
        if let Some((listener, progress)) = progress {
            report_progress(listener, task.units(), progress).await;
        }
        std::future::pending::<()>().await;
    };
    let request = prepare::encode(
        host,
        job,
        task,
        context,
        budget.jobs,
        prepare::InputSpace {
            work: &paths.work,
            previous: &paths.previous,
            mirror: &paths.sstate_mirror,
            available: (available / 2).saturating_sub(input_bytes),
        },
    )
    .await
    .map_err(|error| {
        ExecuteFailure::with_error("yocto_setup", "could not encode Yocto request", error)
    })?;
    let input_bytes = input_bytes.max(measure_inputs()?);
    let limits = PodmanDiskLimits::new(
        available.saturating_sub(input_bytes),
        settings.cache_object_bytes,
        config.build.logsizelimit,
    );
    let runner_log_limit = runner_log_limit(limits.log_bytes);
    input_phase.finish_bounded(true, runner_log_limit);
    let finish = {
        let run = backend.run(podman_yocto::Run {
            stage,
            network,
            podman: podman.clone(),
            slot: job.slot,
            root: &job.root,
            paths: &paths,
            layers: &layers,
            request: &request,
            budget,
            stop: job.cancel.clone(),
            build_timeout: config.build.timeout,
            log_limit: runner_log_limit,
            reserve: podman_yocto::Reserve {
                root: slot,
                bytes: settings.disk_reserve,
                inodes: settings.min_free_inodes,
            },
        });
        tokio::pin!(run, progress);
        tokio::select! {
            biased;
            result = &mut run => result,
            () = &mut progress => unreachable!("progress relay stays idle when unavailable"),
        }
    };
    let mut finish = match finish {
        Ok(finish) => finish,
        Err(error) if error.is::<ubs_builder::driver::ReapError>() => {
            let _ = executor::note(
                &job.root,
                "Podman Yocto sandbox could not be reaped; draining",
            )
            .await;
            return Ok(Completion::quarantined(
                DrainCause::with_error("unreaped_process", error),
                None,
            ));
        }
        Err(error) => {
            return Err(ExecuteFailure::with_error(
                "yocto_execution",
                "Podman Yocto execution failed",
                error,
            ));
        }
    };
    let mut completion = backend_completion(&mut finish, Ok(()));
    if completion.drain.is_some() || finish.cancelled {
        return Ok(completion);
    }
    let Workload::Build(task) = task else {
        let phase = if completion.outcome == JobOutcome::Succeeded {
            artifact_phase(&job.root, limits.log_bytes, "podman").0
        } else {
            None
        };
        return Ok(prepare::collect(
            job,
            stage,
            &paths.work,
            finish.stdout,
            completion,
            limits.artifact_bytes,
            phase,
        )
        .await);
    };
    if !finish.stdout.is_empty() {
        let (phase, log_limit) = artifact_phase(&job.root, limits.log_bytes, "podman");
        let report = results::collect(
            task,
            &paths.work,
            &job.root,
            &finish.stdout,
            settings.unit_log_bytes,
            log_limit,
            limits.artifact_bytes,
        )
        .await;
        if let Some(phase) = phase {
            phase.finish(report.is_ok());
        }
        if podman_yocto::cancellation(&job.cancel).is_some() {
            completion.outcome = JobOutcome::Failed;
            return Ok(completion);
        }
        match report {
            Ok(report) => {
                let spool = paths.sstate_mirror.with_file_name("cache-upload");
                if !finish_cache(host, job, task, &paths.work, &spool, limits.object_bytes).await {
                    return Ok(Completion::failure(JobOutcome::Failed));
                }
                completion.outcome = report.outcome;
                completion.files = report.files;
                completion.output = Some(report.output);
                return Ok(completion);
            }
            Err(error) if podman_yocto::space_exhausted(&error) => {
                return Ok(completion.podman_disk_exhausted(error));
            }
            Err(_) => {}
        }
        let _ = executor::note(&job.root, "invalid Yocto result report").await;
    }
    completion.outcome = JobOutcome::Failed;
    let logs = results::logs(
        task,
        &paths.work,
        &job.root,
        settings.unit_log_bytes,
        limits.log_bytes,
    )
    .await;
    if let Err(error) = logs
        && podman_yocto::space_exhausted(&error)
    {
        completion = completion.podman_disk_exhausted(error);
    }
    Ok(completion)
}

struct PodmanDiskLimits {
    object_bytes: u64,
    log_bytes: u64,
    artifact_bytes: u64,
}

impl PodmanDiskLimits {
    fn new(remaining: u64, max_object: u64, max_log: u64) -> Self {
        let object_bytes = max_object.min(remaining / 2);
        let result_bytes = remaining - object_bytes;
        let log_bytes = max_log.min(result_bytes);
        Self {
            object_bytes,
            log_bytes,
            artifact_bytes: result_bytes - log_bytes,
        }
    }
}

async fn prepare_podman(
    host: &Host,
    job: &Job,
    task: Workload<'_>,
    context: &YoctoExecution,
    paths: &podman_yocto::Paths,
    input_bytes: u64,
) -> Result<(Vec<String>, u64), PreparationFailure> {
    let bitbake = context.bitbake.as_ref().ok_or(PreparationFailure::Input)?;
    let mut remaining = input_bytes;
    charge_input(&mut remaining, bitbake.commit.len() as u64)?;
    fs::write(paths.bitbake.join("commit"), &bitbake.commit)?;
    // Copy verified cache contents into the slot without sharing the daemon's
    // inodes with the container.
    let mirror = tempfile::tempdir_in(host.cache_dir.join("podman-mirrors"))
        .map_err(|error| PreparationFailure::Host(error.into()))?;
    let mut stop = job.cancel.clone();
    let fetched = async {
        let tree = host
            .tree(
                &bitbake.storage_url,
                &bitbake.project,
                bitbake.snapshot_id,
                &job.cap,
            )
            .await?;
        let mut trees = Vec::with_capacity(task.layers().len());
        for layer in task.layers() {
            trees.push(
                host.tree(
                    &layer.storage_url,
                    &layer.project,
                    layer.snapshot_id,
                    &job.cap,
                )
                .await?,
            );
        }
        if let Workload::Build(task) = task {
            cache::downloads(
                &host.cache,
                &job.cap,
                task,
                &host.cache_dir,
                mirror.path(),
                remaining,
            )
            .await
            .map_err(PreparationFailure::download)?;
        }
        Ok::<_, PreparationFailure>((tree, trees))
    };
    let (bitbake, trees) = tokio::select! {
        biased;
        _ = podman_yocto::cancelled(&mut stop) => return Err(PreparationFailure::Cancelled),
        result = fetched => result?,
    };
    let layers = task
        .layers()
        .iter()
        .map(|layer| layer.mount.clone())
        .collect::<Vec<_>>();
    let paths = paths.clone();
    let destinations = layers
        .iter()
        .map(|name| paths.layer(name))
        .collect::<Vec<_>>();
    let bitbake_subdir = bitbake_subdir(context)?;
    let remaining = tokio::task::spawn_blocking(move || {
        copy_input(mirror.path(), &paths.downloads, &mut remaining, &stop)?;
        copy_input(
            &snapshot_root(bitbake.path(), &bitbake_subdir)?,
            &paths.bitbake_source,
            &mut remaining,
            &stop,
        )?;
        for (tree, destination) in trees.iter().zip(destinations) {
            fs::DirBuilder::new().mode(0o700).create(&destination)?;
            copy_input(tree.path(), &destination, &mut remaining, &stop)?;
        }
        Ok::<_, PreparationFailure>(remaining)
    })
    .await
    .map_err(|error| PreparationFailure::Host(error.into()))??;
    let cached = if let Workload::Build(task) = task {
        cache::stage::prepare(
            &host.cache,
            &job.cap,
            task,
            &paths.work,
            &paths.sstate_mirror,
            remaining,
        )
        .await
        .map_err(PreparationFailure::download)?
    } else {
        0
    };
    let remaining = remaining - cached;
    Ok((layers, input_bytes - remaining))
}

fn charge_input(remaining: &mut u64, bytes: u64) -> Result<(), PreparationFailure> {
    *remaining = remaining
        .checked_sub(bytes)
        .ok_or(PreparationFailure::Input)?;
    Ok(())
}

fn copy_input(
    source: &Path,
    target: &Path,
    remaining: &mut u64,
    stop: &tokio::sync::watch::Receiver<CancelMode>,
) -> Result<(), PreparationFailure> {
    for entry in fs::read_dir(source)? {
        if podman_yocto::cancellation(stop).is_some() {
            return Err(PreparationFailure::Cancelled);
        }
        let entry = entry?;
        let path = entry.path();
        let dest = target.join(entry.file_name());
        let metadata = path.symlink_metadata()?;
        if metadata.is_symlink() {
            let link = fs::read_link(path)?;
            charge_input(remaining, link.as_os_str().len() as u64)?;
            std::os::unix::fs::symlink(link, dest)?;
        } else if metadata.is_dir() {
            fs::DirBuilder::new().mode(0o700).create(&dest)?;
            copy_input(&path, &dest, remaining, stop)?;
        } else if metadata.is_file() {
            charge_input(remaining, metadata.len())?;
            // Do not copy the source inode's ownership or xattrs.
            let mut src = File::open(path)?;
            let mut dst = File::create_new(dest)?;
            for chunk in (0..metadata.len()).step_by(INPUT_COPY_CHUNK as usize) {
                if podman_yocto::cancellation(stop).is_some() {
                    return Err(PreparationFailure::Cancelled);
                }
                let count = (metadata.len() - chunk).min(INPUT_COPY_CHUNK);
                let written = io::copy(&mut (&mut src).take(count), &mut dst)?;
                if written != count {
                    return Err(PreparationFailure::Host(anyhow::anyhow!(
                        "cached Yocto input changed size"
                    )));
                }
            }
            dst.set_permissions(fs::Permissions::from_mode(metadata.mode() & 0o555))?;
        } else {
            return Err(PreparationFailure::Host(anyhow::anyhow!(
                "unsupported cached Yocto input inode"
            )));
        }
    }
    Ok(())
}

struct Prepared {
    mounts: Vec<Mount>,
    _trees: Vec<LayerTree>,
}

#[derive(Debug)]
enum PreparationFailure {
    Host(anyhow::Error),
    Input,
    Cancelled,
}

impl From<io::Error> for PreparationFailure {
    fn from(error: io::Error) -> Self {
        Self::Host(error.into())
    }
}

impl PreparationFailure {
    fn settlement(self) -> (Completion, &'static str) {
        match self {
            Self::Host(error) => (
                Completion {
                    drain: Some(DrainCause::with_error("yocto_input_storage", error)),
                    ..Completion::failure(JobOutcome::Badhost)
                },
                "Yocto worker could not prepare local storage",
            ),
            Self::Input => (
                Completion::failure(JobOutcome::Failed),
                "Yocto input preparation failed",
            ),
            Self::Cancelled => (
                Completion::failure(JobOutcome::Failed),
                "Yocto input preparation cancelled",
            ),
        }
    }

    fn download(error: anyhow::Error) -> Self {
        if let Some(CacheError::Transfer(DataPlaneError::Io(io_error))) =
            error.downcast_ref::<CacheError>()
        {
            // Crossing the grant is an input failure, not a worker fault.
            return if io_error
                .get_ref()
                .is_some_and(|source| source.is::<cache::TransferLimit>())
            {
                Self::Input
            } else {
                Self::Host(error)
            };
        }
        if error.is::<io::Error>()
            || error.is::<rustix::io::Errno>()
            || error.is::<tempfile::PersistError>()
        {
            Self::Host(error)
        } else {
            Self::Input
        }
    }
}

async fn prepare_workspace(
    directory: &Path,
    work: &Path,
    commit: &str,
) -> Result<(), PreparationFailure> {
    let bitbake = directory.join("bitbake");
    for path in [
        work,
        &directory.join("downloads"),
        &bitbake,
        &directory.join("sockets"),
        &directory.join("spool"),
        &directory.join("sstate-mirror"),
        &bitbake.join("source"),
    ] {
        tokio::fs::create_dir(path)
            .await
            .map_err(|error| PreparationFailure::Host(error.into()))?;
    }
    tokio::fs::write(bitbake.join("commit"), commit)
        .await
        .map_err(|error| PreparationFailure::Host(error.into()))
}

impl Prepared {
    async fn new(
        host: &Host,
        job: &Job,
        task: Workload<'_>,
        context: &YoctoExecution,
        directory: &Path,
        work: &Path,
        disk_limit: u64,
    ) -> Result<Self, PreparationFailure> {
        let mirror = directory.join("downloads");
        let sstate_mirror = directory.join("sstate-mirror");
        let bitbake = directory.join("bitbake");
        let bb = context.bitbake.as_ref().ok_or(PreparationFailure::Input)?;
        prepare_workspace(directory, work, &bb.commit).await?;
        let bb_tree = host
            .tree(&bb.storage_url, &bb.project, bb.snapshot_id, &job.cap)
            .await?;
        let mut mounts = vec![
            Mount {
                source: mirror.clone(),
                destination: "/ubs/downloads".into(),
                readonly: true,
            },
            Mount {
                source: sstate_mirror.clone(),
                destination: "/ubs/sstate-mirror".into(),
                readonly: true,
            },
            Mount {
                source: bitbake,
                destination: "/ubs/bitbake".into(),
                readonly: true,
            },
            Mount {
                source: snapshot_root(bb_tree.path(), &bb.subdir)?,
                destination: "/ubs/bitbake/source".into(),
                readonly: true,
            },
        ];
        let mut trees = Vec::with_capacity(task.layers().len() + 1);
        trees.push(bb_tree);
        for layer in task.layers() {
            let tree = host
                .tree(
                    &layer.storage_url,
                    &layer.project,
                    layer.snapshot_id,
                    &job.cap,
                )
                .await?;
            mounts.push(Mount {
                source: tree.path().to_owned(),
                destination: Path::new("/ubs/layers").join(&layer.mount),
                readonly: true,
            });
            trees.push(tree);
        }
        if let Workload::Build(task) = task {
            cache::downloads(
                &host.cache,
                &job.cap,
                task,
                &host.cache_dir,
                &mirror,
                disk_limit,
            )
            .await
            .map_err(PreparationFailure::download)?;
            let used = workspace::usage(directory).map_err(PreparationFailure::Host)?;
            let remaining = disk_limit.saturating_sub(used);
            cache::stage::prepare(&host.cache, &job.cap, task, work, &sstate_mirror, remaining)
                .await
                .map_err(PreparationFailure::download)?;
        }
        Ok(Self {
            mounts,
            _trees: trees,
        })
    }
}

fn bitbake_subdir(context: &YoctoExecution) -> Result<String, PreparationFailure> {
    Ok(context
        .bitbake
        .as_ref()
        .ok_or(PreparationFailure::Input)?
        .subdir
        .clone())
}

fn snapshot_root(root: &Path, subdir: &str) -> Result<PathBuf, PreparationFailure> {
    let path = if subdir == "." {
        root.to_path_buf()
    } else {
        root.join(subdir)
    };
    let real = path.canonicalize().map_err(|_| PreparationFailure::Input)?;
    if real != path || !real.is_dir() {
        return Err(PreparationFailure::Input);
    }
    Ok(real)
}

async fn finish_cache(
    host: &Host,
    job: &Job,
    task: &YoctoTask,
    work: &Path,
    spool: &Path,
    max_bytes: u64,
) -> bool {
    let mut cancelled = job.cancel.clone();
    let finish = async {
        cache::writeback(&host.cache, &job.cap, task, work, spool, max_bytes).await?;
        cache::stage::commit(&host.cache, &job.cap, task, work).await
    };
    let succeeded = tokio::select! {
        biased;
        _ = cancelled.wait_for(|mode| *mode != CancelMode::Unspecified) => false,
        result = time::timeout(job.runtime.config.build.timeout, finish) => {
            result.is_ok_and(|result| result.is_ok())
        }
    };
    if !succeeded {
        let _ = executor::note(&job.root, "Yocto cache writeback did not complete").await;
    }
    succeeded
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProgressLine {
    unit: String,
    completed: u64,
    total: u64,
    // Malformed optional telemetry must not invalidate otherwise valid progress.
    #[serde(default, deserialize_with = "progress_counter")]
    sstate_hits: Option<u64>,
    #[serde(default, deserialize_with = "progress_counter")]
    sstate_queries: Option<u64>,
}

fn progress_counter<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<u64>, D::Error> {
    Ok(serde_json::Value::deserialize(deserializer)?.as_u64())
}

struct ProgressRelay {
    progress: Progress,
    next: Instant,
    sstate: Option<SstateCounts>,
    pending: Option<ProgressLine>,
}

impl ProgressRelay {
    fn record(&mut self, line: ProgressLine) {
        let previous = self.sstate;
        if let (Some(hits), Some(queries)) = (line.sstate_hits, line.sstate_queries)
            && hits <= queries
            // Both matches and misses can only accumulate across batches.
            && previous.is_none_or(|counts| {
                hits >= counts.hits && queries - hits >= counts.queries - counts.hits
            })
        {
            self.sstate = Some(SstateCounts { hits, queries });
        }
        if Instant::now() >= self.next {
            self.pending = None;
            self.send(line);
        } else if previous != self.sstate || self.pending.is_some() {
            self.pending = Some(line);
        }
    }

    fn send(&mut self, line: ProgressLine) {
        self.next = Instant::now() + PROGRESS_INTERVAL;
        self.progress
            .report(&line.unit, line.completed, line.total, self.sstate);
    }

    async fn while_waiting<T>(&mut self, io: impl Future<Output = T>) -> T {
        if self.pending.is_some() {
            tokio::pin!(io);
            tokio::select! {
                biased;
                () = time::sleep_until(self.next) => {
                    if let Some(line) = self.pending.take() {
                        self.send(line);
                    }
                }
                result = &mut io => return result,
            }
            // Keep the same read and timeout after flushing a pending sample.
            io.await
        } else {
            io.await
        }
    }
}

async fn report_progress(listener: UnixListener, units: &[String], progress: Progress) {
    let mut relay = ProgressRelay {
        progress,
        next: Instant::now(),
        sstate: None,
        pending: None,
    };
    let mut bytes = Vec::new();
    while let Ok((stream, _)) = relay.while_waiting(listener.accept()).await {
        let mut reader = BufReader::new(stream);
        loop {
            bytes.clear();
            let mut line = (&mut reader).take(PROGRESS_LINE_BYTES as u64 + 1);
            let Ok(Ok(size)) = relay
                .while_waiting(time::timeout(
                    Duration::from_secs(120),
                    line.read_until(b'\n', &mut bytes),
                ))
                .await
            else {
                break;
            };
            if size == 0 || size > PROGRESS_LINE_BYTES || !bytes.ends_with(b"\n") {
                break;
            }
            if let Ok(record) = serde_json::from_slice::<ProgressLine>(&bytes)
                && record.total > 0
                && record.completed <= record.total
                && units.contains(&record.unit)
            {
                relay.record(record);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{io::AsyncWriteExt as _, net::UnixStream};
    use ubs_proto::worker::v1::{YoctoBitbakeSnapshot, YoctoLayerSnapshot, YoctoMode};

    #[tokio::test]
    async fn yocto_progress_flushes_last_snapshot_without_another_task_or_connection() -> Result<()>
    {
        let units = ["app".to_owned(), "image".to_owned()];
        let (progress, _lease, _cancel, mut updates) = crate::slot::test_progress(&units);
        let dir = tempfile::tempdir()?;
        let listener = cache::bind(dir.path(), "progress")?;
        let exchange = async {
            let mut client = UnixStream::connect(dir.path().join("progress")).await?;
            client
                .write_all(
                    br#"{"unit":"app","completed":0,"total":2}
{"unit":"image","completed":0,"total":1,"sstate_hits":0,"sstate_queries":0}
{"unit":"unknown","completed":0,"total":1,"sstate_hits":10,"sstate_queries":10}
{"unit":"image","completed":2,"total":1,"sstate_hits":10,"sstate_queries":10}
{"unit":"image","completed":0,"total":1,"sstate_hits":2,"sstate_queries":3}
"#,
                )
                .await?;
            drop(client);
            let first = updates
                .recv()
                .await
                .context("missing legacy progress")?
                .body;
            assert_eq!(
                (first.unit.as_str(), first.sstate_hits, first.sstate_queries),
                ("app", None, None)
            );
            let next = updates
                .recv()
                .await
                .context("missing pending snapshot")?
                .body;
            assert_eq!(
                (
                    next.unit.as_str(),
                    next.completed,
                    next.sstate_hits,
                    next.sstate_queries
                ),
                ("image", 0, Some(2), Some(3))
            );
            Ok::<(), anyhow::Error>(())
        };
        tokio::select! {
            result = time::timeout(Duration::from_secs(2), exchange) => result?,
            () = report_progress(listener, &units, progress) => anyhow::bail!("progress relay exited"),
        }
    }

    #[tokio::test]
    async fn yocto_progress_preserves_last_valid_counts_and_fences_old_leases() -> Result<()> {
        let (progress, lease, cancel, mut updates) =
            crate::slot::test_progress(&["app".to_owned()]);
        let mut relay = ProgressRelay {
            progress,
            next: Instant::now(),
            sstate: None,
            pending: None,
        };
        let record = |relay: &mut ProgressRelay, optional: &str| -> Result<()> {
            relay.next = Instant::now();
            relay.record(serde_json::from_str(&format!(
                r#"{{"unit":"app","completed":1,"total":2{optional}}}"#
            ))?);
            Ok(())
        };

        record(&mut relay, r#","sstate_hits":0,"sstate_queries":0"#)?;
        let body = updates.try_recv()?.body;
        assert_eq!((body.sstate_hits, body.sstate_queries), (Some(0), Some(0)));
        record(&mut relay, r#","sstate_hits":0,"sstate_queries":6"#)?;
        let body = updates.try_recv()?.body;
        assert_eq!((body.sstate_hits, body.sstate_queries), (Some(0), Some(6)));
        record(&mut relay, r#","sstate_hits":3,"sstate_queries":9"#)?;
        let mut renewed = lease.send_replace(None).context("missing test lease")?;
        record(&mut relay, r#","sstate_hits":4,"sstate_queries":10"#)?;
        let body = updates.try_recv()?.body;
        assert_eq!(
            (body.lease_id, body.sstate_hits, body.sstate_queries),
            (1, Some(3), Some(9))
        );
        assert!(updates.try_recv().is_err());
        renewed.id += 1;
        lease.send_replace(Some(renewed));

        for optional in [
            "",
            r#","sstate_hits":4,"sstate_queries":10"#, // duplicate
            r#","sstate_hits":3,"sstate_queries":10"#, // regressed hit count
            r#","sstate_hits":4,"sstate_queries":9"#,  // regressed query count
            r#","sstate_hits":6,"sstate_queries":11"#, // regressed miss count
            r#","sstate_hits":11,"sstate_queries":10"#,
            r#","sstate_hits":4"#,
            r#","sstate_hits":"5","sstate_queries":11"#,
            r#","sstate_hits":-1,"sstate_queries":11"#,
            r#","sstate_hits":4,"sstate_queries":18446744073709551616"#,
        ] {
            record(&mut relay, optional)?;
            let body = updates.try_recv()?.body;
            assert_eq!(
                (
                    body.lease_id,
                    body.completed,
                    body.sstate_hits,
                    body.sstate_queries
                ),
                (2, 1, Some(4), Some(10)),
                "{optional}"
            );
        }
        cancel.send_replace(CancelMode::Kill);
        record(&mut relay, "")?;
        assert!(updates.try_recv().is_err());
        cancel.send_replace(CancelMode::Unspecified);
        renewed.deadline = Instant::now();
        lease.send_replace(Some(renewed));
        record(&mut relay, "")?;
        assert!(updates.try_recv().is_err());
        Ok(())
    }

    #[test]
    fn successful_backend_with_failed_cgroup_cleanup_is_quarantined() {
        let mut finish = RunResult {
            stdout: b"valid result would not be published".to_vec(),
            outcome: JobOutcome::Succeeded,
            telemetry: ResourceTelemetry {
                main_wall_ms: Some(15),
                ..Default::default()
            },
            cancelled: false,
            drain: None,
        };
        let result = backend_completion(
            &mut finish,
            Err(io::Error::from(io::ErrorKind::PermissionDenied).into()),
        );
        assert_eq!(result.outcome, JobOutcome::Badhost);
        assert!(result.quarantined);
        assert_eq!(
            result.drain.as_ref().map(|cause| cause.reason),
            Some("cgroup_cleanup")
        );
        assert!(result.output.is_none() && result.files.is_empty());
        assert_eq!(
            result.telemetry.and_then(|sample| sample.main_wall_ms),
            Some(15)
        );
    }

    #[test]
    fn build_request_does_not_expose_control_plane_endpoints() -> Result<()> {
        let task = task();
        let context = task.execution.as_ref().context("missing test execution")?;
        let payload = encode_request(&task, context, 2)?;
        let payload: serde_json::Value = serde_json::from_slice(&payload)?;
        assert!(payload.get("cache").is_none());
        assert!(payload.get("proxy").is_none() && payload.get("proxy_ca").is_none());
        assert!(payload["layers"][0].get("storage_url").is_none());
        Ok(())
    }

    #[test]
    fn network_is_only_selected_for_the_write_domain_and_online_stages() -> Result<()> {
        let task = task();
        let context = task.execution.as_ref().context("missing test execution")?;
        let networks = BTreeMap::from([(
            2,
            BTreeMap::from([(
                0,
                SourceNetwork::Podman {
                    network: "yocto-domain-2".into(),
                    dns: "192.0.2.53".parse()?,
                },
            )]),
        )]);
        for stage in [Stage::Resolve, Stage::Fetch] {
            assert!(source_network(stage, context, 0, &networks)?.is_some());
            assert!(source_network(stage, context, 1, &networks).is_err());
            let mut unrelated = context.clone();
            unrelated.domain_chain.insert(0, 3);
            assert!(source_network(stage, &unrelated, 0, &networks).is_err());
        }
        for stage in [Stage::Plan, Stage::Build] {
            assert!(source_network(stage, context, 0, &networks)?.is_none());
        }
        Ok(())
    }

    #[test]
    fn podman_input_copies_do_not_share_cache_inodes_or_follow_symlinks() -> Result<()> {
        let root = tempfile::tempdir()?;
        let source = root.path().join("cache");
        let target = root.path().join("input");
        fs::create_dir(&source)?;
        fs::create_dir(&target)?;
        fs::write(source.join("file"), b"cache")?;
        fs::set_permissions(source.join("file"), fs::Permissions::from_mode(0o555))?;
        std::os::unix::fs::symlink("file", source.join("link"))?;
        let (_stop, stop) = tokio::sync::watch::channel(CancelMode::Unspecified);
        let mut remaining = 9;
        copy_input(&source, &target, &mut remaining, &stop)
            .map_err(|error| anyhow::anyhow!("copying fixture: {error:?}"))?;
        assert_eq!(remaining, 0);
        assert_eq!(fs::read_link(target.join("link"))?, Path::new("file"));
        assert_eq!(fs::metadata(target.join("file"))?.mode() & 0o777, 0o555);
        fs::set_permissions(target.join("file"), fs::Permissions::from_mode(0o600))?;
        fs::write(target.join("file"), b"changed")?;
        assert_eq!(fs::read(source.join("file"))?, b"cache");
        assert_eq!(fs::metadata(source.join("file"))?.mode() & 0o777, 0o555);
        Ok(())
    }

    #[test]
    fn podman_input_rejects_a_symlink_that_exceeds_remaining_staging_bytes() -> Result<()> {
        let root = tempfile::tempdir()?;
        let source = root.path().join("source");
        let target = root.path().join("target");
        fs::create_dir(&source)?;
        fs::create_dir(&target)?;
        std::os::unix::fs::symlink("target", source.join("link"))?;
        let (_keepalive, stop) = tokio::sync::watch::channel(CancelMode::Unspecified);
        let mut remaining = 5;
        assert!(matches!(
            copy_input(&source, &target, &mut remaining, &stop),
            Err(PreparationFailure::Input)
        ));
        assert_eq!(
            target.join("link").symlink_metadata().unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        Ok(())
    }

    #[tokio::test]
    async fn workspace_creation_failure_drains_but_invalid_download_does_not() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let work = directory.path().join("work");
        fs::write(&work, b"already occupied")?;
        let failure = prepare_workspace(directory.path(), &work, "commit")
            .await
            .expect_err("directory creation must fail");
        let (host_failure, _) = failure.settlement();
        assert_eq!(host_failure.outcome, JobOutcome::Badhost);
        assert_eq!(
            host_failure.drain.as_ref().map(|cause| cause.reason),
            Some("yocto_input_storage")
        );

        let mut task = task();
        for path in ["source", "source/object.tar"] {
            task.inputs.push(ubs_proto::worker::v1::YoctoInputRef {
                kind: ubs_proto::worker::v1::YoctoInputKind::Download.into(),
                domain: 2,
                path: path.into(),
                sha256: "a".repeat(64),
            });
        }
        let client = CacheClient::builder("https://cache.example")?.build()?;
        let cap = ubs_proto::capability::CapabilityToken::try_from("ubscap.test.fake".to_owned())?;
        let (_, cap) = tokio::sync::watch::channel(cap);
        let error = cache::downloads(&client, &cap, &task, directory.path(), &work, 1024)
            .await
            .expect_err("invalid cache input must be rejected before I/O");
        let (input_failure, _) = PreparationFailure::download(error).settlement();
        assert_eq!(input_failure.outcome, JobOutcome::Failed);
        assert!(input_failure.drain.is_none());
        Ok(())
    }

    pub(crate) fn task() -> YoctoTask {
        YoctoTask {
            plan_id: 7,
            mode: YoctoMode::Batch.into(),
            units: vec!["hello".into()],
            check_policy: Some(ubs_proto::worker::v1::YoctoCheckPolicy {
                project_enabled: Some(true),
                overrides: Vec::new(),
            }),
            layers: vec![YoctoLayerSnapshot {
                project: "Test:Layer".into(),
                commit: "1".repeat(40),
                snapshot_id: 2,
                mount: "test".into(),
                storage_url: "https://layers.example/shard-1".into(),
                subdir: String::new(),
            }],
            execution: Some(YoctoExecution {
                release: YoctoRelease::Scarthgap.into(),
                executor_image: format!("sha256:{}", "a".repeat(64)),
                context_digest: "b".repeat(64),
                bitbake: Some(YoctoBitbakeSnapshot {
                    project: "Tools:BitBake".into(),
                    commit: "2".repeat(40),
                    snapshot_id: 3,
                    storage_url: "https://tools.example/shard-2".into(),
                    subdir: String::new(),
                }),
                machine: "qemux86-64".into(),
                distro: "nodistro".into(),
                targets: vec!["hello:compile".into()],
                local_conf: "IMAGE_FSTYPES = \"wic.zst\"\n".into(),
                domain_chain: vec![2, 1],
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    pub(crate) async fn host(root: &Path, vm: VmType) -> Result<Host> {
        ensure!(vm == VmType::Kvm, "test host requires KVM");
        let context = task().execution.context("missing test execution")?;
        let digest = context.executor_image;
        let workspaces = root.join("work");
        let cache_dir = root.join("cache");
        let workspace_lock = private_dir(&workspaces)?;
        let cache_lock = private_dir(&cache_dir)?;
        let path = crate::provider::kvm::test_manifest(root, "scarthgap", &digest)?;
        let backend = Kvm::load(&path, &digest, Release::Scarthgap, virtiofsd())?;
        let origins = ["https://tools.example", "https://layers.example"];
        Ok(Host {
            trust: origins
                .into_iter()
                .map(|url| Url::parse(url).map(|url| url.origin()))
                .collect::<Result<_, _>>()?,
            plane: WorkerDataPlane::builder(TrustedOrigins::new(origins)?).build()?,
            cache: CacheClient::builder("https://cache.example")?.build()?,
            layers: LayerCache::open(cache_dir.join("layers")).await?,
            executors: BTreeMap::from([(Release::Scarthgap, Backend::Kvm(backend))]),
            workspaces,
            cache_dir,
            disk_reserve_bytes: disk_reserve(),
            min_free_inodes: free_inodes(),
            podman_build_root: None,
            supports_preparation: false,
            _workspace_lock: workspace_lock,
            _cache_lock: cache_lock,
            _gc: tokio_util::task::AbortOnDropHandle::new(tokio::spawn(std::future::pending())),
        })
    }

    #[test]
    fn each_source_shard_must_be_authorized_before_mapping_request() -> Result<()> {
        let mut task = task();
        let mut origins = HashSet::from([Url::parse("https://tools.example")?.origin()]);
        assert!(validate_context(&task, &origins).is_err());
        origins.insert(Url::parse("https://layers.example")?.origin());
        let execution = validate_context(&task, &origins)?;
        let json: serde_json::Value =
            serde_json::from_slice(&encode_request(&task, execution, 5)?)?;
        assert_eq!(
            json,
            serde_json::json!({
                "schema_version": 1,
                "bitbake_commit": "2".repeat(40),
                "machine": "qemux86-64",
                "distro": "nodistro",
                "targets": ["hello:compile"],
                "local_conf": "IMAGE_FSTYPES = \"wic.zst\"\n",
                "revisions": {},
                "layers": [{"project":"Test:Layer", "commit":"1".repeat(40), "mount":"test", "subdir":"."}],
                "units": ["hello"],
                "check_policy": {"project_enabled": true, "overrides": []},
                "jobs": 5
            })
        );
        task.layers[0].storage_url = "https://layers.example:444/shard-1".into();
        assert!(validate_context(&task, &origins).is_err());
        task.execution = None;
        assert!(validate_context(&task, &origins).is_err());
        Ok(())
    }

    #[test]
    fn frozen_recipe_check_policy_is_forwarded_only_for_builds() -> Result<()> {
        let mut task = task();
        let origins = HashSet::from([
            Url::parse("https://tools.example")?.origin(),
            Url::parse("https://layers.example")?.origin(),
        ]);
        let execution = validate_context(&task, &origins)?;
        let mut expected: serde_json::Value =
            serde_json::from_slice(&encode_request(&task, execution, 3)?)?;
        let policy = task
            .check_policy
            .as_mut()
            .context("missing fixture check policy")?;
        policy.project_enabled = Some(false);
        policy.overrides.push(YoctoCheckOverride {
            layer: "Test:Layer".into(),
            recipe_path: "recipes/hello.bb".into(),
            enabled: true,
        });
        let execution = validate_context(&task, &origins)?;
        let actual: serde_json::Value =
            serde_json::from_slice(&encode_request(&task, execution, 3)?)?;
        expected["check_policy"] = serde_json::json!({
            "project_enabled": false,
            "overrides": [{"layer": "Test:Layer", "recipe_path": "recipes/hello.bb", "enabled": true}],
        });
        assert_eq!(actual, expected);

        let prepare = YoctoPrepareTask {
            schema_version: ubs_proto::yocto::PREPARE_SCHEMA_V1,
            stage: YoctoPrepareStage::Plan.into(),
            ..Default::default()
        };
        let actual = serde_json::to_value(request(Workload::Prepare(&prepare), execution, 3)?)?;
        assert!(actual.get("check_policy").is_none());
        Ok(())
    }

    #[tokio::test]
    async fn disabling_checks_keeps_executor_and_source_pins() -> Result<()> {
        let root = tempfile::tempdir()?;
        let host = test_host(root.path(), VmType::Kvm).await?;
        let mut task = task();
        task.check_policy
            .as_mut()
            .context("missing fixture check policy")?
            .project_enabled = Some(false);
        host.validate(&task)?;

        let mut wrong_image = task.clone();
        wrong_image
            .execution
            .as_mut()
            .context("missing test execution")?
            .executor_image = format!("sha256:{}", "b".repeat(64));
        assert!(host.validate(&wrong_image).is_err());

        let mut wrong_release = task.clone();
        wrong_release
            .execution
            .as_mut()
            .context("missing test execution")?
            .release = YoctoRelease::Unspecified.into();
        assert!(host.validate(&wrong_release).is_err());

        let bitbake = task
            .execution
            .as_mut()
            .and_then(|execution| execution.bitbake.as_mut())
            .context("missing test BitBake")?;
        bitbake.storage_url = "https://untrusted.example/shard-2".into();
        assert!(host.validate(&task).is_err());
        Ok(())
    }
}
