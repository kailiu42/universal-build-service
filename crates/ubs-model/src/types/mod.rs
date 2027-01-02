//! Validated OBS identifiers and shared domain values.

mod enums;
mod execution;
mod hash;
mod name;
mod producer;
mod prpa;
mod recipe;
mod resources;
mod rev;
mod sysrq;
mod transfer;

pub use enums::{
    BlockMode, BuildOutcome, FlagKind, FlagState, GlobalRole, LinkedBuildMode, LocalRole,
    PackageCode, ProjectKind, PublishCode, RebuildMode, RepoStateCode, TriggerOperation,
};
pub use execution::{
    DiskClass, ExecutionCapabilities, ExecutionFeature, ExecutionOffer, ExecutionProvider,
    ExecutionRejection, ExecutionRequirement, ExecutionSession, FrozenWorkload,
    InvalidExecutionCapabilities, OfferedWorkload, PackageFormat, YoctoExecutor,
};
pub use hash::{Md5, Sha256, SrcMd5};
pub use name::{
    Arch, FileName, GroupTitle, KNOWN_ARCHS, Login, MultibuildName, NameError, NameKind,
    NameReason, PackageName, ProjectName, RepoName,
};
pub use producer::Producer;
pub use prpa::{Prp, Prpa};
pub use recipe::{RecipeType, RepositoryFormat};
pub use resources::{
    EffectivePolicy, ExecutionClass, ExecutionProviderPolicy, FailureClass, FailureResolution,
    GrantRecord, InvalidExecutionClass, InvalidExecutionProviderPolicy, InvalidFailureClass,
    InvalidWaitReason, ResourceGrant, ResourcePolicy, ResourceProfile, ResourceTelemetry,
    ResourceVector, RetryState, TelemetryMetadata, WaitReason,
};
pub use rev::{
    Attempt, InvalidId, JobId, LeaseId, LinkRev, PublicationGeneration, RepositoryId, Rev, RevSpec,
    TriggerInvocationId, TriggerTokenId, VRev,
};
pub use sysrq::{InvalidSysrqKey, SysrqKey};
pub use transfer::{TransferKind, TransferState};
