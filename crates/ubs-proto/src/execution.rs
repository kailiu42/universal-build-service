//! Revision 4 execution declarations and canonical lease selection digests.

use std::fmt;

use sha2::{Digest, Sha256};
use thiserror::Error;
use ubs_model::types::{
    DiskClass, ExecutionCapabilities, ExecutionClass, ExecutionFeature, ExecutionOffer,
    ExecutionProvider, InvalidExecutionCapabilities, IsolationPolicy, OfferedWorkload,
    PackageFormat, YoctoExecutor, YoctoTaskSchema,
};
use ubs_model::yocto::YoctoRelease;

use crate::worker::v1 as wire;
use crate::{WORKER_PROTOCOL_REVISION, YOCTO_CAPABILITY};

/// Wire length of an opaque Kubernetes Package attempt recovery proof.
pub const RECOVERY_PROOF_BYTES: usize = 32;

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

    /// SHA-256 of the canonical selection preimage, independent of protobuf.
    #[must_use]
    pub fn digest(&self) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(b"ubs.worker.v1/selection/rev4\0");
        hash.update((encode_provider(self.provider) as i32).to_be_bytes());
        hash.update((encode_class(self.execution_class) as i32).to_be_bytes());
        hash_offer(&mut hash, &self.offer);
        hash_features(&mut hash, &self.required_features);
        hash.update((encode_isolation(self.isolation) as i32).to_be_bytes());
        hash_string(&mut hash, &self.pool);
        hash.finalize().into()
    }

    /// Check an optional proof without granting the caller recovery authority.
    ///
    /// # Errors
    ///
    /// Rejects a nonempty proof of the wrong length or attached to a selection
    /// other than Kubernetes Package.
    pub fn validate_recovery_proof(&self, proof: &[u8]) -> Result<(), ExecutionWireError> {
        if proof.is_empty()
            || (proof.len() == RECOVERY_PROOF_BYTES
                && self.provider == ExecutionProvider::Kubernetes
                && matches!(self.offer.workload, OfferedWorkload::Package { .. }))
        {
            return Ok(());
        }
        Err(ExecutionWireError::InvalidField("recovery_proof"))
    }
}

/// SHA-256 fingerprint of the complete canonical offer for deployment approval.
///
/// A fingerprint does not bind the offer to a provider, class, worker or pool.
#[must_use]
pub fn offer_digest(offer: &ExecutionOffer) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"ubs.worker.v1/offer/rev4\0");
    hash_offer(&mut hash, offer);
    hash.finalize().into()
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
}

impl fmt::Debug for AssignmentPayload<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Package(xml) => f
                .debug_struct("Package")
                .field("buildinfo_bytes", &xml.len())
                .finish(),
            Self::Yocto(task) => f.debug_tuple("Yocto").field(task).finish(),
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

    match (assignment.buildinfo.is_empty(), &assignment.yocto_task) {
        (false, None) => Ok(AssignmentPayload::Package(&assignment.buildinfo)),
        (true, Some(task)) => Ok(AssignmentPayload::Yocto(task)),
        (true, None) => Err(E::Missing),
        (false, Some(_)) => Err(E::Conflicting),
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
        } => (
            wire::ExecutionWorkload::Yocto,
            wire::PackageFormat::Unspecified,
            Some(wire::YoctoOffer {
                release: encode_release(executor.release).into(),
                manifest_digest: executor.manifest_digest.as_str().into(),
                task_schemas: task_schemas.iter().copied().map(u32::from).collect(),
            }),
        ),
    };
    wire::ExecutionOffer {
        arch: offer.arch.as_str().into(),
        workload: workload.into(),
        format: format.into(),
        profile_digest: offer.profile_digest.as_str().into(),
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
        profile_digest: value
            .profile_digest
            .parse()
            .map_err(|_| E::InvalidField("profile_digest"))?,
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
        YoctoRelease::Kirkstone => wire::YoctoRelease::Kirkstone,
        YoctoRelease::Scarthgap => wire::YoctoRelease::Scarthgap,
    }
}

fn decode_release(value: i32) -> Result<YoctoRelease, ExecutionWireError> {
    match wire::YoctoRelease::try_from(value) {
        Ok(wire::YoctoRelease::Kirkstone) => Ok(YoctoRelease::Kirkstone),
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

fn hash_offer(hash: &mut Sha256, offer: &ExecutionOffer) {
    hash_string(hash, offer.arch.as_str());
    match &offer.workload {
        OfferedWorkload::Package { format } => {
            hash.update((wire::ExecutionWorkload::Package as i32).to_be_bytes());
            hash.update((encode_format(*format) as i32).to_be_bytes());
        }
        OfferedWorkload::Yocto {
            executor,
            task_schemas,
        } => {
            hash.update((wire::ExecutionWorkload::Yocto as i32).to_be_bytes());
            hash.update((encode_release(executor.release) as i32).to_be_bytes());
            hash_string(hash, executor.manifest_digest.as_str());
            hash_set(hash, task_schemas, u32::from, |hash, schema| {
                hash.update(schema.to_be_bytes());
            });
        }
    }
    hash_string(hash, offer.profile_digest.as_str());
    hash_features(hash, &offer.features);
    hash_set(
        hash,
        &offer.disk_classes,
        disk_key,
        |hash, (kind, a, b, c)| {
            hash.update([kind]);
            hash.update(a.to_be_bytes());
            if kind == 2 {
                hash.update(b.to_be_bytes());
                hash.update(c.to_be_bytes());
            }
        },
    );
}

const fn disk_key(value: DiskClass) -> (u8, u64, u64, u64) {
    match value {
        DiskClass::Fixed { bytes } => (1, bytes, 0, 0),
        DiskClass::Dynamic {
            min_bytes,
            max_bytes,
            step_bytes,
        } => (2, min_bytes, max_bytes, step_bytes),
    }
}

fn hash_features(hash: &mut Sha256, values: &[ExecutionFeature]) {
    hash_set(
        hash,
        values,
        |feature| encode_feature(feature) as i32,
        |hash, feature| {
            hash.update(feature.to_be_bytes());
        },
    );
}

fn hash_string(hash: &mut Sha256, value: &str) {
    hash.update((value.len() as u64).to_be_bytes());
    hash.update(value.as_bytes());
}

fn hash_set<T: Copy, K: Ord>(
    hash: &mut Sha256,
    values: &[T],
    key: impl Fn(T) -> K,
    encode: impl Fn(&mut Sha256, K),
) {
    match values {
        [] => hash.update(0u64.to_be_bytes()),
        [only] => {
            hash.update(1u64.to_be_bytes());
            encode(hash, key(*only));
        }
        _ => {
            let mut keys: Vec<_> = values.iter().copied().map(key).collect();
            keys.sort_unstable();
            keys.dedup();
            hash.update((keys.len() as u64).to_be_bytes());
            for value in keys {
                encode(hash, value);
            }
        }
    }
}
