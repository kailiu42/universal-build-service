use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    net::SocketAddr,
    num::NonZeroU32,
    path::PathBuf,
    time,
};

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, de};
use serde_json::{Map, Value};
use ubs_model::types::{Arch, ExecutionClass, ExecutionProvider, Sha256, SizingMode};

use super::PesignPolicy;
use crate::{
    Component, ComponentConfig, Validate, ValidationIssues,
    sections::{
        CapabilityIssuerConfig, DatabaseConfig, DispatcherOidcConfig, Duration, LogConfig,
        ProbesConfig, RedisConfig,
    },
};

/// Configuration for a dispatcher service.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct DispatcherConfig {
    /// Process-wide logging settings.
    #[serde(default)]
    pub log: LogConfig,
    /// Health and metrics listener.
    #[serde(default)]
    pub probes: ProbesConfig,
    /// PostgreSQL settings.
    pub database: DatabaseConfig,
    /// Redis-compatible service settings.
    pub redis: RedisConfig,
    /// Worker authentication settings.
    pub oidc: DispatcherOidcConfig,
    /// Worker connection, lease, and capability settings.
    pub dispatcher: DispatcherSettings,
}

impl ComponentConfig for DispatcherConfig {
    const COMPONENT: Component = Component::Dispatcher;
}

impl Validate for DispatcherConfig {
    fn validate(&self, issues: &mut ValidationIssues) {
        self.database.validate(issues);
        self.redis.validate(issues);
        self.oidc.validate(issues);
        self.dispatcher.validate(issues);
    }
}

/// Worker connection, job lease, and capability issuance settings.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct DispatcherSettings {
    /// Address for worker connections.
    pub listen: SocketAddr,
    /// Interval between transport keepalives.
    #[serde(default = "keepalive_interval")]
    pub keepalive_interval: Duration,
    /// Maximum age of a worker connection.
    #[serde(default = "max_connection_age")]
    pub max_connection_age: Duration,
    /// Lifetime of a worker heartbeat.
    #[serde(default = "heartbeat_ttl")]
    pub heartbeat_ttl: Duration,
    /// Lifetime of a job lease, at least twice the heartbeat TTL.
    #[serde(default = "lease_duration")]
    pub lease_duration: Duration,
    /// Rollout, parameters, and telemetry retention settings for resource sizing.
    #[serde(default)]
    pub sizing: SizingSettings,
    /// Concurrent Yocto jobs per trust domain.
    #[serde(default)]
    pub yocto: DispatcherYoctoConfig,
    /// Deployment-authorized worker identities keyed by exact worker ID.
    /// With an empty map, no worker can register.
    #[serde(default)]
    pub workers: BTreeMap<String, WorkerAuthorization>,
    /// Signing and verification keys for worker capability tokens.
    pub capability: CapabilityIssuerConfig,
    /// TLS settings for the worker listener, if it terminates TLS.
    pub tls: Option<DispatcherTlsConfig>,
    /// Allowlist for dispatching pesign repackage jobs.
    #[serde(default)]
    pub pesign: PesignPolicy,
}

/// Deployment ceiling for one WorkerGateway identity.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct WorkerAuthorization {
    /// Exact OIDC subject from the dispatcher's configured issuer.
    #[schemars(length(min = 1))]
    pub subject: String,
    /// Only this worker pool may be advertised.
    #[schemars(length(min = 1))]
    pub pool: String,
    /// A worker identity serves exactly one Provider.
    #[schemars(with = "String", extend("enum" = ["kvm", "podman", "kubernetes"]))]
    pub provider: ExecutionProvider,
    /// The class certified for that Provider and deployment.
    #[schemars(with = "String", extend("enum" = ["kvm", "container", "kata"]))]
    pub execution_class: ExecutionClass,
    /// Native architecture bound to this identity.
    #[schemars(with = "String")]
    pub host_arch: Arch,
    /// SHA-256 fingerprints of the full offers approved for this deployment.
    #[schemars(with = "BTreeSet<String>", length(min = 1))]
    pub offer_digests: BTreeSet<Sha256>,
    /// CPU and memory from the certified scratch profile for native Kubernetes Package Pods.
    pub fixed_package_resources: Option<FixedPackageResources>,
    /// Policy labels the worker is authorized to advertise.
    #[serde(default)]
    pub policy_labels: BTreeSet<String>,
}

impl WorkerAuthorization {
    fn validate(&self, path: &str, issues: &mut ValidationIssues) {
        if self.subject.trim().is_empty() || self.pool.trim().is_empty() {
            issues.add(path, "subject and pool must be nonempty");
        }
        if self.offer_digests.is_empty() {
            issues.add(
                format!("{path}.offer_digests"),
                "approve at least one offer",
            );
        }
        if let Some(shape) = self.fixed_package_resources {
            let path = format!("{path}.fixed_package_resources");
            if self.provider != ExecutionProvider::Kubernetes
                || !matches!(
                    self.execution_class,
                    ExecutionClass::Container | ExecutionClass::Kata
                )
            {
                issues.add(
                    &path,
                    "requires Kubernetes with the container or kata execution class",
                );
            }
            if shape.cpu_request_millis == 0
                || shape.cpu_request_millis > shape.cpu_limit_millis
                || shape.cpu_limit_millis > u64::MAX / 1000
            {
                issues.add(
                    &path,
                    "CPU must satisfy 0 < cpu_request_millis <= cpu_limit_millis <= 18446744073709551",
                );
            }
            if !(1..=i64::MAX as u64).contains(&shape.memory_bytes) {
                issues.add(
                    format!("{path}.memory_bytes"),
                    "must be positive and fit in a signed 64-bit integer",
                );
            }
        }
    }
}

/// Exact CPU request, CPU limit, and memory limit from a native Package scratch profile.
#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct FixedPackageResources {
    /// CPU request charged to the pool, in millicores.
    #[schemars(extend("minimum" = 1, "maximum" = u64::MAX / 1000))]
    pub cpu_request_millis: u64,
    /// CPU limit enforced by the Pod, in millicores.
    #[schemars(extend("minimum" = 1, "maximum" = u64::MAX / 1000))]
    pub cpu_limit_millis: u64,
    /// Memory charge and limit in bytes.
    #[schemars(extend("minimum" = 1, "maximum" = i64::MAX))]
    pub memory_bytes: u64,
}

/// Dispatcher limits for the dedicated Yocto lane.
#[derive(Debug, Default, Deserialize, JsonSchema, Serialize)]
#[serde(default, deny_unknown_fields)]
#[non_exhaustive]
pub struct DispatcherYoctoConfig {
    /// Concurrent live Yocto jobs per write domain.
    pub domain_concurrency: YoctoDomainConcurrency,
}

/// Positive concurrency caps, selected by exact write-domain name.
#[derive(Debug, Deserialize, JsonSchema, Serialize)]
#[serde(default, deny_unknown_fields)]
#[non_exhaustive]
pub struct YoctoDomainConcurrency {
    /// Concurrent jobs in a domain without an override.
    pub default: NonZeroU32,
    /// Concurrent jobs permitted in each named trust domain.
    pub overrides: BTreeMap<String, NonZeroU32>,
}

impl Default for YoctoDomainConcurrency {
    fn default() -> Self {
        Self {
            default: NonZeroU32::MIN,
            overrides: BTreeMap::new(),
        }
    }
}

impl DispatcherSettings {
    /// Maximum job lease duration, leaving room for capability token expiry slack.
    pub const MAX_LEASE_DURATION: time::Duration = time::Duration::from_secs(23 * 60 * 60);

    /// Interval between worker heartbeats, one third of the heartbeat TTL.
    #[must_use]
    pub fn heartbeat_interval(&self) -> time::Duration {
        self.heartbeat_ttl.as_std() / 3
    }
}

impl Validate for DispatcherSettings {
    fn validate(&self, issues: &mut ValidationIssues) {
        let heartbeat_ttl = self.heartbeat_ttl.as_std();
        let lease_duration = self.lease_duration.as_std();
        if heartbeat_ttl < time::Duration::from_secs(3) {
            issues.add("dispatcher.heartbeat_ttl", "must be at least 3s");
        }
        // Divide the lease instead of doubling the TTL, which could overflow.
        if heartbeat_ttl > lease_duration / 2 || lease_duration > Self::MAX_LEASE_DURATION {
            issues.add(
                "dispatcher.lease_duration",
                "must be at least twice heartbeat_ttl and at most 23h",
            );
        }
        self.capability.validate("dispatcher.capability", issues);
        self.sizing.validate(issues);
        for (id, authorization) in &self.workers {
            authorization.validate(&format!("dispatcher.workers.{id}"), issues);
        }
        if let Some(tls) = &self.tls {
            tls.validate(issues);
        }
    }
}

/// Resource sizing configuration shared by all worker pools.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct SizingSettings {
    /// Number of days of attempt telemetry to retain.
    #[serde(default = "telemetry_retention_days")]
    #[schemars(extend("maximum" = i32::MAX))]
    pub telemetry_retention_days: NonZeroU32,
    /// Per-pool rollout settings. Unlisted pools remain off.
    #[serde(default)]
    pub pools: BTreeMap<String, PoolSizingConfig>,
    /// Raw sizing parameters passed through for dispatcher validation.
    #[serde(default)]
    pub params: Map<String, Value>,
}

impl SizingSettings {
    /// Returns the rollout mode for the exact worker pool name.
    #[must_use]
    pub fn mode_for_pool(&self, pool: &str) -> SizingMode {
        self.pools
            .get(pool)
            .map_or(SizingMode::Off, |config| config.mode)
    }
}

impl Default for SizingSettings {
    fn default() -> Self {
        Self {
            telemetry_retention_days: telemetry_retention_days(),
            pools: BTreeMap::new(),
            params: Map::new(),
        }
    }
}

impl Validate for SizingSettings {
    fn validate(&self, issues: &mut ValidationIssues) {
        if i32::try_from(self.telemetry_retention_days.get()).is_err() {
            issues.add(
                "dispatcher.sizing.telemetry_retention_days",
                "must be at most 2147483647",
            );
        }
        for (pool, config) in &self.pools {
            let mut seen = HashSet::new();
            for (index, dimension) in config.enforce.iter().enumerate() {
                if !seen.insert(dimension) {
                    issues.add(
                        format!("dispatcher.sizing.pools.{pool}.enforce[{index}]"),
                        "must be unique",
                    );
                }
            }
        }
    }
}

/// Resource sizing rollout for one worker pool.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct PoolSizingConfig {
    /// Whether sizing is off, recorded in shadow, or enforced.
    #[schemars(with = "String", extend("enum" = [
        SizingMode::Off.as_str(), SizingMode::Shadow.as_str(), SizingMode::Enforce.as_str()
    ]))]
    pub mode: SizingMode,
    /// Dimensions to apply when the pool is in enforce mode.
    #[serde(default)]
    #[schemars(extend("uniqueItems" = true))]
    pub enforce: Vec<SizingDimension>,
}

/// A grant dimension that can be rolled out independently.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SizingDimension {
    /// Memory budget.
    Memory,
    /// Disk budget.
    Disk,
    /// Build parallelism (`-j`).
    Jobs,
}

const fn telemetry_retention_days() -> NonZeroU32 {
    NonZeroU32::new(90).expect("default telemetry retention must be positive")
}

/// Certificate paths for establishing TLS with workers.
#[derive(Debug, JsonSchema)]
#[schemars(deny_unknown_fields)]
#[non_exhaustive]
pub struct DispatcherTlsConfig {
    /// Server certificate chain in PEM format.
    pub cert_file: PathBuf,
    /// Private key for the server certificate.
    pub key_file: PathBuf,
    /// CA bundle for authenticating client certificates; setting it enables mTLS.
    pub client_ca_file: Option<PathBuf>,
}

impl<'de> Deserialize<'de> for DispatcherTlsConfig {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct TlsFiles {
            cert_file: Option<PathBuf>,
            key_file: Option<PathBuf>,
            client_ca_file: Option<PathBuf>,
        }

        // Diagnose an incomplete certificate/key pair at the TLS section.
        let files = TlsFiles::deserialize(deserializer)?;
        let (Some(cert_file), Some(key_file)) = (files.cert_file, files.key_file) else {
            return Err(de::Error::custom(
                "cert_file and key_file are both required",
            ));
        };
        Ok(Self {
            cert_file,
            key_file,
            client_ca_file: files.client_ca_file,
        })
    }
}

impl Validate for DispatcherTlsConfig {
    fn validate(&self, issues: &mut ValidationIssues) {
        for (path, file) in [
            ("dispatcher.tls.cert_file", Some(self.cert_file.as_path())),
            ("dispatcher.tls.key_file", Some(self.key_file.as_path())),
            (
                "dispatcher.tls.client_ca_file",
                self.client_ca_file.as_deref(),
            ),
        ] {
            if file.is_some_and(|file| file.as_os_str().is_empty()) {
                issues.add(path, "must not be empty");
            }
        }
    }
}

fn keepalive_interval() -> Duration {
    Duration::from_secs(30)
}

fn max_connection_age() -> Duration {
    Duration::from_secs(45 * 60)
}

fn heartbeat_ttl() -> Duration {
    Duration::from_secs(45)
}

fn lease_duration() -> Duration {
    Duration::from_secs(300)
}
