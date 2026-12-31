//! Worker YAML and startup validation.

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
use ubs_proto::recipe_check::RecipeCheckFormat;
use ubs_storage_client::worker::{RetryPolicy, TrustedOrigins, WorkerDataPlane};
use url::Url;

use crate::{
    executor::{VmType, native, pesign},
    hostinfo,
};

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
    pub(crate) kubernetes: Option<crate::kube::Kubernetes>,
    /// Protected JSON record of real failed/enabled, skipped, and passed/enabled
    /// worker acceptance runs for one immutable native profile (§8, RFC-0009).
    pub(crate) recipe_check_acceptance: Option<PathBuf>,
    pub(crate) yocto: Option<crate::yocto::Settings>,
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
    /// Build disk capacity, including executor overhead.
    #[serde(default, deserialize_with = "size_text::optional_mib_u64")]
    #[schemars(schema_with = "size_text::optional_mib_u64_schema")]
    pub(crate) disk: Option<u64>,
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
    /// mTLS private key; must have mode 0600.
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
    /// Client credentials secret; must have mode 0600.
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
    /// Combined mTLS certificate and private key PEM; must have mode 0600.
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
    pub(crate) vm_type: VmType,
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
    #[serde(default)]
    pub(crate) vm: Vm,
    /// Required for non-Yocto KVM workers; uses project-supplied boot inputs.
    pub(crate) native_kvm: Option<NativeKvm>,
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
    /// Guest system memory reserved in addition to `build.vm.overhead`.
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
    /// Pause new builds at or above this percentage of host filesystem usage.
    #[serde(default = "default_native_disk_high_percent")]
    #[schemars(range(min = 2, max = 99))]
    pub(crate) disk_high_percent: u8,
    /// Resume new builds at or below this percentage; must be below `disk_high_percent`.
    #[serde(default = "default_native_disk_low_percent")]
    #[schemars(range(min = 1, max = 98))]
    pub(crate) disk_low_percent: u8,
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

const fn default_native_disk_high_percent() -> u8 {
    85
}

const fn default_native_disk_low_percent() -> u8 {
    75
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
        Self {
            memory: 2048,
            disk: 16 * 1024,
            overhead: 512,
        }
    }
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
        Ok(config)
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
                } if field == "obs_build" && expected.contains(&"vm_type") => Cow::Borrowed(
                    "build.obs_build was removed; remove it and configure build.native_kvm or kubernetes.native for package builds",
                ),
                serde_saphyr::Error::SerdeUnknownField {
                    field, expected, ..
                } if matches!(field.as_str(), "swap" | "filesystem")
                    && expected.contains(&"overhead") =>
                {
                    Cow::Owned(format!(
                        "build.vm.{field} was removed; delete this setting (native builds do not use a swap result device)"
                    ))
                }
                serde_saphyr::Error::SerdeUnknownField {
                    field, expected, ..
                } if field == "threads" && expected.contains(&"hostarch") => Cow::Borrowed(
                    "worker.threads was removed; remove it and use worker.jobs to size builds",
                ),
                serde_saphyr::Error::SerdeUnknownField {
                    field, expected, ..
                } if field == "runtime_class" && expected.contains(&"storage_hostname") => {
                    Cow::Borrowed(
                        "kubernetes.runtime_class was removed; select the runtime in kubernetes.native.runtime",
                    )
                }
                serde_saphyr::Error::SerdeMissingField {
                    field: "native", ..
                } => Cow::Borrowed("Kubernetes package workers require kubernetes.native"),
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
                        "build.native_kvm.{field} was removed; remove it and provide kernel-obs-build in the project's frozen VM-install inputs"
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
        if let Some(path) = &self.recipe_check_acceptance {
            absolute_path("recipe_check_acceptance", path)?;
        }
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
        ensure!(
            !self.worker.capabilities.iter().any(|label| {
                native::reserved_capability(label) || label == crate::kube::NATIVE_CAPABILITY
            }),
            "worker.capabilities must not override verified native execution capabilities"
        );
        ensure!(
            !self
                .worker
                .capabilities
                .iter()
                .any(|label| label == pesign::CAPABILITY),
            "worker.capabilities must not override the automatic pesign followup capability"
        );
        ensure!(
            !self
                .worker
                .capabilities
                .iter()
                .any(|label| label == ubs_proto::YOCTO_CAPABILITY),
            "worker.capabilities must not override the probed yocto capability"
        );
        ensure!(
            !self
                .worker
                .capabilities
                .iter()
                .any(|label| RecipeCheckFormat::from_capability(label).is_some()),
            "worker.capabilities must not override verified recipe check capabilities"
        );
        if let Some(yocto) = &self.yocto {
            ensure!(
                matches!(self.build.vm_type, VmType::Podman | VmType::Kvm)
                    && self.kubernetes.is_none()
                    && self.build.native_kvm.is_none(),
                "yocto requires a dedicated KVM or rootless Podman worker"
            );
            yocto.validate(self.build.vm_type)?;
        } else {
            ensure!(
                self.build.vm_type != VmType::Podman,
                "build.vm_type: podman is only supported for Yocto; use native KVM or Kubernetes for package builds"
            );
        }
        if let Some(capacity) = &self.capacity {
            ensure!(
                capacity.cpu_millis != Some(0),
                "capacity.cpu_millis must be positive"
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
        if self.build.vm_type == VmType::Kvm && self.yocto.is_none() {
            ensure!(
                self.build.native_kvm.is_some(),
                "KVM package workers require build.native_kvm (use {{}} for defaults)"
            );
        }
        if let Some(native) = &self.build.native_kvm {
            ensure!(
                self.build.vm_type == VmType::Kvm,
                "build.native_kvm requires build.vm_type: kvm"
            );
            ensure!(
                native.filesystem > 1 && native.max_output_files > 0,
                "invalid build.native_kvm storage, memory or file budget"
            );
            ensure!(
                native::fs_allowance(native, self.build.logsizelimit).is_some(),
                "native KVM filesystem allowance does not cover log and staging metadata"
            );
            ensure!(
                (1..=4).contains(&native.root_overcommit_ratio),
                "build.native_kvm.root_overcommit_ratio must be between 1 and 4"
            );
            ensure!(
                native.disk_low_percent > 0
                    && native.disk_low_percent < native.disk_high_percent
                    && native.disk_high_percent < 100,
                "build.native_kvm requires 0 < disk_low_percent < disk_high_percent < 100"
            );
        }
        let gateway_path = validate_https("gateway.url", &self.gateway.url)?;
        ensure!(
            gateway_path.is_empty() || gateway_path == "/",
            "gateway.url must be an HTTPS origin without a path"
        );
        validate_https("oidc.issuer", &self.oidc.issuer)?;
        self.storage.trusted()?;
        match (&self.kubernetes, self.build.vm_type) {
            (Some(kube), VmType::Kube) => {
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
                kube.validate(&self.storage.trusted_origins)?;
            }
            (None, VmType::Kube) => bail!("Kubernetes workers require a kubernetes section"),
            (Some(_), _) => bail!("the kubernetes section requires build.vm_type: kube"),
            (None, _) => {}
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
        metadata.permissions().mode() & 0o7777 == 0o600,
        "credential file must have mode 0600"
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
        let bytes = deserialize_bytes(de)?;
        if bytes.is_multiple_of(MIB) {
            Ok(bytes / MIB)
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
build: {root_dir: /var/lib/ubs-worker/roots, vm_type: kvm, native_kvm: {}}
cache: {dir: /var/cache/ubs-worker}
"#;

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
            WorkerConfig::parse(&YAML.replace(
                "native_kvm: {}",
                &format!("native_kvm: {{}}, vm: {{memory: {value}}}"),
            ))
        };
        assert_eq!(vm("1024KiB")?.build.vm.memory, 1);
        assert_eq!(vm("1048576B")?.build.vm.memory, 1);
        assert_eq!(vm("4294967295MiB")?.build.vm.memory, u32::MAX);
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
        let kube = r#"
kubernetes:
  namespace: ubs-build-native
  owner: worker-1
  image: registry.example/worker
  storage_ip: 192.0.2.1
  storage_hostname: storage.example
  node_selector: {}
  native:
    {runtime: kata, profile_digest: test, node_name: node, node_uid: uid, broker_url: 'https://example',
     ca: /ca, identity: /identity, cpu_request_millis: 1, cpu_limit_millis: 1,
     memory_bytes: 1, input_bytes: 1, output_bytes: 1, preflight_bytes: 1, geometry: {}}
"#;
        let yocto = r#"
yocto:
  workspace_dir: /workspaces
  cache_dir: /cache
  cachestore_url: https://cache.example
  trusted_origins: ['https://source.example']
  executors: {}
"#;
        let schema = serde_json::to_value(schemars::schema_for!(WorkerConfig))?;
        let defs = &schema["$defs"];
        let cases = [
            (
                "Vm",
                "memory",
                "2GiB",
                "",
                "native_kvm: {}",
                "native_kvm: {}, vm: {SIZE}",
            ),
            (
                "Vm",
                "disk",
                "16GiB",
                "",
                "native_kvm: {}",
                "native_kvm: {}, vm: {SIZE}",
            ),
            (
                "Vm",
                "overhead",
                "512MiB",
                "",
                "native_kvm: {}",
                "native_kvm: {}, vm: {SIZE}",
            ),
            ("Capacity", "memory", "", "\ncapacity: {SIZE}\n", "", ""),
            ("Capacity", "disk", "", "\ncapacity: {SIZE}\n", "", ""),
            (
                "NativeKvm",
                "input",
                "4GiB",
                "",
                "native_kvm: {}",
                "native_kvm: {SIZE}",
            ),
            (
                "NativeKvm",
                "output",
                "2GiB",
                "",
                "native_kvm: {}",
                "native_kvm: {SIZE}",
            ),
            (
                "NativeKvm",
                "filesystem",
                "1GiB",
                "",
                "native_kvm: {}",
                "native_kvm: {SIZE}",
            ),
            (
                "NativeKvm",
                "guest_reserved",
                "512MiB",
                "",
                "native_kvm: {}",
                "native_kvm: {SIZE}",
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
                "Kubernetes",
                "disk_overhead",
                "4GiB",
                kube,
                "  node_selector:",
                "  SIZE\n  node_selector:",
            ),
            (
                "Settings",
                "disk_reserve",
                "8GiB",
                yocto,
                "  workspace_dir:",
                "  SIZE\n  workspace_dir:",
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
                "NativeKvm" | "Kubernetes" => "mib",
                "Settings" => "bytes",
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
                YAML.replace("vm_type: kvm", &format!("vm_type: {unsupported}")),
            )?;
            let error = format!("{:#}", WorkerConfig::load(&path).unwrap_err());
            assert!(error.contains("at line 6, column "), "{error}");
            assert!(
                error.contains("expected one of: kvm, podman, kube"),
                "{error}"
            );
            assert!(!error.contains(unsupported), "{error}");
        }

        let aliased = YAML
            .replace("pool: default", "pool: &backend chroot")
            .replace("vm_type: kvm", "vm_type: *backend");
        fs::write(&path, aliased)?;
        let error = format!("{:#}", WorkerConfig::load(&path).unwrap_err());
        assert!(
            error.contains("expected one of: kvm, podman, kube"),
            "{error}"
        );
        assert!(!error.contains("chroot"), "{error}");
        Ok(())
    }

    #[test]
    fn package_workers_cannot_fall_back_to_legacy_backends() -> Result<()> {
        let kvm = WorkerConfig::parse(&YAML.replace(", native_kvm: {}", ""))?;
        assert!(
            kvm.validate()
                .unwrap_err()
                .to_string()
                .contains("require build.native_kvm")
        );
        let podman =
            WorkerConfig::parse(&YAML.replace("vm_type: kvm, native_kvm: {}", "vm_type: podman"))?;
        assert!(
            podman
                .validate()
                .unwrap_err()
                .to_string()
                .contains("only supported for Yocto")
        );
        Ok(())
    }

    #[test]
    fn kubernetes_requires_native_settings() {
        let yaml = format!(
            r#"{}
kubernetes:
  namespace: ubs-build-native
  owner: worker-1
  image: registry.example/worker@sha256:{:0>64}
  storage_ip: 192.0.2.1
  storage_hostname: storage.example
  node_selector: {{}}
"#,
            YAML.replace("vm_type: kvm, native_kvm: {}", "vm_type: kube"),
            "a",
        );
        let error = WorkerConfig::parse(&yaml).unwrap_err().to_string();
        assert!(error.contains("require kubernetes.native"), "{error}");
        let error = WorkerConfig::parse(&format!("{yaml}  runtime_class: RECOGNIZABLE_VALUE"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("kubernetes.native.runtime"), "{error}");
        assert!(!error.contains("RECOGNIZABLE_VALUE"), "{error}");
    }

    #[test]
    fn dedicated_yocto_workers_do_not_require_native_kvm() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let secret = dir.path().join("secret");
        fs::write(&secret, b"test-secret")?;
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o600))?;
        for (backend, image) in [
            ("kvm", "manifest: /var/lib/ubs-yocto/scarthgap.json"),
            ("podman", "image: localhost/ubs-yocto-scarthgap"),
        ] {
            let yaml = format!(
                r#"{}
yocto:
  workspace_dir: /var/lib/ubs-yocto/workspaces
  cache_dir: /var/lib/ubs-yocto/cache
  cachestore_url: https://cache.example
  trusted_origins: ['https://source.example']
  executors:
    scarthgap:
      digest: sha256:{:0>64}
      {image}
"#,
                YAML.replace(
                    "vm_type: kvm, native_kvm: {}",
                    &format!("vm_type: {backend}")
                ),
                "a",
            );
            let mut config = WorkerConfig::parse(&yaml)?;
            config.oidc.client_secret_file = secret.clone();
            config.build.root_dir = dir.path().join("roots");
            config.cache.dir = dir.path().join("cache");
            config.validate()?;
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

        // Non-KVM with native_kvm is rejected.
        let non_kvm = YAML.replace("vm_type: kvm", "vm_type: kube");
        assert!(
            prepare(&non_kvm)?
                .validate()
                .unwrap_err()
                .to_string()
                .contains("build.vm_type: kvm")
        );

        // Invalid budgets and disk pressure settings are rejected.
        for bad in [
            "filesystem: 1MiB",
            "max_output_files: 0",
            "max_output_files: 4294967295",
            "root_overcommit_ratio: 0",
            "root_overcommit_ratio: 5",
            "disk_low_percent: 0",
            "disk_high_percent: 0, disk_low_percent: 1",
            "disk_high_percent: 100",
            "disk_high_percent: 75",
            "disk_high_percent: 74",
        ] {
            let yaml = YAML.replace("native_kvm: {}", &format!("native_kvm: {{{bad}}}"));
            assert!(prepare(&yaml)?.validate().is_err(), "accepted {bad}");
        }

        // Exact fs_allowance boundary: reservation - logsizelimit - (max_output_files * 4096 + 2 MiB) == 1 MiB.
        let mib = crate::resources::MIB;
        let max_files = 16u32;
        let fs_mib = 10u32;
        let exact_log = u64::from(fs_mib) * mib - (u64::from(max_files) * 4096 + 2 * mib) - mib;
        let base_yaml = YAML.replace(
            "native_kvm: {}",
            &format!(
                "logsizelimit: {exact_log}B, native_kvm: {{\
                 root_overcommit_ratio: 4, disk_low_percent: 98, disk_high_percent: 99, \
                 filesystem: {fs_mib}MiB, max_output_files: {max_files}}}"
            ),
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
                "build: {",
                "build: {vm: {swap: RECOGNIZABLE_VALUE}, ",
                "build.vm.swap",
            ),
            (
                "build: {",
                "build: {vm: {filesystem: RECOGNIZABLE_VALUE}, ",
                "build.vm.filesystem",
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
                "native_kvm: {}",
                &format!("native_kvm: {{{field}: RECOGNIZABLE_VALUE}}"),
            );
            let error = WorkerConfig::parse(&yaml).unwrap_err().to_string();
            assert!(
                error.contains(&format!("build.native_kvm.{field} was removed"))
                    && error.contains("frozen VM-install inputs"),
                "{field}: {error}"
            );
            assert!(!error.contains("RECOGNIZABLE_VALUE"));
        }
    }

    #[test]
    fn startup_rejects_manual_pesign_capability() -> Result<()> {
        let config = WorkerConfig::parse(&YAML.replace(
            "pool: default",
            "pool: default, capabilities: [pesign-followup-v1]",
        ))?;
        assert!(
            config
                .validate()
                .unwrap_err()
                .to_string()
                .contains("automatic pesign followup capability")
        );
        Ok(())
    }

    #[test]
    fn startup_rejects_manual_native_execution_capabilities() -> Result<()> {
        for label in [
            "native-kvm-rpm-v1",
            "native-kvm-deb-v1",
            "native-kvm-arch-v1",
            "native-kvm-apk-v1",
            "native-rpm",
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
                    .contains("verified native execution capabilities"),
                "{label}"
            );
        }
        Ok(())
    }

    #[test]
    fn startup_rejects_manual_recipe_check_capabilities() -> Result<()> {
        for label in [
            "recipe-check-v1:rpm",
            "recipe-check-v1:debian",
            "recipe-check-v1:arch",
            "recipe-check-v1:alpine",
            "recipe-check-v1:yocto",
        ] {
            let config = WorkerConfig::parse(&YAML.replace(
                "pool: default",
                &format!("pool: default, capabilities: [{label}]"),
            ))?;
            let error = config.validate().unwrap_err().to_string();
            assert!(
                error.contains("verified recipe check capabilities"),
                "{label}: {error}"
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
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o640))?;
        config.oidc.client_secret_file = secret.clone();
        config.build.root_dir = dir.path().join("roots");
        config.cache.dir = dir.path().join("cache");
        assert!(format!("{:#}", config.validate().unwrap_err()).contains("mode 0600"));

        fs::set_permissions(&secret, fs::Permissions::from_mode(0o600))?;
        config.validate()?;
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
