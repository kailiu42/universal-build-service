//! Session-scoped execution capabilities and pure admission (RFC-0011).
//!
//! A capability is a validated declaration, not proof that a runtime is safe or
//! online. Authentication, deployment allowlists, evidence collection, capacity
//! accounting, and lease fencing belong to the caller.

use std::{
    borrow::Cow,
    collections::{BTreeSet, HashSet},
    hash::Hash,
};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::yocto::YoctoRelease;

use super::{Arch, EffectivePolicy, ExecutionClass, ResourceVector, Sha256};

/// Runtime backend, independent of the workload and its package format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionProvider {
    Kvm,
    Podman,
    Kubernetes,
}

/// Package format matched against both the frozen repository and recipe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PackageFormat {
    Rpm,
    Deb,
    Arch,
    Apk,
}

/// An explicit offer feature, independent of administrator policy labels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionFeature {
    /// The restricted two-stage RPM signing workflow.
    PesignFollowup,
}

/// Identity of the pinned Yocto executor release and its OCI manifest.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct YoctoExecutor {
    pub release: YoctoRelease,
    pub manifest_digest: Sha256,
}

/// Worker task schema, independent of the planner's JSON schema and session revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
#[repr(u32)]
pub enum YoctoTaskSchema {
    V1 = 1,
    /// Includes the frozen check-disabled units.
    V2 = 2,
}

impl TryFrom<u32> for YoctoTaskSchema {
    type Error = &'static str;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::V1),
            2 => Ok(Self::V2),
            _ => Err("unsupported Yocto task schema"),
        }
    }
}

impl From<YoctoTaskSchema> for u32 {
    fn from(value: YoctoTaskSchema) -> Self {
        value as u32
    }
}

/// A package format or a fixed Yocto executor; Yocto has no package format.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum OfferedWorkload {
    Package {
        format: PackageFormat,
    },
    Yocto {
        executor: YoctoExecutor,
        task_schemas: Vec<YoctoTaskSchema>,
        /// Supported preparation report schemas, independent of build task schemas.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        prepare_schemas: Vec<u32>,
    },
}

impl OfferedWorkload {
    const fn format(&self) -> Option<PackageFormat> {
        match self {
            Self::Package { format } => Some(*format),
            Self::Yocto { .. } => None,
        }
    }

    fn matches(&self, required: FrozenWorkload<'_>) -> bool {
        match (self, required) {
            (
                Self::Package { format },
                FrozenWorkload::Package {
                    format: required, ..
                },
            ) => *format == required,
            (
                Self::Yocto {
                    executor,
                    task_schemas,
                    ..
                },
                FrozenWorkload::Yocto {
                    executor: required,
                    task_schema,
                },
            ) => executor == required && task_schemas.contains(&task_schema),
            (
                Self::Yocto {
                    executor,
                    prepare_schemas,
                    ..
                },
                FrozenWorkload::YoctoPrepare {
                    executor: required,
                    schema_version,
                },
            ) => executor == required && prepare_schemas.contains(&schema_version),
            _ => false,
        }
    }
}

/// A declared disk allocation, validated when collected in [`ExecutionCapabilities`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DiskClass {
    /// The entire slot is charged, even if the workload uses less.
    Fixed { bytes: u64 },
    /// Exact allocations at `min_bytes + n * step_bytes`, up to `max_bytes`.
    Dynamic {
        min_bytes: u64,
        max_bytes: u64,
        step_bytes: u64,
    },
}

impl DiskClass {
    const fn valid_for(self, provider: ExecutionProvider) -> bool {
        match self {
            Self::Fixed { bytes } => bytes != 0,
            Self::Dynamic {
                min_bytes,
                max_bytes,
                step_bytes,
            } => {
                !matches!(provider, ExecutionProvider::Podman)
                    && min_bytes != 0
                    && min_bytes <= max_bytes
                    && step_bytes != 0
            }
        }
    }

    fn admits(self, charged: u64) -> bool {
        match self {
            Self::Fixed { bytes } => charged == bytes,
            Self::Dynamic {
                min_bytes,
                max_bytes,
                step_bytes,
            } => {
                (min_bytes..=max_bytes).contains(&charged)
                    && (charged - min_bytes).is_multiple_of(step_bytes)
            }
        }
    }
}

/// A single capability declaration. Only a validated session can admit from it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionOffer {
    pub arch: Arch,
    pub workload: OfferedWorkload,
    pub features: Vec<ExecutionFeature>,
    pub disk_classes: Vec<DiskClass>,
}

#[derive(PartialEq, Eq, Hash)]
enum WorkloadIdentity<'a> {
    Package(PackageFormat),
    Yocto(
        &'a YoctoExecutor,
        Cow<'a, [YoctoTaskSchema]>,
        Cow<'a, [u32]>,
    ),
}

#[derive(PartialEq, Eq, Hash)]
struct OfferIdentity<'a> {
    arch: &'a Arch,
    workload: WorkloadIdentity<'a>,
    features: Cow<'a, [ExecutionFeature]>,
    disk_classes: Cow<'a, [DiskClass]>,
}

fn sorted<T: Copy + Ord>(values: &[T]) -> Cow<'_, [T]> {
    if values.is_sorted() {
        Cow::Borrowed(values)
    } else {
        let mut ordered = values.to_vec();
        ordered.sort_unstable();
        Cow::Owned(ordered)
    }
}

impl ExecutionOffer {
    /// Compare offer identities without regard to the order of features, disk
    /// classes, or supported Yocto task schemas.
    #[must_use]
    pub fn same_identity(&self, other: &Self) -> bool {
        self == other || self.identity() == other.identity()
    }

    /// Compare architecture, workload and feature sets, ignoring disk classes.
    #[must_use]
    pub fn same_workload_and_features(&self, other: &Self) -> bool {
        self.arch == other.arch
            && (self.workload == other.workload
                || self.workload_identity() == other.workload_identity())
            && (self.features == other.features
                || sorted(&self.features) == sorted(&other.features))
    }

    fn workload_identity(&self) -> WorkloadIdentity<'_> {
        match &self.workload {
            OfferedWorkload::Package { format } => WorkloadIdentity::Package(*format),
            OfferedWorkload::Yocto {
                executor,
                task_schemas,
                prepare_schemas,
            } => WorkloadIdentity::Yocto(executor, sorted(task_schemas), sorted(prepare_schemas)),
        }
    }

    fn identity(&self) -> OfferIdentity<'_> {
        OfferIdentity {
            arch: &self.arch,
            workload: self.workload_identity(),
            features: sorted(&self.features),
            disk_classes: sorted(&self.disk_classes),
        }
    }

    /// Check this offer's architecture, workload, and required features.
    ///
    /// The caller must check session-wide requirements and find a disk class
    /// in this same offer that admits the charge.
    #[must_use]
    pub fn matches(&self, required: &ExecutionRequirement<'_>) -> bool {
        &self.arch == required.arch
            && self.workload.matches(required.workload)
            && required
                .required_features
                .iter()
                .all(|feature| self.features.contains(feature))
    }

    /// Check whether one of this offer's disk classes admits the charged bytes.
    #[must_use]
    pub fn admits_disk(&self, charged: u64) -> bool {
        self.disk_classes.iter().any(|class| class.admits(charged))
    }

    /// Validate a stand-alone offer against its declared provider and class.
    ///
    /// # Errors
    ///
    /// Rejects unsupported combinations and malformed features, schemas or
    /// disk classes. Registration must additionally validate the advertised
    /// host and build architectures.
    pub fn validate_for(
        &self,
        provider: ExecutionProvider,
        execution_class: ExecutionClass,
    ) -> Result<(), InvalidExecutionCapabilities> {
        validate_provider_class(provider, execution_class)?;
        self.validate_workload(provider)
    }

    fn validate_workload(
        &self,
        provider: ExecutionProvider,
    ) -> Result<(), InvalidExecutionCapabilities> {
        use InvalidExecutionCapabilities as Invalid;

        if has_duplicates(&self.features) {
            return Err(Invalid::DuplicateFeature);
        }
        if self.features.contains(&ExecutionFeature::PesignFollowup)
            && (provider != ExecutionProvider::Kvm
                || self.workload.format() != Some(PackageFormat::Rpm)
                || !supports_native_package_arch(&self.arch, PackageFormat::Rpm))
        {
            return Err(Invalid::Pesign);
        }
        if let OfferedWorkload::Yocto {
            task_schemas,
            prepare_schemas,
            ..
        } = &self.workload
        {
            if task_schemas.is_empty() || has_duplicates(task_schemas) {
                return Err(Invalid::TaskSchemas);
            }
            if !matches!(prepare_schemas.as_slice(), [] | [1]) {
                return Err(Invalid::PrepareSchemas);
            }
        }
        if self.disk_classes.is_empty()
            || !self
                .disk_classes
                .iter()
                .all(|class| class.valid_for(provider))
            || has_duplicates(&self.disk_classes)
        {
            return Err(Invalid::DiskClasses);
        }
        Ok(())
    }
}

/// All offers from one provider and isolation class, valid for one session.
///
/// An offer's identity includes its architecture, workload, features and disk
/// classes. Reordering set members does not make an offer distinct.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "CapabilityDeclaration")]
pub struct ExecutionCapabilities {
    provider: ExecutionProvider,
    execution_class: ExecutionClass,
    host_arch: Arch,
    build_arches: Vec<Arch>,
    offers: Vec<ExecutionOffer>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CapabilityDeclaration {
    provider: ExecutionProvider,
    execution_class: ExecutionClass,
    host_arch: Arch,
    build_arches: Vec<Arch>,
    offers: Vec<ExecutionOffer>,
}

impl TryFrom<CapabilityDeclaration> for ExecutionCapabilities {
    type Error = InvalidExecutionCapabilities;

    fn try_from(value: CapabilityDeclaration) -> Result<Self, Self::Error> {
        Self::new(
            value.provider,
            value.execution_class,
            value.host_arch,
            value.build_arches,
            value.offers,
        )
    }
}

/// Why a declaration cannot be used as session capabilities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum InvalidExecutionCapabilities {
    #[error("invalid provider and execution class combination")]
    ProviderClass,
    #[error("execution capabilities must include at least one offer")]
    EmptyOffers,
    #[error("duplicate build architecture")]
    DuplicateBuildArch,
    #[error("offer architecture is outside the worker's build architectures")]
    OfferArch,
    #[error("duplicate execution offer")]
    DuplicateOffer,
    #[error("duplicate execution feature")]
    DuplicateFeature,
    #[error("PESIGN is only allowed on native KVM RPM offers")]
    Pesign,
    #[error("Yocto offers need nonempty, unique task schemas")]
    TaskSchemas,
    #[error("Yocto preparation schemas must be empty or contain only version 1")]
    PrepareSchemas,
    #[error("execution offer needs nonempty, unique disk classes valid for its provider")]
    DiskClasses,
}

fn validate_provider_class(
    provider: ExecutionProvider,
    execution_class: ExecutionClass,
) -> Result<(), InvalidExecutionCapabilities> {
    if matches!(
        (provider, execution_class),
        (ExecutionProvider::Kvm, ExecutionClass::Kvm)
            | (ExecutionProvider::Podman, ExecutionClass::Container)
            | (
                ExecutionProvider::Kubernetes,
                ExecutionClass::Container | ExecutionClass::Kata
            )
    ) {
        Ok(())
    } else {
        Err(InvalidExecutionCapabilities::ProviderClass)
    }
}

impl ExecutionCapabilities {
    /// Validate a declaration before using it for admission.
    ///
    /// # Errors
    ///
    /// Rejects invalid provider/class combinations, missing or duplicate offers,
    /// out-of-scope architectures, and invalid features, schemas, or disk classes.
    pub fn new(
        provider: ExecutionProvider,
        execution_class: ExecutionClass,
        host_arch: Arch,
        build_arches: Vec<Arch>,
        offers: Vec<ExecutionOffer>,
    ) -> Result<Self, InvalidExecutionCapabilities> {
        use InvalidExecutionCapabilities as Invalid;

        validate_provider_class(provider, execution_class)?;
        if offers.is_empty() {
            return Err(Invalid::EmptyOffers);
        }
        let arches: HashSet<_> = build_arches.iter().collect();
        if arches.len() != build_arches.len() {
            return Err(Invalid::DuplicateBuildArch);
        }
        let mut keys = HashSet::with_capacity(offers.len());
        for offer in &offers {
            if !arches.contains(&offer.arch) {
                return Err(Invalid::OfferArch);
            }
            offer.validate_workload(provider)?;
            if offer.features.contains(&ExecutionFeature::PesignFollowup) && host_arch != offer.arch
            {
                return Err(Invalid::Pesign);
            }
            if !keys.insert(offer.identity()) {
                return Err(Invalid::DuplicateOffer);
            }
        }
        drop(keys);
        Ok(Self {
            provider,
            execution_class,
            host_arch,
            build_arches,
            offers,
        })
    }

    #[must_use]
    pub const fn provider(&self) -> ExecutionProvider {
        self.provider
    }

    #[must_use]
    pub const fn execution_class(&self) -> ExecutionClass {
        self.execution_class
    }

    #[must_use]
    pub const fn host_arch(&self) -> &Arch {
        &self.host_arch
    }

    #[must_use]
    pub fn build_arches(&self) -> &[Arch] {
        &self.build_arches
    }

    #[must_use]
    pub fn offers(&self) -> &[ExecutionOffer] {
        &self.offers
    }
}

fn has_duplicates<T: Eq + Hash>(values: &[T]) -> bool {
    if let [first, second] = values {
        return first == second;
    }
    if values.len() < 2 {
        return false;
    }
    let mut seen = HashSet::with_capacity(values.len());
    values.iter().any(|value| !seen.insert(value))
}

fn supports_native_package(host: &Arch, target: &Arch, format: PackageFormat) -> bool {
    host == target && supports_native_package_arch(target, format)
}

fn supports_native_package_arch(target: &Arch, format: PackageFormat) -> bool {
    target.as_str() == "x86_64" || (target.as_str() == "aarch64" && format == PackageFormat::Rpm)
}

/// The workload identity and evidence from the frozen job inputs.
#[derive(Debug, Clone, Copy)]
pub enum FrozenWorkload<'a> {
    Package {
        format: PackageFormat,
        /// True only after verifying the frozen project's KVM boot inputs.
        project_boot_verified: bool,
    },
    Yocto {
        executor: &'a YoctoExecutor,
        task_schema: YoctoTaskSchema,
    },
    YoctoPrepare {
        executor: &'a YoctoExecutor,
        schema_version: u32,
    },
}

/// Complete requirements derived from frozen inputs and effective policy.
#[derive(Debug)]
pub struct ExecutionRequirement<'a> {
    pub arch: &'a Arch,
    pub workload: FrozenWorkload<'a>,
    pub required_features: &'a [ExecutionFeature],
    /// The grant charge; only its disk class is checked here.
    pub charged: ResourceVector,
    /// Pool authorized for this worker identity by the caller.
    pub authorized_pool: &'a str,
    pub policy: &'a EffectivePolicy,
}

/// Admission inputs for one authenticated, live session.
#[derive(Debug)]
pub struct ExecutionSession<'a> {
    pub capabilities: &'a ExecutionCapabilities,
    pub pool: &'a str,
    /// Worker labels matched against the administrator's resource policy.
    pub policy_labels: &'a BTreeSet<String>,
    /// Whether a badhost exclusion applies to this session's current generation.
    pub badhost: bool,
}

/// Internal rejection details; not part of the public wait-reason contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum ExecutionRejection {
    #[error("session does not satisfy the authorized or required pool")]
    Pool,
    #[error("session is missing a required policy label")]
    PolicyLabels,
    #[error("session is excluded by badhost")]
    Badhost,
    #[error("session does not meet the minimum isolation")]
    Isolation,
    #[error("KVM package execution requires a supported native architecture")]
    NonNativePackage,
    #[error("KVM package execution requires verified project boot inputs")]
    ProjectBoot,
    #[error("no single offer matches the frozen workload requirements")]
    NoMatchingOffer,
    #[error("no otherwise matching offer can honor the charged disk allocation")]
    DiskClass,
}

impl<'a> ExecutionSession<'a> {
    /// Check session-wide policy and workload requirements before considering offers.
    ///
    /// # Errors
    ///
    /// Rejects disallowed sessions and KVM Package jobs without native
    /// architecture support or verified project boot inputs.
    pub fn check_session(
        &self,
        required: &ExecutionRequirement<'_>,
    ) -> Result<(), ExecutionRejection> {
        use ExecutionRejection as Rejection;

        let policy = required.policy;
        if self.pool != required.authorized_pool
            || policy
                .worker_pool
                .as_deref()
                .is_some_and(|pool| self.pool != pool)
        {
            return Err(Rejection::Pool);
        }
        if !policy.capabilities.is_subset(self.policy_labels) {
            return Err(Rejection::PolicyLabels);
        }
        if self.badhost {
            return Err(Rejection::Badhost);
        }
        let capabilities = self.capabilities;
        if !policy.isolation_policy.admits(capabilities.execution_class) {
            return Err(Rejection::Isolation);
        }
        if let FrozenWorkload::Package {
            format,
            project_boot_verified,
        } = required.workload
            && capabilities.provider == ExecutionProvider::Kvm
        {
            if !supports_native_package(&capabilities.host_arch, required.arch, format) {
                return Err(Rejection::NonNativePackage);
            }
            if !project_boot_verified {
                return Err(Rejection::ProjectBoot);
            }
        }
        Ok(())
    }

    /// Borrow an offer that meets every requirement in this session.
    ///
    /// # Errors
    ///
    /// Rejects disallowed sessions and jobs without a complete matching offer.
    /// This neither reserves capacity nor claims a lease.
    pub fn select(
        &self,
        required: &ExecutionRequirement<'_>,
    ) -> Result<&'a ExecutionOffer, ExecutionRejection> {
        use ExecutionRejection as Rejection;

        self.check_session(required)?;
        let mut rejection = Rejection::NoMatchingOffer;
        for offer in &self.capabilities.offers {
            if offer.matches(required) {
                if offer.admits_disk(required.charged.disk_bytes) {
                    return Ok(offer);
                }
                rejection = Rejection::DiskClass;
            }
        }
        Err(rejection)
    }
}
