//! Revision 4 execution declarations and lease selections.

use std::fmt;

use thiserror::Error;
use ubs_model::types::{
    DiskClass, ExecutionCapabilities, ExecutionClass, ExecutionFeature, ExecutionOffer,
    ExecutionProvider, InvalidExecutionCapabilities, IsolationPolicy, OfferedWorkload,
    PackageFormat, YoctoExecutor, YoctoTaskSchema,
};
use ubs_model::yocto::YoctoRelease;

use crate::worker::v1 as wire;
use crate::{WORKER_PROTOCOL_REVISION, YOCTO_CAPABILITY};

/// Why a revision 4 execution declaration or selection is invalid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum ExecutionWireError {
    #[error("unsupported worker protocol revision")]
    Revision,
    #[error("invalid execution field: {0}")]
    InvalidField(&'static str),
    #[error(transparent)]
    Capabilities(#[from] InvalidExecutionCapabilities),
    #[error("selection does not satisfy its required isolation")]
    Isolation,
    #[error("selection requires an absent or duplicate execution feature")]
    RequiredFeatures,
}

/// The exact offer and policy selected for one attempt.
///
/// This is not proof of authorization. The receiver must check it against
/// its local capabilities and the payload, grant, and lease.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    pub provider: ExecutionProvider,
    pub execution_class: ExecutionClass,
    pub offer: ExecutionOffer,
    pub required_features: Vec<ExecutionFeature>,
    pub isolation: IsolationPolicy,
    pub pool: String,
}

impl Selection {
    /// Decode a complete, internally consistent selection.
    ///
    /// # Errors
    ///
    /// Rejects missing or unsupported values, invalid offers, and selections
    /// which do not satisfy their own feature or isolation requirements.
    pub fn from_wire(value: &wire::ExecutionSelection) -> Result<Self, ExecutionWireError> {
        use ExecutionWireError as E;

        let provider = decode_provider(value.provider)?;
        let execution_class = decode_class(value.execution_class)?;
        let isolation = decode_isolation(value.isolation)?;
        if !isolation.admits(execution_class) {
            return Err(E::Isolation);
        }
        if value.pool.is_empty() || value.pool.chars().any(char::is_control) {
            return Err(E::InvalidField("pool"));
        }
        let offer = decode_offer(value.offer.as_ref().ok_or(E::InvalidField("offer"))?)?;
        offer.validate_for(provider, execution_class)?;
        let required_features = decode_features(&value.required_features)?;
        for (index, feature) in required_features.iter().enumerate() {
            if !offer.features.contains(feature) || required_features[..index].contains(feature) {
                return Err(E::RequiredFeatures);
            }
        }
        Ok(Self {
            provider,
            execution_class,
            offer,
            required_features,
            isolation,
            pool: value.pool.clone(),
        })
    }

    /// Encode the selected offer without changing its identity.
    #[must_use]
    pub fn to_wire(&self) -> wire::ExecutionSelection {
        wire::ExecutionSelection {
            provider: encode_provider(self.provider).into(),
            execution_class: encode_class(self.execution_class).into(),
            offer: Some(encode_offer(&self.offer)),
            required_features: encode_features(&self.required_features),
            isolation: encode_isolation(self.isolation).into(),
            pool: self.pool.clone(),
        }
    }
}

/// Decode the single provider, isolation class and offers for a revision 4 session.
///
/// # Errors
///
/// Rejects other revisions, legacy workload labels, malformed fields and
/// declarations which violate the model's architecture or capability rules.
pub fn decode_capabilities(
    hello: &wire::Hello,
) -> Result<ExecutionCapabilities, ExecutionWireError> {
    use ExecutionWireError as E;

    if hello.protocol_revision != WORKER_PROTOCOL_REVISION {
        return Err(E::Revision);
    }
    if hello
        .capabilities
        .iter()
        .any(|label| is_reserved_workload_label(label))
    {
        return Err(E::InvalidField("capabilities"));
    }
    Ok(ExecutionCapabilities::new(
        decode_provider(hello.provider)?,
        decode_class(hello.execution_class)?,
        hello
            .hostarch
            .parse()
            .map_err(|_| E::InvalidField("hostarch"))?,
        hello
            .buildarch
            .iter()
            .map(|arch| arch.parse().map_err(|_| E::InvalidField("buildarch")))
            .collect::<Result<_, _>>()?,
        hello
            .offers
            .iter()
            .map(decode_offer)
            .collect::<Result<_, _>>()?,
    )?)
}

/// Whether a label was reserved for workload routing before revision 4.
#[must_use]
pub fn is_reserved_workload_label(label: &str) -> bool {
    RESERVED_WORKLOAD_LABELS.contains(&label)
        || (label.starts_with("native-kvm-") && label.ends_with("-v1"))
}

/// Former workload routing labels that cannot be reused as policy labels.
pub const RESERVED_WORKLOAD_LABELS: &[&str] = &[
    YOCTO_CAPABILITY,
    "pesign-followup-v1",
    "native-rpm",
    "native-kvm-rpm-v1",
    "native-kvm-deb-v1",
    "native-kvm-arch-v1",
    "native-kvm-apk-v1",
];

/// A borrowed, unvalidated payload from an assignment with exactly one branch.
#[derive(PartialEq)]
pub enum AssignmentPayload<'a> {
    Package(&'a [u8]),
    Yocto(&'a wire::YoctoTask),
    YoctoPrepare(&'a wire::YoctoPrepareTask),
}

impl fmt::Debug for AssignmentPayload<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Package(xml) => f
                .debug_struct("Package")
                .field("buildinfo_bytes", &xml.len())
                .finish(),
            Self::Yocto(task) => f.debug_tuple("Yocto").field(task).finish(),
            Self::YoctoPrepare(task) => f.debug_tuple("YoctoPrepare").field(task).finish(),
        }
    }
}

/// Select the single assignment branch before decoding its contents.
///
/// # Errors
///
/// Rejects absent or conflicting payloads.
pub fn assignment_payload(
    assignment: &wire::AssignJob,
) -> Result<AssignmentPayload<'_>, crate::recipe_check::AssignmentPayloadError> {
    use crate::recipe_check::AssignmentPayloadError as E;

    match (
        assignment.buildinfo.is_empty(),
        &assignment.yocto_task,
        &assignment.yocto_prepare,
    ) {
        (false, None, None) => Ok(AssignmentPayload::Package(&assignment.buildinfo)),
        (true, Some(task), None) => Ok(AssignmentPayload::Yocto(task)),
        (true, None, Some(task)) => Ok(AssignmentPayload::YoctoPrepare(task)),
        (true, None, None) => Err(E::Missing),
        _ => Err(E::Conflicting),
    }
}

/// Encode a validated workload offer for Hello or an assignment.
#[must_use]
pub fn encode_offer(offer: &ExecutionOffer) -> wire::ExecutionOffer {
    let (workload, format, yocto) = match &offer.workload {
        OfferedWorkload::Package { format } => (
            wire::ExecutionWorkload::Package,
            encode_format(*format),
            None,
        ),
        OfferedWorkload::Yocto {
            executor,
            task_schemas,
            prepare_schemas,
        } => (
            wire::ExecutionWorkload::Yocto,
            wire::PackageFormat::Unspecified,
            Some(wire::YoctoOffer {
                release: encode_release(executor.release).into(),
                manifest_digest: executor.manifest_digest.as_str().into(),
                task_schemas: task_schemas.iter().copied().map(u32::from).collect(),
                prepare_schemas: prepare_schemas.clone(),
            }),
        ),
    };
    wire::ExecutionOffer {
        arch: offer.arch.as_str().into(),
        workload: workload.into(),
        format: format.into(),
        features: encode_features(&offer.features),
        disk_classes: offer
            .disk_classes
            .iter()
            .copied()
            .map(encode_disk)
            .collect(),
        yocto,
    }
}

/// Encode a provider identifier.
#[must_use]
pub const fn encode_provider(value: ExecutionProvider) -> wire::ExecutionProvider {
    match value {
        ExecutionProvider::Kvm => wire::ExecutionProvider::Kvm,
        ExecutionProvider::Podman => wire::ExecutionProvider::Podman,
        ExecutionProvider::Kubernetes => wire::ExecutionProvider::Kubernetes,
    }
}

/// Encode an execution class.
#[must_use]
pub const fn encode_class(value: ExecutionClass) -> wire::ExecutionClass {
    match value {
        ExecutionClass::Kvm => wire::ExecutionClass::Kvm,
        ExecutionClass::Container => wire::ExecutionClass::Container,
        ExecutionClass::Kata => wire::ExecutionClass::Kata,
    }
}

fn decode_offer(value: &wire::ExecutionOffer) -> Result<ExecutionOffer, ExecutionWireError> {
    use ExecutionWireError as E;

    let workload = match (
        wire::ExecutionWorkload::try_from(value.workload),
        &value.yocto,
    ) {
        (Ok(wire::ExecutionWorkload::Package), None) => OfferedWorkload::Package {
            format: decode_format(value.format)?,
        },
        (Ok(wire::ExecutionWorkload::Yocto), Some(yocto))
            if value.format == wire::PackageFormat::Unspecified as i32 =>
        {
            OfferedWorkload::Yocto {
                executor: YoctoExecutor {
                    release: decode_release(yocto.release)?,
                    manifest_digest: yocto
                        .manifest_digest
                        .parse()
                        .map_err(|_| E::InvalidField("yocto.manifest_digest"))?,
                },
                task_schemas: yocto
                    .task_schemas
                    .iter()
                    .map(|&v| {
                        YoctoTaskSchema::try_from(v)
                            .map_err(|_| E::InvalidField("yocto.task_schemas"))
                    })
                    .collect::<Result<_, _>>()?,
                prepare_schemas: yocto.prepare_schemas.clone(),
            }
        }
        _ => return Err(E::InvalidField("workload")),
    };
    Ok(ExecutionOffer {
        arch: value
            .arch
            .parse()
            .map_err(|_| E::InvalidField("offer.arch"))?,
        workload,
        features: decode_features(&value.features)?,
        disk_classes: value
            .disk_classes
            .iter()
            .map(decode_disk)
            .collect::<Result<_, _>>()?,
    })
}

fn decode_provider(value: i32) -> Result<ExecutionProvider, ExecutionWireError> {
    match wire::ExecutionProvider::try_from(value) {
        Ok(wire::ExecutionProvider::Kvm) => Ok(ExecutionProvider::Kvm),
        Ok(wire::ExecutionProvider::Podman) => Ok(ExecutionProvider::Podman),
        Ok(wire::ExecutionProvider::Kubernetes) => Ok(ExecutionProvider::Kubernetes),
        Ok(wire::ExecutionProvider::Unspecified) | Err(_) => {
            Err(ExecutionWireError::InvalidField("provider"))
        }
    }
}

fn decode_class(value: i32) -> Result<ExecutionClass, ExecutionWireError> {
    match wire::ExecutionClass::try_from(value) {
        Ok(wire::ExecutionClass::Kvm) => Ok(ExecutionClass::Kvm),
        Ok(wire::ExecutionClass::Container) => Ok(ExecutionClass::Container),
        Ok(wire::ExecutionClass::Kata) => Ok(ExecutionClass::Kata),
        Ok(wire::ExecutionClass::Unspecified) | Err(_) => {
            Err(ExecutionWireError::InvalidField("execution_class"))
        }
    }
}

const fn encode_format(value: PackageFormat) -> wire::PackageFormat {
    match value {
        PackageFormat::Rpm => wire::PackageFormat::Rpm,
        PackageFormat::Deb => wire::PackageFormat::Deb,
        PackageFormat::Arch => wire::PackageFormat::Arch,
        PackageFormat::Apk => wire::PackageFormat::Apk,
    }
}

fn decode_format(value: i32) -> Result<PackageFormat, ExecutionWireError> {
    match wire::PackageFormat::try_from(value) {
        Ok(wire::PackageFormat::Rpm) => Ok(PackageFormat::Rpm),
        Ok(wire::PackageFormat::Deb) => Ok(PackageFormat::Deb),
        Ok(wire::PackageFormat::Arch) => Ok(PackageFormat::Arch),
        Ok(wire::PackageFormat::Apk) => Ok(PackageFormat::Apk),
        Ok(wire::PackageFormat::Unspecified) | Err(_) => {
            Err(ExecutionWireError::InvalidField("format"))
        }
    }
}

const fn encode_isolation(value: IsolationPolicy) -> wire::IsolationPolicy {
    match value {
        IsolationPolicy::Any => wire::IsolationPolicy::Any,
        IsolationPolicy::Vm => wire::IsolationPolicy::Vm,
        IsolationPolicy::Kvm => wire::IsolationPolicy::Kvm,
    }
}

fn decode_isolation(value: i32) -> Result<IsolationPolicy, ExecutionWireError> {
    match wire::IsolationPolicy::try_from(value) {
        Ok(wire::IsolationPolicy::Any) => Ok(IsolationPolicy::Any),
        Ok(wire::IsolationPolicy::Vm) => Ok(IsolationPolicy::Vm),
        Ok(wire::IsolationPolicy::Kvm) => Ok(IsolationPolicy::Kvm),
        Ok(wire::IsolationPolicy::Unspecified) | Err(_) => {
            Err(ExecutionWireError::InvalidField("isolation"))
        }
    }
}

pub(crate) const fn encode_release(value: YoctoRelease) -> wire::YoctoRelease {
    match value {
        YoctoRelease::Scarthgap => wire::YoctoRelease::Scarthgap,
    }
}

fn decode_release(value: i32) -> Result<YoctoRelease, ExecutionWireError> {
    match wire::YoctoRelease::try_from(value) {
        Ok(wire::YoctoRelease::Scarthgap) => Ok(YoctoRelease::Scarthgap),
        Ok(wire::YoctoRelease::Unspecified) | Err(_) => {
            Err(ExecutionWireError::InvalidField("yocto.release"))
        }
    }
}

const fn encode_feature(value: ExecutionFeature) -> wire::ExecutionFeature {
    match value {
        ExecutionFeature::PesignFollowup => wire::ExecutionFeature::PesignFollowup,
    }
}

fn encode_features(values: &[ExecutionFeature]) -> Vec<i32> {
    values
        .iter()
        .copied()
        .map(|value| encode_feature(value).into())
        .collect()
}

fn decode_features(values: &[i32]) -> Result<Vec<ExecutionFeature>, ExecutionWireError> {
    values
        .iter()
        .map(|&value| match wire::ExecutionFeature::try_from(value) {
            Ok(wire::ExecutionFeature::PesignFollowup) => Ok(ExecutionFeature::PesignFollowup),
            Ok(wire::ExecutionFeature::Unspecified) | Err(_) => {
                Err(ExecutionWireError::InvalidField("features"))
            }
        })
        .collect()
}

const fn encode_disk(value: DiskClass) -> wire::ExecutionDiskClass {
    match value {
        DiskClass::Fixed { bytes } => wire::ExecutionDiskClass {
            fixed_bytes: bytes,
            dynamic: None,
        },
        DiskClass::Dynamic {
            min_bytes,
            max_bytes,
            step_bytes,
        } => wire::ExecutionDiskClass {
            fixed_bytes: 0,
            dynamic: Some(wire::ExecutionDiskRange {
                min_bytes,
                max_bytes,
                step_bytes,
            }),
        },
    }
}

fn decode_disk(value: &wire::ExecutionDiskClass) -> Result<DiskClass, ExecutionWireError> {
    match (value.fixed_bytes, &value.dynamic) {
        (0, Some(range)) => Ok(DiskClass::Dynamic {
            min_bytes: range.min_bytes,
            max_bytes: range.max_bytes,
            step_bytes: range.step_bytes,
        }),
        (bytes, None) if bytes != 0 => Ok(DiskClass::Fixed { bytes }),
        _ => Err(ExecutionWireError::InvalidField("disk_classes")),
    }
}
