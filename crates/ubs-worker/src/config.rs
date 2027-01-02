//! Worker YAML and startup validation.

mod profiles;
mod provider;

use std::{
    borrow::Cow,
    env,
    fs::{self, File, Metadata},
    io::{self, Read},
    net::SocketAddr,
    os::unix::fs::PermissionsExt,
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use rustix::fs::{Mode, OFlags};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serializer, de};
use ubs_model::types::PackageFormat;
use ubs_storage_client::worker::{RetryPolicy, TrustedOrigins, WorkerDataPlane};
use url::Url;

use crate::{
    executor::{VmType, native},
    hostinfo,
};
use profiles::{PackageSettings, Workloads};
pub(crate) use profiles::{image_reference, pinned_image};
pub(crate) use provider::PodmanSettings;
use provider::Provider;

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkerConfig {
    pub(crate) worker: Worker,
    pub(crate) gateway: Gateway,
    pub(crate) oidc: Oidc,
    storage: Storage,
    pub(crate) build: Build,
    pub(crate) cache: Cache,
    pub(crate) capacity: Option<Capacity>,
    provider: Provider,
    workloads: Workloads,
    #[serde(skip)]
    #[schemars(skip)]
    profiles: profiles::Resolved,
    #[serde(default)]
    pub(crate) telemetry: Telemetry,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Capacity {
    /// CPU capacity in millicores; omitted dimensions are inferred at startup.
    #[schemars(range(min = 1))]
    pub(crate) cpu_millis: Option<u64>,
    /// Build memory capacity, including executor overhead.
    #[serde(default, deserialize_with = "size_text::optional_mib_u64")]
    #[schemars(schema_with = "size_text::optional_mib_u64_schema")]
    pub(crate) memory: Option<u64>,
    /// Build disk budget, including executor overhead. On KVM this sets the
    /// certified ceiling; the live budget can be lower when free space is tight.
    #[serde(default, deserialize_with = "size_text::optional_mib_u64")]
    #[schemars(schema_with = "size_text::optional_mib_u64_schema")]
    pub(crate) disk: Option<u64>,
    /// Local aggregate CPU multiplier; does not increase a single build's limit.
    #[serde(default = "one_f64")]
    #[schemars(range(min = 1, max = 4))]
    pub(crate) cpu_overcommit_ratio: f64,
    /// Local aggregate memory multiplier; does not increase a single build's limit.
    #[serde(default = "one_f64")]
    #[schemars(range(min = 1, max = 2))]
    pub(crate) memory_overcommit_ratio: f64,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Worker {
    /// Stable worker ID. UBS_WORKER_ID overrides this; otherwise defaults to the hostname.
    #[serde(default)]
    pub(crate) id: String,
    pub(crate) pool: String,
    /// Defaults to the architecture reported by the Linux kernel.
    #[serde(default)]
    pub(crate) hostarch: String,
    #[serde(default)]
    pub(crate) hostlabels: Vec<String>,
    /// Administrator-assigned resource policy labels; verified execution capabilities are reserved.
    #[serde(default)]
    pub(crate) capabilities: Vec<String>,
    #[serde(default = "one")]
    #[schemars(range(min = 1))]
    pub(crate) slots: u32,
    #[serde(default = "one")]
    #[schemars(range(min = 1))]
    pub(crate) jobs: u32,
    /// How long to let builds finish after receiving a shutdown signal.
    #[serde(default = "seconds::<300>", with = "duration_text")]
    #[schemars(with = "String")]
    pub(crate) shutdown_grace: Duration,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Gateway {
    /// HTTPS origin of the gRPC worker gateway.
    pub(crate) url: String,
    pub(crate) ca_file: Option<PathBuf>,
    pub(crate) cert_file: Option<PathBuf>,
    /// mTLS private key; must not grant group or other permissions.
    pub(crate) key_file: Option<PathBuf>,
    #[serde(default = "seconds::<30>", with = "duration_text")]
    #[schemars(with = "String")]
    pub(crate) keepalive: Duration,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Oidc {
    /// HTTPS issuer URL, including the realm path if applicable.
    pub(crate) issuer: String,
    pub(crate) client_id: String,
    #[serde(default = "openid")]
    pub(crate) scope: String,
    /// Client credentials secret; must not grant group or other permissions.
    pub(crate) client_secret_file: PathBuf,
    pub(crate) ca_file: Option<PathBuf>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Storage {
    /// Allowed HTTPS storage origins, without paths, queries, or credentials.
    #[schemars(length(min = 1))]
    trusted_origins: Vec<String>,
    ca_file: Option<PathBuf>,
    /// Combined mTLS certificate and private key PEM; must not grant group or other permissions.
    client_identity_file: Option<PathBuf>,
    #[serde(default)]
    retry: Retry,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
struct Retry {
    max_stalled_attempts: u32,
    #[serde(with = "duration_text")]
    #[schemars(with = "String")]
    initial_backoff: Duration,
    #[serde(with = "duration_text")]
    #[schemars(with = "String")]
    max_backoff: Duration,
    #[serde(with = "duration_text")]
    #[schemars(with = "String")]
    max_retry_after: Duration,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Build {
    /// Absolute path for disposable build roots.
    pub(crate) root_dir: PathBuf,
    /// Maximum logfile size.
    #[serde(default = "default_log_size", with = "size_text::bytes_u64")]
    #[schemars(schema_with = "size_text::bytes_u64_schema")]
    pub(crate) logsizelimit: u64,
    #[serde(default = "seconds::<28800>", with = "duration_text")]
    #[schemars(with = "String")]
    pub(crate) logidlelimit: Duration,
    #[serde(default = "seconds::<86400>", with = "duration_text")]
    #[schemars(with = "String")]
    pub(crate) timeout: Duration,
    #[serde(default = "seconds::<30>", with = "duration_text")]
    #[schemars(with = "String")]
    pub(crate) kill_grace: Duration,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct NativeKvm {
    /// Aggregate allowance for staged inputs, the immutable object disk and boot files.
    #[serde(default = "default_native_input_mib", with = "size_text::mib_u32")]
    #[schemars(schema_with = "size_text::mib_u32_schema")]
    pub(crate) input: u32,
    /// Host staging limit for all returned package files.
    #[serde(default = "default_native_output_mib", with = "size_text::mib_u32")]
    #[schemars(schema_with = "size_text::mib_u32_schema")]
    pub(crate) output: u32,
    /// Filesystem and metadata reservation for the native path. At least 2 MiB,
    /// with at least 1 MiB remaining after the log and staging metadata allowances.
    #[serde(default = "default_native_filesystem_mib", with = "size_text::mib_u32")]
    #[schemars(schema_with = "size_text::mib_u32_schema")]
    pub(crate) filesystem: u32,
    /// Guest system memory reserved in addition to `provider.kvm.vm.overhead`.
    #[serde(
        default = "default_native_guest_reserved_mib",
        with = "size_text::mib_u32"
    )]
    #[schemars(schema_with = "size_text::mib_u32_schema")]
    pub(crate) guest_reserved: u32,
    /// Maximum number of returned files for one build.
    #[serde(default = "default_native_max_output_files")]
    #[schemars(range(min = 1))]
    pub(crate) max_output_files: u32,
    /// Divisor for the native root disk's host admission charge; does not change guest disk size.
    #[serde(default = "default_native_root_overcommit_ratio")]
    #[schemars(range(min = 1, max = 4))]
    pub(crate) root_overcommit_ratio: u8,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Vm {
    /// VM memory.
    #[serde(with = "size_text::mib_u32")]
    #[schemars(schema_with = "size_text::mib_u32_schema")]
    pub(crate) memory: u32,
    /// VM disk size.
    #[serde(with = "size_text::mib_u32")]
    #[schemars(schema_with = "size_text::mib_u32_schema")]
    pub(crate) disk: u32,
    /// Reserved host memory per KVM build.
    #[serde(with = "size_text::mib_u32")]
    #[schemars(schema_with = "size_text::mib_u32_schema")]
    pub(crate) overhead: u32,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Cache {
    /// Absolute path to the shared cache, outside the build root directory.
    pub(crate) dir: PathBuf,
    /// Maximum cache size.
    #[serde(default = "default_cache_size", with = "size_text::bytes_u64")]
    #[schemars(schema_with = "size_text::bytes_u64_schema")]
    pub(crate) size: u64,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Telemetry {
    /// Metrics and probes bind to loopback unless explicitly configured otherwise.
    pub(crate) listen: SocketAddr,
}

const fn one() -> u32 {
    1
}

const fn one_f64() -> f64 {
    1.0
}

const fn seconds<const N: u64>() -> Duration {
    Duration::from_secs(N)
}

fn openid() -> String {
    "openid".to_owned()
}

const fn default_log_size() -> u64 {
    500_000_000
}

const fn default_cache_size() -> u64 {
    20 * 1024 * 1024 * 1024
}

const fn default_native_input_mib() -> u32 {
    4096
}

const fn default_native_output_mib() -> u32 {
    2048
}

const fn default_native_filesystem_mib() -> u32 {
    1024
}

const fn default_native_guest_reserved_mib() -> u32 {
    512
}

const fn default_native_max_output_files() -> u32 {
    4096
}

const fn default_native_root_overcommit_ratio() -> u8 {
    1
}

impl Default for Retry {
    fn default() -> Self {
        let policy = RetryPolicy::default();
        Self {
            max_stalled_attempts: policy.max_stalled_attempts,
            initial_backoff: policy.initial_backoff,
            max_backoff: policy.max_backoff,
            max_retry_after: policy.max_retry_after,
        }
    }
}

impl Default for Vm {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl Vm {
    const DEFAULT: Self = Self {
        memory: 2048,
        disk: 16 * 1024,
        overhead: 512,
    };
}

impl Default for Telemetry {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([127, 0, 0, 1], 9090)),
        }
    }
}

impl WorkerConfig {
    /// Load a YAML file, resolve host defaults, and validate local settings before startup.
    pub(crate) fn load(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path)
            .with_context(|| format!("reading worker configuration {}", path.display()))?;
        let mut config = Self::parse(&text)?;
        config.worker.resolve()?;
        config.validate()?;
        config.profiles = config.workloads.resolve(&config.provider)?;
        if let Some(kube) = config.kubernetes() {
            kube.validate(&config.storage.trusted_origins)?;
            if config.yocto().is_some() {
                ensure!(
                    config.worker.hostarch == "x86_64"
                        && kube
                            .node_selector
                            .get("kubernetes.io/arch")
                            .is_some_and(|arch| arch == "amd64"),
                    "Kubernetes Yocto requires x86_64 and the kubernetes.io/arch=amd64 node selector"
                );
            }
        }
        Ok(config)
    }

    pub(crate) fn vm_type(&self) -> VmType {
        self.provider.vm_type()
    }

    pub(crate) fn vm(&self) -> &Vm {
        self.provider.vm()
    }

    pub(crate) fn overcommit(&self) -> (f64, f64) {
        self.capacity.as_ref().map_or((1.0, 1.0), |capacity| {
            (
                capacity.cpu_overcommit_ratio,
                capacity.memory_overcommit_ratio,
            )
        })
    }

    pub(crate) fn native_kvm(&self) -> Option<&NativeKvm> {
        self.package()?;
        self.provider.budget()
    }

    pub(crate) fn podman(&self) -> Option<&PodmanSettings> {
        self.provider.podman()
    }

    pub(crate) fn podman_package_image(&self, format: PackageFormat) -> Option<&str> {
        self.podman()?;
        self.package()?.image(format)
    }

    pub(crate) fn disk_pressure_path(&self) -> &Path {
        if self.podman().is_some() {
            return &self.build.root_dir;
        }
        self.yocto()
            .map_or(&self.build.root_dir, |yocto| &yocto.workspace_dir)
    }

    pub(crate) fn kubernetes(&self) -> Option<&crate::kube::Kubernetes> {
        self.profiles.kubernetes.as_ref()
    }

    pub(crate) fn yocto(&self) -> Option<&crate::yocto::Settings> {
        self.workloads.yocto.as_ref()
    }

    pub(crate) fn disk_watermarks(&self) -> (u8, u8) {
        self.provider.disk_watermarks()
    }

    pub(crate) fn package(&self) -> Option<&PackageSettings> {
        self.workloads.package.as_ref()
    }

    pub(crate) fn admits_package(&self, format: PackageFormat) -> bool {
        self.package().is_some_and(|package| package.admits(format))
    }

    fn parse(text: &str) -> Result<Self> {
        let options = serde_saphyr::options! {
            strict_booleans: true,
            reject_unsupported_tags: true,
        };
        serde_saphyr::from_str_with_options(text, options).map_err(|error| {
            // The parser's message and source snippet may contain inline credentials.
            let mut cause = error.without_snippet();
            while let serde_saphyr::Error::AliasError { error, .. } = cause {
                cause = error.without_snippet();
            }
            let hint = match cause {
                serde_saphyr::Error::DuplicateMappingKey { .. } => {
                    Cow::Borrowed("duplicate mapping key")
                }
                serde_saphyr::Error::MultipleDocuments { .. } => {
                    Cow::Borrowed("expected one document")
                }
                serde_saphyr::Error::UnsupportedTag { .. } => Cow::Borrowed("unsupported YAML tag"),
                serde_saphyr::Error::Message { msg, .. }
                    if matches!(
                        msg.as_str(),
                        size_text::SIZE | size_text::BYTE_RANGE | size_text::ALIGNMENT | size_text::MIB_RANGE
                    ) =>
                {
                    Cow::Borrowed(msg.as_str())
                }
                serde_saphyr::Error::SerdeUnknownVariant { expected, .. } => {
                    Cow::Owned(format!("expected one of: {}", expected.join(", ")))
                }
                serde_saphyr::Error::SerdeUnknownField {
                    field, expected, ..
                } if field == "rollout" && expected.contains(&"gateway") => Cow::Borrowed(
                    "rollout was removed; remove it and configure a native executor",
                ),
                serde_saphyr::Error::SerdeUnknownField {
                    field, expected, ..
                } if matches!(field.as_str(), "obs_build" | "vm_type" | "native_kvm" | "vm")
                    && expected.contains(&"root_dir") =>
                {
                    Cow::Owned(format!(
                        "build.{field} was removed; configure provider and workloads instead"
                    ))
                }
                serde_saphyr::Error::SerdeUnknownField {
                    field, expected, ..
                } if matches!(field.as_str(), "swap" | "filesystem")
                    && expected.contains(&"overhead") =>
                {
                    Cow::Owned(format!(
                        "provider.kvm.vm.{field} was removed; delete this setting (native builds do not use a swap result device)"
                    ))
                }
                serde_saphyr::Error::SerdeUnknownField {
                    field, expected, ..
                } if field == "threads" && expected.contains(&"hostarch") => Cow::Borrowed(
                    "worker.threads was removed; remove it and use worker.jobs to size builds",
                ),
                serde_saphyr::Error::SerdeUnknownField {
                    field, expected, ..
                } if matches!(field.as_str(), "kubernetes" | "yocto")
                    && expected.contains(&"gateway") =>
                {
                    Cow::Borrowed(
                        "top-level kubernetes and yocto settings were removed; configure provider and workloads instead",
                    )
                }
                serde_saphyr::Error::SerdeUnknownField {
                    field, expected, ..
                } if expected.contains(&"input")
                    && matches!(
                        field.as_str(),
                        "policy"
                            | "trusted_pool"
                            | "runner"
                            | "fallback_kernel"
                            | "fallback_initrd"
                            | "bundle"
                            | "public_key"
                            | "verified_manifest_sha256"
                            | "fallback"
                            | "public_key_file"
                    ) =>
                {
                    Cow::Owned(format!(
                        "provider.kvm.budget.{field} was removed; remove it and provide kernel-ubs in the project's frozen VM-install inputs"
                    ))
                }
                _ => Cow::Borrowed("check field names, value types, and required settings"),
            };
            match error.location() {
                Some(pos) => anyhow!(
                    "invalid worker YAML at line {}, column {}: {hint}",
                    pos.line(),
                    pos.column()
                ),
                None => anyhow!("invalid worker YAML: {hint}"),
            }
        })
    }

    fn validate(&self) -> Result<()> {
        for (field, value) in [
            ("worker.id", self.worker.id.as_str()),
            ("worker.pool", &self.worker.pool),
            ("oidc.client_id", &self.oidc.client_id),
        ] {
            ensure!(
                !value.is_empty()
                    && !value
                        .chars()
                        .any(|ch| ch.is_whitespace() || ch.is_control()),
                "{field} must be nonempty and contain no whitespace or control characters"
            );
        }
        ensure!(
            self.worker
                .hostlabels
                .iter()
                .all(|label| !label.trim().is_empty() && !label.chars().any(char::is_control)),
            "worker.hostlabels must not contain empty labels or control characters"
        );
        ensure!(
            self.worker
                .capabilities
                .iter()
                .all(|label| !label.is_empty()
                    && !label
                        .chars()
                        .any(|ch| ch.is_whitespace() || ch.is_control())),
            "worker.capabilities must not contain empty labels, whitespace or control characters"
        );
        for label in &self.worker.capabilities {
            ensure!(
                !ubs_proto::execution::is_reserved_workload_label(label),
                "worker.capabilities contains reserved workload label {label}"
            );
        }
        self.provider.validate()?;
        self.workloads.validate(self.vm_type())?;
        if self.podman().is_some() {
            ensure!(
                self.worker.hostarch == "x86_64",
                "rootless Podman workers require x86_64"
            );
        }
        if let Some(capacity) = &self.capacity {
            ensure!(
                capacity.cpu_millis != Some(0),
                "capacity.cpu_millis must be positive"
            );
            ensure!(
                (1.0..=4.0).contains(&capacity.cpu_overcommit_ratio),
                "capacity.cpu_overcommit_ratio must be between 1 and 4"
            );
            ensure!(
                (1.0..=2.0).contains(&capacity.memory_overcommit_ratio),
                "capacity.memory_overcommit_ratio must be between 1 and 2"
            );
        }
        ensure!(
            !self.oidc.scope.trim().is_empty() && !self.oidc.scope.chars().any(char::is_control),
            "oidc.scope must be nonempty and contain no control characters"
        );
        hostinfo::validate_hostarch(&self.worker.hostarch)?;

        for (field, count) in [
            ("worker.slots", self.worker.slots),
            ("worker.jobs", self.worker.jobs),
        ] {
            ensure!(count > 0, "{field} must be positive");
        }
        let now = Instant::now();
        for (field, duration) in [
            ("worker.shutdown_grace", self.worker.shutdown_grace),
            ("gateway.keepalive", self.gateway.keepalive),
            ("build.logidlelimit", self.build.logidlelimit),
            ("build.timeout", self.build.timeout),
            ("build.kill_grace", self.build.kill_grace),
            (
                "storage.retry.initial_backoff",
                self.storage.retry.initial_backoff,
            ),
            ("storage.retry.max_backoff", self.storage.retry.max_backoff),
            (
                "storage.retry.max_retry_after",
                self.storage.retry.max_retry_after,
            ),
        ] {
            ensure!(
                !duration.is_zero() && now.checked_add(duration).is_some(),
                "{field} must be a positive duration representable as a deadline"
            );
        }
        ensure!(
            self.storage.retry.initial_backoff <= self.storage.retry.max_backoff,
            "storage.retry.initial_backoff must not exceed max_backoff"
        );
        if let Some(native) = self.native_kvm() {
            ensure!(
                native.filesystem > 1 && native.max_output_files > 0,
                "invalid provider.kvm.budget storage, memory or file budget"
            );
            ensure!(
                native::fs_allowance(native, self.build.logsizelimit).is_some(),
                "native KVM filesystem allowance does not cover log and staging metadata"
            );
            ensure!(
                (1..=4).contains(&native.root_overcommit_ratio),
                "provider.kvm.budget.root_overcommit_ratio must be between 1 and 4"
            );
        }
        let gateway_path = validate_https("gateway.url", &self.gateway.url)?;
        ensure!(
            gateway_path.is_empty() || gateway_path == "/",
            "gateway.url must be an HTTPS origin without a path"
        );
        validate_https("oidc.issuer", &self.oidc.issuer)?;
        self.storage.trusted()?;
        if self.vm_type() == VmType::Kube {
            ensure!(
                self.overcommit() == (1.0, 1.0),
                "Kubernetes workers cannot overcommit CPU or memory capacity"
            );
            ensure!(
                self.storage.client_identity_file.is_none(),
                "Kubernetes workers cannot use storage.client_identity_file"
            );
            ensure!(
                self.capacity
                    .as_ref()
                    .is_some_and(|capacity| capacity.cpu_millis.is_some()
                        && capacity.memory.is_some()
                        && capacity.disk.is_some()),
                "Kubernetes requires explicit CPU, memory and disk capacity"
            );
        }
        ensure!(
            self.gateway.cert_file.is_some() == self.gateway.key_file.is_some(),
            "gateway.cert_file and gateway.key_file must be configured together"
        );

        for (field, path) in [
            ("gateway.ca_file", self.gateway.ca_file.as_deref()),
            ("gateway.cert_file", self.gateway.cert_file.as_deref()),
            ("oidc.ca_file", self.oidc.ca_file.as_deref()),
            ("storage.ca_file", self.storage.ca_file.as_deref()),
        ] {
            if let Some(path) = path {
                regular_file(field, path)?;
            }
        }
        for (field, path) in [
            (
                "oidc.client_secret_file",
                Some(self.oidc.client_secret_file.as_path()),
            ),
            ("gateway.key_file", self.gateway.key_file.as_deref()),
            (
                "storage.client_identity_file",
                self.storage.client_identity_file.as_deref(),
            ),
        ] {
            if let Some(path) = path {
                check_private_file(&regular_file(field, path)?)
                    .with_context(|| format!("invalid {field}"))?;
            }
        }
        let root = prospective_directory("build.root_dir", &self.build.root_dir)?;
        let cache = prospective_directory("cache.dir", &self.cache.dir)?;
        ensure!(
            !root.starts_with(&cache) && !cache.starts_with(&root),
            "build.root_dir and cache.dir must be separate, non-overlapping directories"
        );
        Ok(())
    }

    /// Returns storage trust settings that can be passed to a build Pod.
    pub(crate) fn pod_storage(&self) -> Result<(Vec<String>, Option<String>)> {
        let ca = self
            .storage
            .ca_file
            .as_deref()
            .map(fs::read_to_string)
            .transpose()
            .context("reading storage.ca_file")?;
        Ok((self.storage.trusted_origins.clone(), ca))
    }

    /// Build the job transfer client with its own HTTPS trust and optional client identity.
    pub(crate) fn plane(&self) -> Result<WorkerDataPlane> {
        self.plane_with_origins(self.storage.trusted()?)
    }

    pub(crate) fn plane_with_origins(&self, trusted: TrustedOrigins) -> Result<WorkerDataPlane> {
        let mut builder = WorkerDataPlane::builder(trusted).retry(self.storage.retry.policy());
        let ca = self
            .storage
            .ca_file
            .as_deref()
            .map(fs::read)
            .transpose()
            .context("reading storage.ca_file")?;
        if let Some(pem) = &ca {
            builder = builder.ca_pem(pem);
        }
        let identity = self
            .storage
            .client_identity_file
            .as_deref()
            .map(read_private_file)
            .transpose()
            .context("reading storage.client_identity_file")?;
        if let Some(pem) = &identity {
            builder = builder.client_identity_pem(pem);
        }
        builder.build().context("configuring storage TLS")
    }
}

impl Worker {
    fn resolve(&mut self) -> Result<()> {
        let host = rustix::system::uname();
        match env::var("UBS_WORKER_ID") {
            Ok(id) => self.id = id,
            Err(env::VarError::NotPresent) if self.id.is_empty() => {
                self.id = host
                    .nodename()
                    .to_str()
                    .context("hostname is not UTF-8")?
                    .to_owned();
            }
            Err(env::VarError::NotPresent) => {}
            Err(env::VarError::NotUnicode(_)) => bail!("UBS_WORKER_ID must be valid UTF-8"),
        }
        if self.hostarch.is_empty() {
            self.hostarch = host
                .machine()
                .to_str()
                .context("host architecture is not UTF-8")?
                .to_owned();
        }
        Ok(())
    }
}

impl Storage {
    fn trusted(&self) -> Result<TrustedOrigins> {
        TrustedOrigins::new(&self.trusted_origins)
            .context("storage.trusted_origins must contain one or more HTTPS origins")
    }
}

impl Retry {
    fn policy(&self) -> RetryPolicy {
        RetryPolicy {
            max_stalled_attempts: self.max_stalled_attempts,
            initial_backoff: self.initial_backoff,
            max_backoff: self.max_backoff,
            max_retry_after: self.max_retry_after,
        }
    }
}

fn validate_https<'a>(field: &str, raw: &'a str) -> Result<&'a str> {
    let invalid =
        || anyhow!("{field} must be an HTTPS URL without credentials, query, or fragment");
    let rest = raw.strip_prefix("https://").ok_or_else(invalid)?;
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let url = Url::parse(raw).map_err(|_| invalid())?;
    ensure!(
        !authority.is_empty()
            && !authority.contains('@')
            && !raw.contains(['\\', '?', '#'])
            && !raw.chars().any(|ch| ch.is_whitespace() || ch.is_control())
            && url.has_host(),
        invalid()
    );
    Ok(path)
}

fn absolute_path(field: &str, path: &Path) -> Result<()> {
    ensure!(
        path.is_absolute() && !path.components().any(|part| part == Component::ParentDir),
        "{field} must be an absolute path without parent traversal"
    );
    Ok(())
}

// Omitted sections default to None; explicitly setting one requires a real value.
pub(crate) fn optional_section<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

fn regular_file(field: &str, path: &Path) -> Result<Metadata> {
    absolute_path(field, path)?;
    let metadata = fs::metadata(path).with_context(|| format!("reading metadata for {field}"))?;
    ensure!(metadata.is_file(), "{field} must be a regular file");
    Ok(metadata)
}

/// Check permissions on the same file descriptor from which credentials will be read.
pub(crate) fn check_private_file(metadata: &Metadata) -> Result<()> {
    ensure!(metadata.is_file(), "credential file must be a regular file");
    ensure!(
        metadata.permissions().mode() & 0o077 == 0,
        "credential file must not grant group or other permissions"
    );
    Ok(())
}

fn read_private_file(path: &Path) -> Result<Vec<u8>> {
    // A rotated file could have changed type after startup validation. A nonblocking open
    // allows us to validate the opened descriptor without hanging on a replacement FIFO.
    let fd = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let mut file = File::from(fd);
    check_private_file(&file.metadata()?)?;
    let mut contents = Vec::new();
    file.read_to_end(&mut contents)?;
    Ok(contents)
}

fn prospective_directory(field: &str, path: &Path) -> Result<PathBuf> {
    absolute_path(field, path)?;
    for ancestor in path.ancestors() {
        match fs::metadata(ancestor) {
            Ok(metadata) => {
                ensure!(metadata.is_dir(), "{field} must be a directory");
                let parent = ancestor.canonicalize()?;
                let remainder = path.strip_prefix(ancestor)?;
                return Ok(parent.join(remainder));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).with_context(|| format!("validating {field}")),
        }
    }
    bail!("{field} has no existing parent directory")
}

pub(crate) mod size_text {
    use super::*;
    use crate::resources::MIB;
    use schemars::{Schema, SchemaGenerator, json_schema};

    const KIB: u64 = 1 << 10;
    const GIB: u64 = 1 << 30;
    const TIB: u64 = 1 << 40;
    const PATTERN: &str = r"^0*[1-9][0-9]*(B|[KMGT](iB?)?)$";
    pub(super) const SIZE: &str = "use a positive integer with a size unit, such as 512MiB";
    pub(super) const BYTE_RANGE: &str = "size must be a positive integer fitting in u64 bytes";
    pub(super) const ALIGNMENT: &str = "size must be a whole number of MiB";
    pub(super) const MIB_RANGE: &str = "size must fit in u32 MiB";

    fn deserialize_bytes<'de, D: Deserializer<'de>>(de: D) -> Result<u64, D::Error> {
        struct Visitor;

        impl de::Visitor<'_> for Visitor {
            type Value = u64;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a positive size with a binary unit, such as 512MiB")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<u64, E> {
                let (digits, unit) = value.split_at(
                    value
                        .find(|ch: char| !ch.is_ascii_digit())
                        .unwrap_or(value.len()),
                );
                let scale = match unit {
                    "B" => 1,
                    "K" | "Ki" | "KiB" => KIB,
                    "M" | "Mi" | "MiB" => MIB,
                    "G" | "Gi" | "GiB" => GIB,
                    "T" | "Ti" | "TiB" => TIB,
                    _ => return Err(E::custom(SIZE)),
                };
                digits
                    .parse::<u64>()
                    .ok()
                    .and_then(|n| n.checked_mul(scale))
                    .filter(|&n| n > 0)
                    .ok_or_else(|| E::custom(BYTE_RANGE))
            }
        }

        de.deserialize_str(Visitor)
    }

    fn deserialize_mib<'de, D: Deserializer<'de>>(de: D) -> Result<u64, D::Error> {
        deserialize_aligned_bytes(de).map(|bytes| bytes / MIB)
    }

    pub(super) fn deserialize_aligned_bytes<'de, D: Deserializer<'de>>(
        de: D,
    ) -> Result<u64, D::Error> {
        let bytes = deserialize_bytes(de)?;
        if bytes.is_multiple_of(MIB) {
            Ok(bytes)
        } else {
            Err(de::Error::custom(ALIGNMENT))
        }
    }

    fn serialize_bytes<S: Serializer>(bytes: u64, s: S) -> Result<S::Ok, S::Error> {
        let (scale, suffix) = [(TIB, "TiB"), (GIB, "GiB"), (MIB, "MiB"), (KIB, "KiB")]
            .into_iter()
            .find(|&(scale, _)| bytes != 0 && bytes.is_multiple_of(scale))
            .unwrap_or((1, "B"));
        s.collect_str(&format_args!("{}{suffix}", bytes / scale))
    }

    pub(crate) mod bytes_u64 {
        use super::*;

        pub(crate) fn deserialize<'de, D: Deserializer<'de>>(de: D) -> Result<u64, D::Error> {
            deserialize_bytes(de)
        }

        pub(crate) fn serialize<S: Serializer>(value: &u64, s: S) -> Result<S::Ok, S::Error> {
            serialize_bytes(*value, s)
        }
    }

    pub(crate) mod mib_u64 {
        use super::*;

        pub(crate) fn deserialize<'de, D: Deserializer<'de>>(de: D) -> Result<u64, D::Error> {
            deserialize_mib(de)
        }

        pub(crate) fn serialize<S: Serializer>(value: &u64, s: S) -> Result<S::Ok, S::Error> {
            let bytes = value
                .checked_mul(MIB)
                .ok_or_else(|| serde::ser::Error::custom("size does not fit in u64 bytes"))?;
            serialize_bytes(bytes, s)
        }
    }

    pub(super) mod mib_u32 {
        use super::*;

        pub(in crate::config) fn deserialize<'de, D: Deserializer<'de>>(
            de: D,
        ) -> Result<u32, D::Error> {
            u32::try_from(deserialize_mib(de)?).map_err(|_| de::Error::custom(MIB_RANGE))
        }

        pub(in crate::config) fn serialize<S: Serializer>(
            value: &u32,
            s: S,
        ) -> Result<S::Ok, S::Error> {
            serialize_bytes(u64::from(*value) * MIB, s)
        }
    }

    pub(super) fn optional_mib_u64<'de, D: Deserializer<'de>>(
        de: D,
    ) -> Result<Option<u64>, D::Error> {
        #[derive(Deserialize)]
        struct MiB(#[serde(deserialize_with = "deserialize_mib")] u64);

        Ok(Option::<MiB>::deserialize(de)?.map(|MiB(size)| size))
    }

    pub(crate) fn bytes_u64_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "pattern": PATTERN,
            "examples": ["1B", "512MiB", "16GiB"],
            "$comment": "1 to 18446744073709551615 bytes. All suffixes use powers of 1024."
        })
    }

    pub(crate) fn mib_u64_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "pattern": PATTERN,
            "examples": ["1024KiB", "512MiB", "16GiB"],
            "$comment": "1 to 17592186044415 whole MiB. All suffixes use powers of 1024."
        })
    }

    pub(super) fn mib_u32_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "pattern": PATTERN,
            "examples": ["1024KiB", "512MiB", "16GiB"],
            "$comment": "1 to 4294967295 whole MiB. All suffixes use powers of 1024."
        })
    }

    pub(super) fn optional_mib_u64_schema(generator: &mut SchemaGenerator) -> Schema {
        let mut schema = mib_u64_schema(generator);
        schema.insert("type".into(), serde_json::json!(["string", "null"]));
        schema
    }
}

mod duration_text {
    use super::*;

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(de: D) -> Result<Duration, D::Error> {
        struct Visitor;

        impl de::Visitor<'_> for Visitor {
            type Value = Duration;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a duration with units, such as 250ms or 5m")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Duration, E> {
                parse(value).ok_or_else(|| E::custom("invalid duration; use a value such as 30s"))
            }
        }

        de.deserialize_str(Visitor)
    }

    // Schemars uses the same wire representation when emitting default values.
    pub(super) fn serialize<S: Serializer>(duration: &Duration, s: S) -> Result<S::Ok, S::Error> {
        if duration.subsec_nanos() == 0 {
            s.collect_str(&format_args!("{}s", duration.as_secs()))
        } else if duration.subsec_nanos().is_multiple_of(1_000_000) {
            s.collect_str(&format_args!("{}ms", duration.as_millis()))
        } else {
            s.collect_str(&format_args!("{}ns", duration.as_nanos()))
        }
    }

    fn parse(mut input: &str) -> Option<Duration> {
        const SECOND: u128 = 1_000_000_000;
        const MINUTE: u128 = 60 * SECOND;
        const HOUR: u128 = 60 * MINUTE;
        const DAY: u128 = 24 * HOUR;

        input = input.trim();
        if input.is_empty() {
            return None;
        }
        let mut total = 0_u128;
        while !input.is_empty() {
            let (whole, rest) = split_prefix(input, |ch| ch.is_ascii_digit());
            let whole = whole.parse::<u64>().ok()?;
            let (fraction, rest) = if let Some(rest) = rest.strip_prefix('.') {
                let (digits, rest) = split_prefix(rest, |ch| ch.is_ascii_digit());
                if digits.is_empty() {
                    return None;
                }
                (digits, rest)
            } else {
                ("", rest)
            };
            let (unit, rest) = split_prefix(rest.trim_start(), |ch| {
                ch.is_ascii_alphabetic() || ch == 'µ'
            });
            let nanos = match unit {
                "nanos" | "nsec" | "ns" => 1,
                "usec" | "us" | "µs" => 1_000,
                "millis" | "msec" | "ms" => 1_000_000,
                "seconds" | "second" | "secs" | "sec" | "s" => SECOND,
                "minutes" | "minute" | "min" | "mins" | "m" => MINUTE,
                "hours" | "hour" | "hr" | "hrs" | "h" => HOUR,
                "days" | "day" | "d" => DAY,
                "weeks" | "week" | "wk" | "wks" | "w" => 7 * DAY,
                _ => return None,
            };
            let fractional = fraction.bytes().rev().try_fold(0, |acc, digit| {
                let scaled = acc + u128::from(digit - b'0') * nanos;
                scaled.is_multiple_of(10).then_some(scaled / 10)
            })?;
            total = total.checked_add(u128::from(whole) * nanos + fractional)?;
            input = rest.trim_start();
        }
        Some(Duration::new(
            u64::try_from(total / SECOND).ok()?,
            u32::try_from(total % SECOND).ok()?,
        ))
    }

    fn split_prefix(text: &str, mut allowed: impl FnMut(char) -> bool) -> (&str, &str) {
        text.split_at(text.find(|ch| !allowed(ch)).unwrap_or(text.len()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const YAML: &str = r#"
worker: {id: worker-1, pool: default, hostarch: x86_64, shutdown_grace: '1m 250ms'}
gateway: {url: 'https://gateway.example'}
oidc: {issuer: 'https://idp.example/realms/ubs', client_id: worker, client_secret_file: /secret}
storage: {trusted_origins: ['https://storage.example']}
build: {root_dir: /var/lib/ubs-worker/roots}
provider: {kind: kvm, kvm: {vm: {}, budget: {}}}
workloads: {package: {formats: [rpm]}}
cache: {dir: /var/cache/ubs-worker}
"#;

    fn load_test_config(dir: &Path, yaml: &str) -> Result<WorkerConfig> {
        let secret = dir.join("secret");
        fs::write(&secret, b"test-secret")?;
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o600))?;
        let path = dir.join("worker.yaml");
        fs::write(
            &path,
            yaml.replace(
                "client_secret_file: /secret",
                &format!("client_secret_file: {}", secret.display()),
            )
            .replace(
                "/var/lib/ubs-worker/roots",
                &dir.join("roots").display().to_string(),
            )
            .replace(
                "/var/cache/ubs-worker",
                &dir.join("cache").display().to_string(),
            ),
        )?;
        WorkerConfig::load(&path)
    }

    #[test]
    fn duration_units_and_schema_agree() -> Result<()> {
        let config = WorkerConfig::parse(YAML)?;
        assert_eq!(config.worker.shutdown_grace, Duration::from_millis(60_250));
        for invalid in ["250", "'250'", "'1.5ns'", "'18446744073709551616s'"] {
            assert!(
                WorkerConfig::parse(&YAML.replace("'1m 250ms'", invalid)).is_err(),
                "accepted {invalid}"
            );
        }
        let schema = serde_json::to_value(schemars::schema_for!(WorkerConfig))?;
        let worker = &schema["$defs"]["Worker"];
        assert_eq!(worker["additionalProperties"], false);
        assert_eq!(worker["properties"]["shutdown_grace"]["type"], "string");
        assert_eq!(worker["properties"]["shutdown_grace"]["default"], "300s");
        assert_eq!(
            schema["$defs"]["Storage"]["properties"]["trusted_origins"]["minItems"],
            1
        );
        Ok(())
    }

    #[test]
    fn size_units_and_integer_limits() -> Result<()> {
        let size = |value: &str| -> Result<u64> {
            Ok(WorkerConfig::parse(
                &YAML.replace("cache: {", &format!("cache: {{size: {value}, ")),
            )?
            .cache
            .size)
        };
        assert_eq!(size("1B")?, 1);
        for (prefix, scale) in [
            ("K", 1 << 10),
            ("M", 1 << 20),
            ("G", 1 << 30),
            ("T", 1 << 40),
        ] {
            for suffix in ["", "i", "iB"] {
                assert_eq!(size(&format!("16{prefix}{suffix}"))?, 16 * scale);
            }
        }
        assert_eq!(size("500MiB")?, 500 * crate::resources::MIB);
        assert_eq!(size("18446744073709551615B")?, u64::MAX);
        assert_eq!(size("16777215TiB")?, 16777215 << 40);
        for invalid in [
            "512",
            "'512'",
            "0B",
            "00MiB",
            "-1MiB",
            "+1MiB",
            "1.5GiB",
            "1GB",
            "1mib",
            "'1 MiB'",
            "'1MiB '",
            "16777216TiB",
            "18446744073709551616B",
        ] {
            assert!(size(invalid).is_err(), "accepted {invalid}");
        }

        let vm = |value: &str| {
            WorkerConfig::parse(&YAML.replace("vm: {}", &format!("vm: {{memory: {value}}}")))
        };
        assert_eq!(vm("1024KiB")?.vm().memory, 1);
        assert_eq!(vm("1048576B")?.vm().memory, 1);
        assert_eq!(vm("4294967295MiB")?.vm().memory, u32::MAX);
        for invalid in ["1B", "1025KiB", "4294967296MiB"] {
            assert!(vm(invalid).is_err(), "accepted {invalid}");
        }
        let capacity =
            |value: &str| WorkerConfig::parse(&format!("{YAML}\ncapacity: {{disk: {value}}}"));
        let maximum = capacity("17592186044415MiB")?.capacity.unwrap();
        assert_eq!(maximum.disk, Some(u64::MAX / crate::resources::MIB));
        assert_eq!(maximum.memory, None);
        assert!(capacity("17592186044416MiB").is_err());
        Ok(())
    }

    #[test]
    fn size_properties_accept_strings_and_publish_migrated_defaults() -> Result<()> {
        let kube = format!("{KUBE_PROVIDER}    SIZE\n");
        let schema = serde_json::to_value(schemars::schema_for!(WorkerConfig))?;
        let defs = &schema["$defs"];
        let cases = [
            ("Vm", "memory", "2GiB", "", "vm: {}", "vm: {SIZE}"),
            ("Vm", "disk", "16GiB", "", "vm: {}", "vm: {SIZE}"),
            ("Vm", "overhead", "512MiB", "", "vm: {}", "vm: {SIZE}"),
            ("Capacity", "memory", "", "\ncapacity: {SIZE}\n", "", ""),
            ("Capacity", "disk", "", "\ncapacity: {SIZE}\n", "", ""),
            (
                "NativeKvm",
                "input",
                "4GiB",
                "",
                "budget: {}",
                "budget: {SIZE}",
            ),
            (
                "NativeKvm",
                "output",
                "2GiB",
                "",
                "budget: {}",
                "budget: {SIZE}",
            ),
            (
                "NativeKvm",
                "filesystem",
                "1GiB",
                "",
                "budget: {}",
                "budget: {SIZE}",
            ),
            (
                "NativeKvm",
                "guest_reserved",
                "512MiB",
                "",
                "budget: {}",
                "budget: {SIZE}",
            ),
            (
                "Build",
                "logsizelimit",
                "500000000B",
                "",
                "build: {",
                "build: {SIZE, ",
            ),
            ("Cache", "size", "20GiB", "", "cache: {", "cache: {SIZE, "),
            (
                "KubernetesSettings",
                "disk_overhead",
                "4GiB",
                "",
                KVM_PROVIDER,
                kube.as_str(),
            ),
            (
                "KubernetesSettings",
                "input_budget",
                "1GiB",
                "",
                KVM_PROVIDER,
                kube.as_str(),
            ),
            (
                "KubernetesSettings",
                "output_budget",
                "1GiB",
                "",
                KVM_PROVIDER,
                kube.as_str(),
            ),
        ];
        for (section, key, default, extra, from, to) in cases {
            let yaml = format!("{YAML}{extra}");
            let config_with = |setting: &str| {
                if from.is_empty() {
                    yaml.replace("SIZE", setting)
                } else {
                    yaml.replace(from, &to.replace("SIZE", setting))
                }
            };
            let property = &defs[section]["properties"][key];
            assert!(
                property["pattern"].is_string(),
                "{section}.{key}: {property}"
            );
            let ty = &property["type"];
            if section == "Capacity" {
                assert_eq!(*ty, serde_json::json!(["string", "null"]));
            } else {
                assert_eq!(ty, "string");
                assert_eq!(property["default"], default, "{section}.{key}");
                WorkerConfig::parse(&config_with(&format!("{key}: {default}")))?;
            }
            for size in ["16G", "16Gi", "16GiB", "512M", "512Mi", "500MiB"] {
                WorkerConfig::parse(&config_with(&format!("{key}: {size}")))?;
            }
            assert!(
                WorkerConfig::parse(&config_with(&format!("{key}: 512"))).is_err(),
                "{section}.{key}"
            );

            let old_unit = match section {
                "NativeKvm" | "KubernetesSettings" => "mib",
                _ => continue,
            };
            let old_key = format!("{key}_{old_unit}");
            assert!(defs[section]["properties"].get(&old_key).is_none());
            assert!(WorkerConfig::parse(&config_with(&format!("{old_key}: 512MiB"))).is_err());
        }
        Ok(())
    }

    #[test]
    fn unknown_fields_and_duplicate_keys_are_rejected_without_echoing_input() {
        let duplicate = YAML.replace("id: worker-1", "id: worker-1, id: second");
        let error = WorkerConfig::parse(&duplicate).unwrap_err();
        assert!(
            error.to_string().contains("duplicate mapping key"),
            "{error}"
        );

        let unknown = YAML.replace(
            "id: worker-1",
            "id: worker-1, client_secret: RECOGNIZABLE_SECRET",
        );
        let error = WorkerConfig::parse(&unknown).unwrap_err();
        assert!(!format!("{error:#}").contains("RECOGNIZABLE_SECRET"));
    }

    #[test]
    fn startup_rejects_unsupported_backends_without_echoing_the_value() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("worker.yaml");
        for unsupported in ["chroot", "lxc", "qemu", "RECOGNIZABLE_SECRET"] {
            fs::write(
                &path,
                YAML.replace("kind: kvm", &format!("kind: {unsupported}")),
            )?;
            let error = format!("{:#}", WorkerConfig::load(&path).unwrap_err());
            assert!(error.contains("at line 7, column "), "{error}");
            assert!(
                error.contains("expected one of: kvm, podman, kubernetes"),
                "{error}"
            );
            assert!(!error.contains(unsupported), "{error}");
        }

        let aliased = YAML
            .replace("pool: default", "pool: &backend chroot")
            .replace("kind: kvm", "kind: *backend");
        fs::write(&path, aliased)?;
        let error = format!("{:#}", WorkerConfig::load(&path).unwrap_err());
        assert!(
            error.contains("expected one of: kvm, podman, kubernetes"),
            "{error}"
        );
        assert!(!error.contains("chroot"), "{error}");
        Ok(())
    }

    #[test]
    fn provider_requires_exactly_one_matching_section() -> Result<()> {
        for invalid in [
            "provider: {kind: kvm}",
            "provider: {kind: podman, kvm: {vm: {}, budget: {}}}",
            "provider: {kind: kvm, kvm: {vm: {}, budget: {}}, podman: {userns_size: 65536}}",
        ] {
            let config = WorkerConfig::parse(&YAML.replace(KVM_PROVIDER, invalid))?;
            assert!(
                config
                    .validate()
                    .unwrap_err()
                    .to_string()
                    .contains("exactly one settings section"),
                "{invalid}"
            );
        }
        for invalid in [
            "provider: {kind: kvm, kvm: {vm: {}}}",
            "provider: {kind: kvm, kvm: {vm: {}, budget: {}}, podman: null}",
        ] {
            assert!(WorkerConfig::parse(&YAML.replace(KVM_PROVIDER, invalid)).is_err());
        }
        Ok(())
    }

    const KVM_PROVIDER: &str = "provider: {kind: kvm, kvm: {vm: {}, budget: {}}}";
    const PACKAGE_WORKLOAD: &str = "workloads: {package: {formats: [rpm]}}";
    const PODMAN_PROVIDER: &str = "provider: {kind: podman, podman: {userns_size: 65536}}";

    #[test]
    fn podman_uses_build_root_and_rejects_legacy_volume_settings() -> Result<()> {
        let yaml = YAML.replace(KVM_PROVIDER, PODMAN_PROVIDER);
        let config = WorkerConfig::parse(&yaml)?;
        assert_eq!(config.disk_pressure_path(), config.build.root_dir);
        for volume in ["root", "input", "output", "tmp"] {
            let old = yaml.replace(
                "userns_size: 65536",
                &format!("userns_size: 65536, {volume}: {{bytes: 1GiB, inodes: 1000}}"),
            );
            assert!(WorkerConfig::parse(&old).is_err(), "{volume} was accepted");
        }
        Ok(())
    }

    const KUBE_PROVIDER: &str = r#"provider:
  kind: kubernetes
  kubernetes:
    namespace: ubs-builds
    owner: worker-1
    apparmor_profile: ubs-pod-build
    storage_ip: 192.0.2.1
    storage_hostname: storage.example
    node_selector: {ubs.io.node-restriction.kubernetes.io/build: 'true'}
"#;

    #[test]
    fn local_capacity_overcommit_validates_ratios() -> Result<()> {
        let dir = tempfile::tempdir()?;
        assert_eq!(load_test_config(dir.path(), YAML)?.overcommit(), (1.0, 1.0));
        for (settings, expected) in [
            ("", (1.0, 1.0)),
            (
                "cpu_overcommit_ratio: 1, memory_overcommit_ratio: 1",
                (1.0, 1.0),
            ),
            (
                "cpu_overcommit_ratio: 2.5, memory_overcommit_ratio: 1.5",
                (2.5, 1.5),
            ),
            (
                "cpu_overcommit_ratio: 4, memory_overcommit_ratio: 2",
                (4.0, 2.0),
            ),
        ] {
            let yaml = format!("{YAML}\ncapacity: {{{settings}}}\n");
            assert_eq!(load_test_config(dir.path(), &yaml)?.overcommit(), expected);
        }
        for (field, max, above) in [
            ("cpu_overcommit_ratio", 4, "4.01"),
            ("memory_overcommit_ratio", 2, "2.01"),
        ] {
            for invalid in ["0", "-1", "0.5", ".nan", ".inf", above] {
                let yaml = format!("{YAML}\ncapacity: {{{field}: {invalid}}}\n");
                let error = load_test_config(dir.path(), &yaml).unwrap_err();
                assert_eq!(
                    error.to_string(),
                    format!("capacity.{field} must be between 1 and {max}"),
                    "{invalid}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn kube_uses_runtime_class_presence_and_rejects_legacy_fields() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let image = format!("registry.example/worker@sha256:{}", "a".repeat(64));
        let yaml = YAML.replace(KVM_PROVIDER, KUBE_PROVIDER).replace(
            "formats: [rpm]",
            &format!("formats: [rpm], images: {{rpm: '{image}'}}"),
        ) + "\ncapacity: {cpu_millis: 4000, memory: 8GiB, disk: 32GiB}\n";
        let with_setting = |setting: &str| {
            yaml.replace(
                "    owner: worker-1",
                &format!("    owner: worker-1\n    {setting}"),
            )
        };
        let userns = load_test_config(dir.path(), &yaml)?;
        for field in ["cpu_overcommit_ratio", "memory_overcommit_ratio"] {
            let unit_ratio = yaml.replace("capacity: {", &format!("capacity: {{{field}: 1, "));
            load_test_config(dir.path(), &unit_ratio)?;
            let overcommitted = yaml.replace("capacity: {", &format!("capacity: {{{field}: 1.5, "));
            assert_eq!(
                load_test_config(dir.path(), &overcommitted)
                    .unwrap_err()
                    .to_string(),
                "Kubernetes workers cannot overcommit CPU or memory capacity"
            );
        }
        let kube = userns.kubernetes().context("missing Kubernetes settings")?;
        assert!(!kube.is_kata());
        assert_eq!(kube.input_bytes(), 1024 * crate::resources::MIB);
        assert_eq!(kube.output_bytes(), 1024 * crate::resources::MIB);
        assert_eq!(kube.disk_overhead_bytes(), 6144 * crate::resources::MIB);
        let kata = load_test_config(dir.path(), &with_setting("runtime_class: kata-custom"))?;
        assert!(
            kata.kubernetes()
                .is_some_and(crate::kube::Kubernetes::is_kata)
        );
        let larger = load_test_config(dir.path(), &with_setting("input_budget: 2GiB"))?;
        assert_eq!(
            larger
                .kubernetes()
                .context("missing larger Kubernetes budget")?
                .input_bytes(),
            2048 * crate::resources::MIB
        );
        for invalid in [
            "runtime_class: ''",
            "runtime_class: Kata",
            "runtime_class: kata.example",
            "runtime_class: -kata",
            "runtime_class: null",
            "input_budget: 8796093022207MiB",
        ] {
            assert!(
                load_test_config(dir.path(), &with_setting(invalid)).is_err(),
                "{invalid}"
            );
        }
        let schema = serde_json::to_value(schemars::schema_for!(WorkerConfig))?;
        let settings = &schema["$defs"]["KubernetesSettings"];
        assert_eq!(settings["properties"]["runtime_class"]["type"], "string");
        assert!(
            !settings["required"]
                .as_array()
                .context("missing Kubernetes required fields")?
                .contains(&serde_json::json!("runtime_class"))
        );
        for (field, value) in [
            ("mode", "userns"),
            ("volume", "{}"),
            ("image", "registry.example/worker"),
        ] {
            assert!(settings["properties"].get(field).is_none());
            assert!(WorkerConfig::parse(&with_setting(&format!("{field}: {value}"))).is_err());
        }
        Ok(())
    }

    #[test]
    fn yocto_loads_inline_without_enabling_package_execution() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let digest = "a".repeat(64);
        let manifest =
            format!("manifest: /var/lib/ubs-yocto/scarthgap.json, digest: sha256:{digest}");
        let podman_image = "image: localhost/ubs-yocto-scarthgap";
        for (provider, image) in [
            (KVM_PROVIDER, manifest.as_str()),
            (PODMAN_PROVIDER, podman_image),
        ] {
            let workload = format!(
                "workloads: {{yocto: {{workspace_dir: /workspace, cache_dir: /yocto-cache, \
                 cachestore_url: https://cache.example, trusted_origins: [https://source.example], \
                 executors: {{scarthgap: {{{image}}}}}}}}}",
            );
            let yaml = YAML
                .replace(KVM_PROVIDER, provider)
                .replace(PACKAGE_WORKLOAD, &workload);
            let config = load_test_config(dir.path(), &yaml)?;
            assert!(config.yocto().is_some());
            assert!(config.package().is_none());
            assert!(config.native_kvm().is_none());
            for invalid in [
                yaml.replace("/yocto-cache", "/workspace/cache"),
                yaml.replace("yocto: {", "yocto: {profile: /yocto.yaml, "),
                yaml.replace("yocto: {", "yocto: {version: 1, "),
                yaml.replace("yocto: {", "yocto: {vm: {}, "),
                yaml.replace("scarthgap: {", "scarthgap: {podman_certified: true, "),
                yaml.replace(
                    image,
                    if provider == KVM_PROVIDER {
                        podman_image
                    } else {
                        &manifest
                    },
                ),
            ] {
                assert!(load_test_config(dir.path(), &invalid).is_err(), "{invalid}");
            }
            if let Some(podman) = config.podman() {
                assert_eq!(podman.userns_size, 65_536);
                let invalid = yaml.replace(
                    podman_image,
                    &format!("{podman_image}, digest: sha256:{digest}"),
                );
                assert!(load_test_config(dir.path(), &invalid).is_err());
            } else {
                for invalid in [
                    yaml.replace(&digest, "not-a-digest"),
                    yaml.replace("/var/lib/ubs-yocto/scarthgap.json", "relative.json"),
                    yaml.replace(&format!(", digest: sha256:{digest}"), ""),
                ] {
                    assert!(load_test_config(dir.path(), &invalid).is_err(), "{invalid}");
                }
            }
        }
        Ok(())
    }

    #[test]
    fn inline_package_settings_control_formats_and_signing() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let yaml = YAML.replace("formats: [rpm]", "formats: [rpm, deb], pesign: true");
        let config = load_test_config(dir.path(), &yaml)?;
        assert!(config.package().is_some_and(PackageSettings::pesign));
        assert!(config.admits_package(PackageFormat::Rpm));
        assert!(config.admits_package(PackageFormat::Deb));
        assert!(!config.admits_package(PackageFormat::Apk));
        assert_eq!(config.disk_watermarks(), (75, 85));

        let conflicting = yaml.replace(
            "workloads: {package:",
            "workloads: {yocto: {workspace_dir: /workspace, cache_dir: /cache, \
             trusted_origins: [https://source.example], cachestore_url: https://cache.example, \
             executors: {}}, package:",
        );
        let error = load_test_config(dir.path(), &conflicting).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("exactly one of package or yocto"),
            "{error:#}"
        );

        for formats in ["[]", "[rpm, rpm]", "[deb]"] {
            let invalid = yaml.replace("[rpm, deb]", formats);
            assert!(load_test_config(dir.path(), &invalid).is_err(), "{formats}");
        }
        for key in ["profile: /package.yaml", "signs: true", "version: 1"] {
            let invalid = yaml.replace("package: {", &format!("package: {{{key}, "));
            assert!(WorkerConfig::parse(&invalid).is_err(), "{key}");
        }
        Ok(())
    }

    #[test]
    fn schema_describes_inline_workload_fields() -> Result<()> {
        let schema = serde_json::to_value(crate::schema())?;
        let defs = &schema["$defs"];
        let package = &defs["PackageSettings"];
        assert_eq!(package["additionalProperties"], false);
        assert!(package["properties"]["images"].is_object());
        assert!(package["properties"]["profile"].is_null());
        let images = &defs["PackageImages"];
        assert_eq!(images["additionalProperties"], false);
        for format in ["rpm", "deb", "arch", "apk"] {
            assert!(images["properties"][format].is_object());
        }
        let yocto = &defs["Settings"];
        assert_eq!(yocto["additionalProperties"], false);
        for field in ["workspace_dir", "cache_dir", "executors"] {
            assert!(yocto["properties"][field].is_object());
        }
        for removed in ["profile", "version", "vm"] {
            assert!(yocto["properties"][removed].is_null(), "{removed}");
        }
        Ok(())
    }

    #[test]
    fn native_kvm_validates_backend_and_budget_boundaries() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let secret = dir.path().join("secret");
        fs::write(&secret, b"test-secret")?;
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o600))?;
        let prepare = |yaml: &str| -> Result<WorkerConfig> {
            let mut config = WorkerConfig::parse(yaml)?;
            config.oidc.client_secret_file = secret.clone();
            config.build.root_dir = dir.path().join("roots");
            config.cache.dir = dir.path().join("cache");
            Ok(config)
        };

        // Invalid budgets and disk pressure settings are rejected.
        for bad in [
            "filesystem: 1MiB",
            "max_output_files: 0",
            "max_output_files: 4294967295",
            "root_overcommit_ratio: 0",
            "root_overcommit_ratio: 5",
        ] {
            let yaml = YAML.replace("budget: {}", &format!("budget: {{{bad}}}"));
            assert!(prepare(&yaml)?.validate().is_err(), "accepted {bad}");
        }
        for bad in [
            "disk_low_percent: 0",
            "disk_high_percent: 0, disk_low_percent: 1",
            "disk_high_percent: 100",
            "disk_high_percent: 75",
            "disk_high_percent: 74",
        ] {
            let yaml = YAML.replace("kind: kvm", &format!("kind: kvm, {bad}"));
            assert!(prepare(&yaml)?.validate().is_err(), "accepted {bad}");
        }

        // Exact fs_allowance boundary: reservation - logsizelimit - (max_output_files * 4096 + 2 MiB) == 1 MiB.
        let mib = crate::resources::MIB;
        let max_files = 16u32;
        let fs_mib = 10u32;
        let exact_log = u64::from(fs_mib) * mib - (u64::from(max_files) * 4096 + 2 * mib) - mib;
        let base_yaml = YAML
            .replace("build: {", &format!("build: {{logsizelimit: {exact_log}B, "))
            .replace("kind: kvm", "kind: kvm, disk_low_percent: 98, disk_high_percent: 99")
            .replace(
                "budget: {}",
                &format!("budget: {{root_overcommit_ratio: 4, filesystem: {fs_mib}MiB, max_output_files: {max_files}}}"),
            );
        prepare(&base_yaml)?.validate()?;

        // One byte more log leaves 1 MiB - 1 B, which must fail.
        let over_yaml = base_yaml.replace(
            &format!("logsizelimit: {exact_log}B"),
            &format!("logsizelimit: {}B", exact_log + 1),
        );
        assert!(
            prepare(&over_yaml)?
                .validate()
                .unwrap_err()
                .to_string()
                .contains("filesystem allowance")
        );
        Ok(())
    }

    #[test]
    fn retired_settings_report_migration_errors_without_echoing_input() {
        for (from, to, retired) in [
            ("build:", "rollout: RECOGNIZABLE_VALUE\nbuild:", "rollout"),
            (
                "build: {",
                "build: {obs_build: RECOGNIZABLE_VALUE, ",
                "build.obs_build",
            ),
            (
                "vm: {}",
                "vm: {swap: RECOGNIZABLE_VALUE}",
                "provider.kvm.vm.swap",
            ),
            (
                "vm: {}",
                "vm: {filesystem: RECOGNIZABLE_VALUE}",
                "provider.kvm.vm.filesystem",
            ),
            (
                "worker: {",
                "worker: {threads: RECOGNIZABLE_VALUE, ",
                "worker.threads",
            ),
        ] {
            let error = WorkerConfig::parse(&YAML.replace(from, to))
                .unwrap_err()
                .to_string();
            assert!(error.contains(&format!("{retired} was removed")), "{error}");
            assert!(!error.contains("RECOGNIZABLE_VALUE"), "{error}");
        }
        for field in [
            "policy",
            "trusted_pool",
            "runner",
            "fallback_kernel",
            "fallback_initrd",
            "bundle",
            "public_key",
            "verified_manifest_sha256",
            "fallback",
            "public_key_file",
        ] {
            let yaml = YAML.replace(
                "budget: {}",
                &format!("budget: {{{field}: RECOGNIZABLE_VALUE}}"),
            );
            let error = WorkerConfig::parse(&yaml).unwrap_err().to_string();
            assert!(
                error.contains(&format!("provider.kvm.budget.{field} was removed"))
                    && error.contains("frozen VM-install inputs"),
                "{field}: {error}"
            );
            assert!(!error.contains("RECOGNIZABLE_VALUE"));
        }
    }

    #[test]
    fn startup_rejects_reserved_workload_labels() -> Result<()> {
        for label in [
            "native-kvm-rpm-v1",
            "native-kvm-deb-v1",
            "native-kvm-arch-v1",
            "native-kvm-apk-v1",
            "native-rpm",
            "pesign-followup-v1",
            "yocto",
        ] {
            let config = WorkerConfig::parse(&YAML.replace(
                "pool: default",
                &format!("pool: default, capabilities: [{label}]"),
            ))?;
            assert!(
                config
                    .validate()
                    .unwrap_err()
                    .to_string()
                    .contains(&format!(
                        "worker.capabilities contains reserved workload label {label}"
                    )),
                "{label}"
            );
        }
        Ok(())
    }

    #[test]
    fn startup_rejects_bad_tls_origins_and_incomplete_mtls() -> Result<()> {
        let mut config = WorkerConfig::parse(YAML)?;
        config.storage.trusted_origins[0] = "https://storage.example/path".to_owned();
        assert!(
            config
                .validate()
                .unwrap_err()
                .to_string()
                .contains("storage.trusted_origins")
        );
        config.storage.trusted_origins[0] = "https://storage.example".to_owned();
        config.gateway.cert_file = Some("/configured.crt".into());
        assert!(
            config
                .validate()
                .unwrap_err()
                .to_string()
                .contains("configured together")
        );
        config.gateway.url = "https://secret@gateway.example".to_owned();
        let error = config.validate().unwrap_err().to_string();
        assert!(error.contains("gateway.url"));
        assert!(!error.contains("secret@"));
        Ok(())
    }

    #[test]
    fn startup_enforces_private_secret_and_disjoint_directories() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut config = WorkerConfig::parse(YAML)?;
        let secret = dir.path().join("secret");
        fs::write(&secret, b"test-secret")?;
        config.oidc.client_secret_file = secret.clone();
        config.build.root_dir = dir.path().join("roots");
        config.cache.dir = dir.path().join("cache");

        for mode in [0o640, 0o620, 0o610, 0o604, 0o602, 0o601] {
            fs::set_permissions(&secret, fs::Permissions::from_mode(mode))?;
            let error = config.validate().unwrap_err();
            assert!(
                format!("{error:#}").contains("must not grant group or other permissions"),
                "unexpected error for mode {mode:04o}: {error:#}"
            );
        }
        for mode in [0o400, 0o600] {
            fs::set_permissions(&secret, fs::Permissions::from_mode(mode))?;
            config
                .validate()
                .with_context(|| format!("rejected mode {mode:04o}"))?;
        }
        config.plane()?;

        fs::create_dir(&config.build.root_dir)?;
        std::os::unix::fs::symlink(&config.build.root_dir, dir.path().join("alias"))?;
        config.cache.dir = dir.path().join("alias/cache");
        assert!(
            config
                .validate()
                .unwrap_err()
                .to_string()
                .contains("non-overlapping")
        );
        Ok(())
    }
}
