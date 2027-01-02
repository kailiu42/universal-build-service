//! Resource accounting, execution provider policy, and telemetry shared by build services.

use std::{collections::BTreeSet, str::FromStr};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::execution::ExecutionProvider;

/// Resources accounted against a worker's capacity.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ResourceVector {
    /// CPU in thousandths of a core.
    pub cpu_millis: u64,
    /// Memory in bytes.
    pub memory_bytes: u64,
    /// Disk space in bytes.
    pub disk_bytes: u64,
}

/// Resources allocated to a single build attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ResourceGrant {
    /// Amount charged to the capacity ledger.
    pub charged: ResourceVector,
    /// Build parallelism (`-j`).
    pub jobs: u32,
    /// Runtime CPU ceiling, which may exceed the charge.
    pub cpu_limit_millis: u64,
}

/// Isolation technology actually executing a build.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionClass {
    /// A KVM guest.
    Kvm,
    /// A Kata guest.
    Kata,
    /// A container without a guest VM.
    Container,
}

impl ExecutionClass {
    /// Returns the exact spelling used on the wire.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Kvm => "kvm",
            Self::Kata => "kata",
            Self::Container => "container",
        }
    }
}

/// The supplied execution class is not a supported wire value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("invalid execution class, expected kvm, kata, or container")]
pub struct InvalidExecutionClass;

impl FromStr for ExecutionClass {
    type Err = InvalidExecutionClass;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "kvm" => Ok(Self::Kvm),
            "kata" => Ok(Self::Kata),
            "container" => Ok(Self::Container),
            _ => Err(InvalidExecutionClass),
        }
    }
}

/// Why no worker matches a scheduled job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitReason {
    /// No worker is available for the job's architecture.
    NoWorker,
    /// No worker matches the required execution provider.
    Isolation,
    /// No worker is in the required pool.
    WorkerPool,
    /// No worker provides the required capabilities.
    Capabilities,
    /// No worker has enough capacity for this build.
    Capacity,
    /// Each requirement is met separately, but no single worker meets them all.
    Combined,
}

impl WaitReason {
    /// Returns the exact spelling used on the wire.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoWorker => "no_worker",
            Self::Isolation => "isolation",
            Self::WorkerPool => "worker_pool",
            Self::Capabilities => "capabilities",
            Self::Capacity => "capacity",
            Self::Combined => "combined",
        }
    }
}

/// The supplied wait reason is not a supported wire value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("invalid build wait reason")]
pub struct InvalidWaitReason;

impl FromStr for WaitReason {
    type Err = InvalidWaitReason;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "no_worker" => Ok(Self::NoWorker),
            "isolation" => Ok(Self::Isolation),
            "worker_pool" => Ok(Self::WorkerPool),
            "capabilities" => Ok(Self::Capabilities),
            "capacity" => Ok(Self::Capacity),
            "combined" => Ok(Self::Combined),
            _ => Err(InvalidWaitReason),
        }
    }
}

/// Selects an exact execution engine independently of the worker pool.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExecutionProviderPolicy {
    /// Any authenticated execution engine that satisfies the other requirements.
    #[default]
    Auto,
    /// Native KVM.
    Kvm,
    /// Rootless Podman.
    Podman,
    /// Kubernetes Pods with user namespaces.
    K8sUserns,
    /// Kubernetes Pods using Kata Containers.
    K8sKata,
}

impl ExecutionProviderPolicy {
    /// Whether a session advertising this backend and execution class matches.
    #[must_use]
    pub const fn admits(self, provider: ExecutionProvider, class: ExecutionClass) -> bool {
        matches!(
            (self, provider, class),
            (
                Self::Auto | Self::Kvm,
                ExecutionProvider::Kvm,
                ExecutionClass::Kvm
            ) | (
                Self::Auto | Self::Podman,
                ExecutionProvider::Podman,
                ExecutionClass::Container
            ) | (
                Self::Auto | Self::K8sUserns,
                ExecutionProvider::Kubernetes,
                ExecutionClass::Container
            ) | (
                Self::Auto | Self::K8sKata,
                ExecutionProvider::Kubernetes,
                ExecutionClass::Kata
            )
        )
    }

    /// Returns the exact spelling used on the wire.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Kvm => "kvm",
            Self::Podman => "podman",
            Self::K8sUserns => "k8s-userns",
            Self::K8sKata => "k8s-kata",
        }
    }
}

/// The supplied execution provider policy is not a supported wire value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("invalid execution provider, expected auto, kvm, podman, k8s-userns, or k8s-kata")]
pub struct InvalidExecutionProviderPolicy;

impl FromStr for ExecutionProviderPolicy {
    type Err = InvalidExecutionProviderPolicy;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "auto" => Ok(Self::Auto),
            "kvm" => Ok(Self::Kvm),
            "podman" => Ok(Self::Podman),
            "k8s-userns" => Ok(Self::K8sUserns),
            "k8s-kata" => Ok(Self::K8sKata),
            _ => Err(InvalidExecutionProviderPolicy),
        }
    }
}

/// Failure classification from runtime observations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureClass {
    /// Memory exhaustion confirmed by trusted evidence.
    MemoryStrong,
    /// Disk exhaustion reported by the runtime.
    DiskStrong,
    /// No resource failure inferred.
    Other,
}

impl FailureClass {
    /// Returns the exact spelling used on the wire.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MemoryStrong => "memory_strong",
            Self::DiskStrong => "disk_strong",
            Self::Other => "other",
        }
    }
}

/// The supplied failure class is not a supported wire value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("invalid resource failure class")]
pub struct InvalidFailureClass;

impl FromStr for FailureClass {
    type Err = InvalidFailureClass;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "memory_strong" => Ok(Self::MemoryStrong),
            "disk_strong" => Ok(Self::DiskStrong),
            "other" => Ok(Self::Other),
            _ => Err(InvalidFailureClass),
        }
    }
}

/// Retry budget consumed across attempts of the same job.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RetryState {
    /// Resource retries already taken.
    pub resource_retries: u8,
}

/// The decision made after a failed build attempt.
///
/// Reasons are visible to project readers. Do not include raw build logs,
/// telemetry evidence, worker identifiers, or other project or package names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum FailureResolution {
    /// Requeue the build with revised resource bounds.
    Retry {
        /// Budget consumed, including this retry.
        state: RetryState,
        /// Minimum resources for the next attempt.
        floor: ResourceVector,
        /// Reader-safe explanation for retrying.
        reason: String,
    },
    /// Accept the failed result without a resource retry.
    Stop {
        /// Reader-safe explanation for stopping.
        reason: String,
    },
}

impl FailureResolution {
    /// Upper bound on a reason in bytes, after NUL removal.
    pub const MAX_REASON_BYTES: usize = 256;

    /// Removes NULs and truncates the reason at a UTF-8 boundary before storage.
    ///
    /// This does not redact confidential content.
    pub fn normalize(&mut self) {
        let reason = match self {
            Self::Retry { reason, .. } | Self::Stop { reason } => reason,
        };
        normalize_text(reason, Self::MAX_REASON_BYTES);
    }
}

/// Untrusted observations for a completed attempt. An absent metric means unknown.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceTelemetry {
    /// Main build wall-clock time in milliseconds.
    pub main_wall_ms: Option<u64>,
    /// CPU time used by the main build in milliseconds.
    pub main_cpu_ms: Option<u64>,
    /// Setup wall-clock time in milliseconds.
    pub setup_ms: Option<u64>,
    /// Post-build wall-clock time in milliseconds.
    pub post_ms: Option<u64>,
    /// Peak sampled unreclaimable working set in bytes.
    pub working_set_peak: Option<u64>,
    /// Peak total memory in bytes, including reclaimable cache.
    pub memory_peak: Option<u64>,
    /// Peak disk use in bytes.
    pub disk_peak: Option<u64>,
    /// Number of OOM kills observed during the attempt.
    pub oom_kills: Option<u64>,
    /// Collection details that may not be available on every executor.
    pub metadata: Option<TelemetryMetadata>,
    /// Reported failure classification, not an authorization input.
    pub failure_class: Option<FailureClass>,
    /// Recipe format, including for attempts without a grant record.
    pub recipe_type: Option<String>,
    /// Execution technology, including for attempts without a grant record.
    pub execution_class: Option<ExecutionClass>,
}

impl ResourceTelemetry {
    /// Upper bound on an executor-supplied recipe format name in bytes.
    pub const MAX_RECIPE_TYPE_BYTES: usize = 64;

    /// Drops metrics that cannot fit in a signed 64-bit column and sanitizes untrusted text.
    pub fn normalize(&mut self) {
        normalize_metrics([
            &mut self.main_wall_ms,
            &mut self.main_cpu_ms,
            &mut self.setup_ms,
            &mut self.post_ms,
            &mut self.working_set_peak,
            &mut self.memory_peak,
            &mut self.disk_peak,
            &mut self.oom_kills,
        ]);
        if let Some(metadata) = &mut self.metadata {
            normalize_metrics([
                &mut metadata.setup_cpu_ms,
                &mut metadata.post_cpu_ms,
                &mut metadata.sampling_interval_ms,
                &mut metadata.sample_count,
                &mut metadata.cpu_psi_some_us,
                &mut metadata.memory_psi_some_us,
                &mut metadata.memory_psi_full_us,
                &mut metadata.io_psi_some_us,
                &mut metadata.io_psi_full_us,
            ]);
        }
        if let Some(recipe_type) = &mut self.recipe_type {
            normalize_text(recipe_type, Self::MAX_RECIPE_TYPE_BYTES);
        }
    }
}

fn normalize_metrics<const N: usize>(metrics: [&mut Option<u64>; N]) {
    for metric in metrics {
        if metric.is_some_and(|value| i64::try_from(value).is_err()) {
            *metric = None;
        }
    }
}

fn normalize_text(text: &mut String, max_bytes: usize) {
    text.retain(|ch| ch != '\0');
    if text.len() > max_bytes {
        text.truncate(text.floor_char_boundary(max_bytes));
    }
}

/// Optional collection metadata and measurements beyond the core profile inputs.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelemetryMetadata {
    /// Setup CPU time in milliseconds.
    pub setup_cpu_ms: Option<u64>,
    /// Post-build CPU time in milliseconds.
    pub post_cpu_ms: Option<u64>,
    /// Configured interval between samples, in milliseconds.
    pub sampling_interval_ms: Option<u64>,
    /// Number of samples actually collected.
    pub sample_count: Option<u64>,
    /// CPU partial-stall pressure during the attempt, in microseconds.
    pub cpu_psi_some_us: Option<u64>,
    /// Memory partial-stall pressure during the attempt, in microseconds.
    pub memory_psi_some_us: Option<u64>,
    /// Memory full-stall pressure during the attempt, in microseconds.
    pub memory_psi_full_us: Option<u64>,
    /// I/O partial-stall pressure during the attempt, in microseconds.
    pub io_psi_some_us: Option<u64>,
    /// I/O full-stall pressure during the attempt, in microseconds.
    pub io_psi_full_us: Option<u64>,
}

/// Independent high-water marks from successful attempts at a package target.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceProfile {
    /// Observed peak memory in bytes, if measured.
    pub memory_peak: Option<u64>,
    /// Observed peak disk use in bytes, if measured.
    pub disk_peak: Option<u64>,
}

/// Attempt-scoped grant used for resume, history, and telemetry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantRecord {
    /// Attempt to which this record applies.
    pub attempt: i32,
    /// Worker pool at assignment time.
    pub pool: String,
    /// Grant actually assigned to the executor.
    pub actual: ResourceGrant,
    /// Recipe format.
    pub recipe_type: String,
    /// Isolation technology used for the attempt.
    pub execution_class: ExecutionClass,
}

/// Explicit resource restrictions attached to a project or package.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ResourcePolicy {
    /// An explicit provider choice; no value inherits the enclosing policy.
    pub execution_provider: Option<ExecutionProviderPolicy>,
    /// Required worker pool, if specified.
    pub worker_pool: Option<String>,
    /// Capabilities the executor must provide.
    pub capabilities: BTreeSet<String>,
    /// Hard upper bound on `-j`.
    pub max_jobs: Option<u32>,
    /// Hard CPU limit in thousandths of a core.
    pub cap_cpu: Option<u64>,
    /// Hard memory limit in bytes.
    pub cap_memory: Option<u64>,
    /// Hard disk limit in bytes.
    pub cap_disk: Option<u64>,
}

/// Admission and hard limits after combining project and package policy.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectivePolicy {
    /// Required execution provider, defaulting to automatic selection.
    pub execution_provider: ExecutionProviderPolicy,
    /// Required worker pool; the package can override the project.
    pub worker_pool: Option<String>,
    /// Union of required worker capabilities.
    pub capabilities: BTreeSet<String>,
    /// Lowest specified `-j` ceiling.
    pub max_jobs: Option<u32>,
    /// Lowest specified CPU limit in thousandths of a core.
    pub cap_cpu: Option<u64>,
    /// Lowest specified memory limit in bytes.
    pub cap_memory: Option<u64>,
    /// Lowest specified disk limit in bytes.
    pub cap_disk: Option<u64>,
}

impl EffectivePolicy {
    /// Inherits provider and pool choices while combining labels and limits.
    #[must_use]
    pub fn merge(project: Option<&ResourcePolicy>, package: Option<&ResourcePolicy>) -> Self {
        let policies = || project.into_iter().chain(package);
        let capabilities = match (project, package) {
            (Some(project), Some(package)) => project
                .capabilities
                .union(&package.capabilities)
                .cloned()
                .collect(),
            (Some(policy), None) | (None, Some(policy)) => policy.capabilities.clone(),
            (None, None) => BTreeSet::new(),
        };
        Self {
            execution_provider: package
                .and_then(|policy| policy.execution_provider)
                .or_else(|| project.and_then(|policy| policy.execution_provider))
                .unwrap_or_default(),
            worker_pool: package
                .and_then(|policy| policy.worker_pool.as_ref())
                .or_else(|| project.and_then(|policy| policy.worker_pool.as_ref()))
                .cloned(),
            capabilities,
            max_jobs: policies().filter_map(|policy| policy.max_jobs).min(),
            cap_cpu: policies().filter_map(|policy| policy.cap_cpu).min(),
            cap_memory: policies().filter_map(|policy| policy.cap_memory).min(),
            cap_disk: policies().filter_map(|policy| policy.cap_disk).min(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_reason_wire_roundtrip() {
        for (reason, value) in [
            (WaitReason::NoWorker, "no_worker"),
            (WaitReason::Isolation, "isolation"),
            (WaitReason::WorkerPool, "worker_pool"),
            (WaitReason::Capabilities, "capabilities"),
            (WaitReason::Capacity, "capacity"),
            (WaitReason::Combined, "combined"),
        ] {
            assert_eq!(reason.as_str(), value);
            assert_eq!(value.parse::<WaitReason>(), Ok(reason));
            let json = serde_json::to_string(&reason).unwrap();
            assert_eq!(json, format!("\"{value}\""));
            assert_eq!(serde_json::from_str::<WaitReason>(&json).unwrap(), reason);
        }
        assert_eq!("unknown".parse::<WaitReason>(), Err(InvalidWaitReason));
    }

    #[test]
    fn failure_resolution_normalizes_reasons_at_utf8_boundaries() {
        let reason = format!("\0{}é", "a".repeat(255));
        let mut retry = FailureResolution::Retry {
            state: RetryState::default(),
            floor: ResourceVector::default(),
            reason: reason.clone(),
        };
        let mut stop = FailureResolution::Stop { reason };
        retry.normalize();
        stop.normalize();
        let retry = serde_json::to_value(retry).unwrap();
        assert_eq!(retry["action"], "retry");
        assert_eq!(retry["reason"], "a".repeat(255));
        assert_eq!(
            serde_json::to_value(stop).unwrap(),
            serde_json::json!({"action": "stop", "reason": "a".repeat(255)})
        );
    }

    #[test]
    fn provider_defaults_to_auto_and_package_may_inherit_or_override() {
        let project = ResourcePolicy {
            execution_provider: Some(ExecutionProviderPolicy::Podman),
            ..ResourcePolicy::default()
        };
        let package = ResourcePolicy::default();
        assert_eq!(
            EffectivePolicy::merge(Some(&project), Some(&package)).execution_provider,
            ExecutionProviderPolicy::Podman
        );
        assert_eq!(
            EffectivePolicy::merge(None, Some(&package)).execution_provider,
            ExecutionProviderPolicy::Auto
        );
        let package = ResourcePolicy {
            execution_provider: Some(ExecutionProviderPolicy::Auto),
            ..package
        };
        assert_eq!(
            EffectivePolicy::merge(Some(&project), Some(&package)).execution_provider,
            ExecutionProviderPolicy::Auto
        );
    }

    #[test]
    fn package_provider_and_pool_override_but_project_capabilities_and_limits_still_apply() {
        let project = ResourcePolicy {
            execution_provider: Some(ExecutionProviderPolicy::K8sKata),
            worker_pool: Some("project".into()),
            capabilities: BTreeSet::from(["gpu".into(), "avx512".into()]),
            max_jobs: Some(8),
            cap_cpu: Some(9_000),
            cap_memory: Some(8 << 30),
            ..ResourcePolicy::default()
        };
        let package = ResourcePolicy {
            execution_provider: Some(ExecutionProviderPolicy::Kvm),
            worker_pool: Some("package".into()),
            capabilities: BTreeSet::from(["avx512".into(), "x86-64-v3".into()]),
            max_jobs: Some(16),
            cap_cpu: Some(4_000),
            cap_disk: Some(20 << 30),
            ..ResourcePolicy::default()
        };
        let merged = EffectivePolicy::merge(Some(&project), Some(&package));
        assert_eq!(merged.worker_pool.as_deref(), Some("package"));
        assert_eq!(merged.execution_provider, ExecutionProviderPolicy::Kvm);
        assert_eq!(
            merged.capabilities,
            BTreeSet::from(["gpu".into(), "avx512".into(), "x86-64-v3".into()])
        );
        assert_eq!(merged.max_jobs, Some(8));
        assert_eq!(merged.cap_cpu, Some(4_000));
        assert_eq!(merged.cap_memory, Some(8 << 30));
        assert_eq!(merged.cap_disk, Some(20 << 30));
    }

    #[test]
    fn provider_policy_wire_roundtrip_rejects_retired_values() {
        use ExecutionProviderPolicy as Policy;

        for (policy, name) in [
            (Policy::Auto, "auto"),
            (Policy::Kvm, "kvm"),
            (Policy::Podman, "podman"),
            (Policy::K8sUserns, "k8s-userns"),
            (Policy::K8sKata, "k8s-kata"),
        ] {
            let json = format!("\"{name}\"");
            assert_eq!(policy.as_str(), name);
            assert_eq!(name.parse(), Ok(policy));
            assert_eq!(serde_json::to_string(&policy).unwrap(), json);
            assert_eq!(serde_json::from_str::<Policy>(&json).unwrap(), policy);
        }
        for old in ["any", "vm"] {
            assert!(old.parse::<Policy>().is_err());
            assert!(serde_json::from_str::<Policy>(&format!("\"{old}\"")).is_err());
        }
    }

    #[test]
    fn telemetry_drops_unstorable_metrics_without_turning_unknown_into_zero() {
        let max = u64::try_from(i64::MAX).expect("positive maximum");
        let mut telemetry = ResourceTelemetry {
            main_wall_ms: Some(max + 1),
            main_cpu_ms: Some(max),
            memory_peak: Some(0),
            oom_kills: Some(u64::MAX),
            metadata: Some(TelemetryMetadata {
                sample_count: Some(u64::MAX),
                sampling_interval_ms: Some(1000),
                ..TelemetryMetadata::default()
            }),
            ..ResourceTelemetry::default()
        };
        telemetry.normalize();
        assert_eq!(telemetry.main_wall_ms, None);
        assert_eq!(telemetry.main_cpu_ms, Some(max));
        assert_eq!(telemetry.working_set_peak, None);
        assert_eq!(telemetry.memory_peak, Some(0));
        assert_eq!(telemetry.oom_kills, None);
        let metadata = telemetry.metadata.expect("keep valid metadata");
        assert_eq!(metadata.sample_count, None);
        assert_eq!(metadata.sampling_interval_ms, Some(1000));
    }

    #[test]
    fn telemetry_bounds_format_name_at_utf8_boundaries() {
        let mut telemetry = ResourceTelemetry {
            recipe_type: Some(format!("rp\0m{}", "é".repeat(40))),
            ..ResourceTelemetry::default()
        };
        telemetry.normalize();
        assert_eq!(
            telemetry.recipe_type.as_deref(),
            Some(format!("rpm{}", "é".repeat(30)).as_str())
        );
    }
}
