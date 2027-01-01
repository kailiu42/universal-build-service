use std::{collections::BTreeMap, sync::Arc};

use ubs_buildrecipe::{prjconf::RepositoryFormat, recipe::RecipeType};
use ubs_db::build::{
    jobs::{WaitingJob, WaitingYoctoJob, YoctoDispatchSpec},
    scheduling::WaitDiagnostic,
};
use ubs_model::{
    types::{
        Arch, DiskClass, EffectivePolicy, ExecutionFeature, ExecutionOffer, ExecutionRejection,
        ExecutionRequirement, ExecutionSession, FrozenWorkload, OfferedWorkload, PackageFormat,
        ResourceVector, SizingMode, WaitReason, YoctoExecutor, YoctoTaskSchema,
    },
    xml::BuildInfo,
    yocto::{YoctoExecution, YoctoJobMode, YoctoRelease},
};
use ubs_proto::{
    execution::{Selection, is_reserved_workload_label},
    worker::v1::{self as wire, YoctoTask},
    yocto::PREPARE_SCHEMA_V1,
};

use super::SessionProfile;
use crate::{Gateway, capability, inputs, lease, pesign};

const PACKAGE_FORMATS: [RepositoryFormat; 4] = [
    RepositoryFormat::Rpm,
    RepositoryFormat::Debian,
    RepositoryFormat::Arch,
    RepositoryFormat::Apk,
];

fn package_format(format: RepositoryFormat) -> PackageFormat {
    match format {
        RepositoryFormat::Rpm => PackageFormat::Rpm,
        RepositoryFormat::Debian => PackageFormat::Deb,
        RepositoryFormat::Arch => PackageFormat::Arch,
        RepositoryFormat::Apk => PackageFormat::Apk,
    }
}

/// The pricing hint can rule out a known mismatch, but is not a dispatch authorization.
pub(crate) fn supports_package_candidate(
    recipe: Option<&str>,
    target: &Arch,
    worker: &SessionProfile,
) -> bool {
    let format = recipe.and_then(|name| {
        PACKAGE_FORMATS
            .iter()
            .copied()
            .find(|format| format.recipe() == name)
            .map(package_format)
    });
    worker.execution.offers().iter().any(|offer| {
        &offer.arch == target
            && matches!(offer.workload, OfferedWorkload::Package { format: offered }
                if recipe.is_none() || format == Some(offered))
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RouteError {
    Policy(WaitReason),
    UnfrozenBootstrap,
    Badhost,
}

impl RouteError {
    pub(crate) fn wait_reason(self) -> WaitReason {
        match self {
            Self::Policy(reason) => reason,
            Self::UnfrozenBootstrap => WaitReason::Capabilities,
            Self::Badhost => WaitReason::NoWorker,
        }
    }
}

/// The scheduler freezes the format and boot evidence independently of provider.
pub(crate) struct PackageRoute {
    format: Option<PackageFormat>,
    declares_bootstrap: bool,
    pinned_bootstrap: bool,
    unfrozen_rebuild: bool,
}

impl PackageRoute {
    pub(crate) fn from_info(info: &BuildInfo, target: &Arch) -> Self {
        let evidence = capability::build_arch(info)
            .ok()
            .filter(|arch| *arch == target)
            .and_then(|arch| inputs::bootstrap_evidence(info, arch).ok());
        let recipe = info
            .file
            .as_deref()
            .filter(|name| !name.is_empty())
            .or(info.specfile.as_deref())
            .and_then(|name| RecipeType::from_recipe_name(name.as_bytes()));
        let format = match (evidence.map(|(format, _, _)| format), recipe) {
            (Some(RepositoryFormat::Rpm), Some(RecipeType::Spec)) => Some(PackageFormat::Rpm),
            (Some(RepositoryFormat::Debian), Some(RecipeType::Dsc)) => Some(PackageFormat::Deb),
            (Some(RepositoryFormat::Arch), Some(RecipeType::Arch)) => Some(PackageFormat::Arch),
            (Some(RepositoryFormat::Apk), Some(RecipeType::Apk)) => Some(PackageFormat::Apk),
            _ => None,
        };
        Self {
            format,
            declares_bootstrap: evidence.is_some_and(|(_, declared, _)| declared),
            pinned_bootstrap: evidence.is_some_and(|(_, _, pinned)| pinned),
            unfrozen_rebuild: inputs::missing_rebuild_pins(info, target),
        }
    }

    pub(crate) fn admit(
        &self,
        target: &Arch,
        policy: &EffectivePolicy,
        worker: &SessionProfile,
        charged: ResourceVector,
        requires_pesign: bool,
        badhost: bool,
    ) -> Result<Selection, RouteError> {
        self.check(
            target,
            policy,
            worker,
            GrantDisk::Exact(charged),
            requires_pesign,
            badhost,
        )
        .map(|(offer, _)| selection(worker, offer, policy, pesign_features(requires_pesign)))
    }

    pub(crate) fn admit_priced(
        &self,
        target: &Arch,
        policy: &EffectivePolicy,
        worker: &SessionProfile,
        charged: &mut ResourceVector,
        max_disk: u64,
        requires_pesign: bool,
    ) -> Result<Selection, RouteError> {
        let disk = GrantDisk::Bounds {
            min: charged.disk_bytes,
            max: max_disk,
        };
        let (offer, disk_bytes) =
            self.check(target, policy, worker, disk, requires_pesign, false)?;
        charged.disk_bytes = disk_bytes;
        Ok(selection(
            worker,
            offer,
            policy,
            pesign_features(requires_pesign),
        ))
    }

    fn check<'a>(
        &self,
        target: &Arch,
        policy: &EffectivePolicy,
        worker: &'a SessionProfile,
        disk: GrantDisk,
        requires_pesign: bool,
        badhost: bool,
    ) -> Result<(&'a ExecutionOffer, u64), RouteError> {
        JobLane::Package.admit(target, policy, worker)?;
        let format = self
            .format
            .ok_or(RouteError::Policy(WaitReason::Capabilities))?;
        if self.unfrozen_rebuild || self.declares_bootstrap && !self.pinned_bootstrap {
            return Err(RouteError::UnfrozenBootstrap);
        }
        let query = Query {
            target,
            policy,
            worker,
            disk,
            badhost,
            features: pesign_features(requires_pesign),
        };
        query.check(FrozenWorkload::Package {
            format,
            project_boot_verified: self.pinned_bootstrap,
        })
    }
}

fn pesign_features(required: bool) -> &'static [ExecutionFeature] {
    if required {
        &[ExecutionFeature::PesignFollowup]
    } else {
        &[]
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum JobLane {
    Package,
    Yocto,
}

impl JobLane {
    pub(crate) const ALL: [Self; 2] = [Self::Package, Self::Yocto];

    pub(crate) fn supports(self, target: &Arch, worker: &SessionProfile) -> bool {
        worker.execution.offers().iter().any(|offer| {
            &offer.arch == target
                && self
                    == match offer.workload {
                        OfferedWorkload::Package { .. } => Self::Package,
                        OfferedWorkload::Yocto { .. } => Self::Yocto,
                    }
        })
    }

    pub(crate) fn admit(
        self,
        target: &Arch,
        policy: &EffectivePolicy,
        worker: &SessionProfile,
    ) -> Result<(), RouteError> {
        if !policy
            .isolation_policy
            .admits(worker.execution.execution_class())
        {
            return Err(RouteError::Policy(WaitReason::Isolation));
        }
        if policy
            .worker_pool
            .as_ref()
            .is_some_and(|pool| pool != &worker.pool)
        {
            return Err(RouteError::Policy(WaitReason::WorkerPool));
        }
        // An old policy constraint must be migrated, not silently treated as granted.
        if policy
            .capabilities
            .iter()
            .any(|label| is_reserved_workload_label(label))
            || !policy.capabilities.is_subset(&worker.capabilities)
            || !self.supports(target, worker)
        {
            return Err(RouteError::Policy(WaitReason::Capabilities));
        }
        Ok(())
    }
}

/// Cheap rejection filter for maintenance; never authorizes a lease.
pub(crate) fn registered_policy_prefilter(
    policy: &EffectivePolicy,
    worker: &ubs_db::build::workers::WorkerHello,
) -> bool {
    worker.protocol_revision == ubs_proto::WORKER_PROTOCOL_REVISION
        && worker
            .execution_class
            .is_some_and(|class| policy.isolation_policy.admits(class))
        && policy
            .worker_pool
            .as_ref()
            .is_none_or(|pool| pool == &worker.pool)
        && !policy
            .capabilities
            .iter()
            .any(|label| is_reserved_workload_label(label))
        && policy.capabilities.is_subset(&worker.capabilities)
}

pub(crate) fn admit_yocto(
    task: &YoctoTask,
    target: &Arch,
    policy: &EffectivePolicy,
    worker: &SessionProfile,
    charged: ResourceVector,
    badhost: bool,
) -> Result<Selection, RouteError> {
    if task.mode() != wire::YoctoMode::Batch {
        return Err(RouteError::Policy(WaitReason::Capabilities));
    }
    let context = task
        .execution
        .as_ref()
        .ok_or(RouteError::UnfrozenBootstrap)?;
    let release = match wire::YoctoRelease::try_from(context.release) {
        Ok(wire::YoctoRelease::Scarthgap) => YoctoRelease::Scarthgap,
        _ => return Err(RouteError::UnfrozenBootstrap),
    };
    let executor = executor(release, &context.executor_image)?;
    let schema = YoctoTaskSchema::try_from(task.schema_version)
        .map_err(|_| RouteError::UnfrozenBootstrap)?;
    admit_active_yocto(
        FrozenWorkload::Yocto {
            executor: &executor,
            task_schema: schema,
        },
        target,
        policy,
        worker,
        charged,
        badhost,
    )
}

pub(crate) fn admit_preparation(
    execution: &YoctoExecution,
    target: &Arch,
    policy: &EffectivePolicy,
    worker: &SessionProfile,
    charged: ResourceVector,
    badhost: bool,
) -> Result<Selection, RouteError> {
    let executor = executor(execution.release, &execution.executor_image)?;
    admit_active_yocto(
        FrozenWorkload::YoctoPrepare {
            executor: &executor,
            schema_version: PREPARE_SCHEMA_V1,
        },
        target,
        policy,
        worker,
        charged,
        badhost,
    )
}

fn admit_active_yocto(
    workload: FrozenWorkload<'_>,
    target: &Arch,
    policy: &EffectivePolicy,
    worker: &SessionProfile,
    charged: ResourceVector,
    badhost: bool,
) -> Result<Selection, RouteError> {
    Query {
        target,
        policy,
        worker,
        disk: GrantDisk::Exact(charged),
        features: &[],
        badhost,
    }
    .yocto(workload)
    .map(|(offer, _)| selection(worker, offer, policy, &[]))
}

pub(crate) fn admit_yocto_spec(
    spec: &YoctoDispatchSpec,
    target: &Arch,
    policy: &EffectivePolicy,
    worker: &SessionProfile,
    charged: &mut ResourceVector,
    max_disk: u64,
) -> Result<Selection, RouteError> {
    let query = Query {
        target,
        policy,
        worker,
        disk: GrantDisk::Bounds {
            min: charged.disk_bytes,
            max: max_disk,
        },
        features: &[],
        badhost: false,
    };
    let (offer, disk_bytes) = query.yocto_spec(spec)?;
    charged.disk_bytes = disk_bytes;
    Ok(selection(worker, offer, policy, &[]))
}

fn executor(release: YoctoRelease, image: &str) -> Result<YoctoExecutor, RouteError> {
    let manifest_digest = image
        .strip_prefix("sha256:")
        .and_then(|digest| digest.parse().ok())
        .ok_or(RouteError::UnfrozenBootstrap)?;
    Ok(YoctoExecutor {
        release,
        manifest_digest,
    })
}

#[derive(Clone, Copy)]
enum GrantDisk {
    Exact(ResourceVector),
    /// No priced grant yet; find a class with an allocation inside these bounds.
    Bounds {
        min: u64,
        max: u64,
    },
}

fn price_disk(class: DiskClass, min: u64, max: u64) -> Option<u64> {
    match class {
        DiskClass::Fixed { bytes } => (min..=max).contains(&bytes).then_some(bytes),
        DiskClass::Dynamic {
            min_bytes,
            max_bytes,
            step_bytes,
        } => {
            let steps = min.saturating_sub(min_bytes).div_ceil(step_bytes);
            let bytes = min_bytes.checked_add(steps.checked_mul(step_bytes)?)?;
            (bytes <= max.min(max_bytes)).then_some(bytes)
        }
    }
}

struct Query<'a, 'requirements> {
    target: &'requirements Arch,
    policy: &'requirements EffectivePolicy,
    worker: &'a SessionProfile,
    disk: GrantDisk,
    features: &'requirements [ExecutionFeature],
    badhost: bool,
}

impl<'a> Query<'a, '_> {
    fn yocto_spec(
        &self,
        spec: &YoctoDispatchSpec,
    ) -> Result<(&'a ExecutionOffer, u64), RouteError> {
        match spec {
            YoctoDispatchSpec::Build(spec) => {
                if spec.mode != YoctoJobMode::Batch {
                    return Err(RouteError::Policy(WaitReason::Capabilities));
                }
                let context = spec
                    .execution
                    .as_ref()
                    .ok_or(RouteError::UnfrozenBootstrap)?;
                self.yocto(FrozenWorkload::Yocto {
                    executor: &executor(context.release, &context.executor_image)?,
                    task_schema: if spec.check_disabled_units.is_empty() {
                        YoctoTaskSchema::V1
                    } else {
                        YoctoTaskSchema::V2
                    },
                })
            }
            YoctoDispatchSpec::Prepare(spec) => self.yocto(FrozenWorkload::YoctoPrepare {
                executor: &executor(spec.release, &spec.executor_image)?,
                schema_version: PREPARE_SCHEMA_V1,
            }),
        }
    }

    fn yocto(&self, workload: FrozenWorkload<'_>) -> Result<(&'a ExecutionOffer, u64), RouteError> {
        JobLane::Yocto.admit(self.target, self.policy, self.worker)?;
        self.check(workload)
    }

    fn check(&self, workload: FrozenWorkload<'_>) -> Result<(&'a ExecutionOffer, u64), RouteError> {
        let worker = self.worker;
        let session = ExecutionSession {
            capabilities: &worker.execution,
            pool: &worker.pool,
            policy_labels: &worker.capabilities,
            badhost: self.badhost,
        };
        let required = ExecutionRequirement {
            arch: self.target,
            workload,
            required_features: self.features,
            charged: match self.disk {
                GrantDisk::Exact(charged) => charged,
                GrantDisk::Bounds { .. } => ResourceVector::default(),
            },
            authorized_pool: &worker.pool,
            policy: self.policy,
        };
        let route_error = |error| match error {
            ExecutionRejection::ProjectBoot => RouteError::UnfrozenBootstrap,
            ExecutionRejection::Badhost => RouteError::Badhost,
            ExecutionRejection::DiskClass => RouteError::Policy(WaitReason::Capacity),
            _ => RouteError::Policy(WaitReason::Capabilities),
        };
        let GrantDisk::Bounds { min, max } = self.disk else {
            return session
                .select(&required)
                .map(|offer| (offer, required.charged.disk_bytes))
                .map_err(route_error);
        };
        session.check_session(&required).map_err(route_error)?;
        let mut matched = false;
        let mut best: Option<(&ExecutionOffer, u64)> = None;
        for offer in worker
            .execution
            .offers()
            .iter()
            .filter(|offer| offer.matches(&required))
        {
            matched = true;
            if let Some(bytes) = offer
                .disk_classes
                .iter()
                .filter_map(|&class| price_disk(class, min, max))
                .min()
                && best.is_none_or(|(_, charge)| bytes < charge)
            {
                best = Some((offer, bytes));
                if bytes == min {
                    break;
                }
            }
        }
        best.ok_or(RouteError::Policy(if matched {
            WaitReason::Capacity
        } else {
            WaitReason::Capabilities
        }))
    }
}

fn selection(
    worker: &SessionProfile,
    offer: &ExecutionOffer,
    policy: &EffectivePolicy,
    features: &[ExecutionFeature],
) -> Selection {
    Selection {
        provider: worker.execution.provider(),
        execution_class: worker.execution.execution_class(),
        offer: offer.clone(),
        required_features: features.to_vec(),
        isolation: policy.isolation_policy,
        pool: worker.pool.clone(),
    }
}

/// Clips retry floors only to policy ceilings, never to the capacity of a worker.
pub(crate) fn retry_floor(policy: &EffectivePolicy, floor: ResourceVector) -> ResourceVector {
    ResourceVector {
        cpu_millis: floor.cpu_millis.min(policy.cap_cpu.unwrap_or(u64::MAX)),
        memory_bytes: floor
            .memory_bytes
            .min(policy.cap_memory.unwrap_or(u64::MAX)),
        disk_bytes: floor.disk_bytes.min(policy.cap_disk.unwrap_or(u64::MAX)),
    }
}

pub(crate) fn has_retry_capacity(worker: &SessionProfile, floor: ResourceVector) -> bool {
    worker
        .effective_capacity()
        .is_some_and(|capacity| lease::fits(floor, capacity))
}

pub(crate) fn wait_reason(
    job: &WaitingJob,
    workers: &[Arc<SessionProfile>],
    g: &Gateway,
) -> Option<WaitDiagnostic> {
    let Some(info) = &job.buildinfo else {
        return Some(WaitDiagnostic::UnfrozenInputs);
    };
    let route = PackageRoute::from_info(info, &job.arch);
    let Some(pesign) = pesign::required_for_info(g, info, job.pesign_followup) else {
        return Some(WaitReason::Capabilities.into());
    };
    classify_wait(&job.arch, &job.active_badhosts, workers, |worker| {
        JobLane::Package.admit(&job.arch, &job.policy, worker)?;
        let disk = diagnostic_disk(g, worker, &job.policy, job.resource_floor, JobLane::Package)?;
        route
            .check(&job.arch, &job.policy, worker, disk, pesign, false)
            .map(|_| ())
    })
}

pub(crate) fn yocto_wait_reason(
    job: &WaitingYoctoJob,
    workers: &[Arc<SessionProfile>],
    g: &Gateway,
) -> Option<WaitDiagnostic> {
    let Some(spec) = &job.task_spec else {
        return Some(WaitDiagnostic::UnfrozenInputs);
    };
    job.domain.as_ref()?;
    classify_wait(&job.arch, &job.active_badhosts, workers, |worker| {
        JobLane::Yocto.admit(&job.arch, &job.policy, worker)?;
        let disk = diagnostic_disk(g, worker, &job.policy, job.resource_floor, JobLane::Yocto)?;
        let query = Query {
            target: &job.arch,
            policy: &job.policy,
            worker,
            disk,
            badhost: false,
            features: &[],
        };
        query.yocto_spec(spec)?;
        if job.domain_full {
            return Err(RouteError::Policy(WaitReason::Capacity));
        }
        Ok(())
    })
}

fn diagnostic_disk(
    g: &Gateway,
    worker: &SessionProfile,
    policy: &EffectivePolicy,
    floor: Option<ResourceVector>,
    lane: JobLane,
) -> Result<GrantDisk, RouteError> {
    let floor = retry_floor(policy, floor.unwrap_or_default());
    let mode = g.0.sizing.mode(&g.0.settings.sizing, &worker.pool);
    if mode == SizingMode::Enforce {
        if lane == JobLane::Package
            && !crate::sizing::fixed_package_fits(worker, policy, mode, floor)
        {
            return Err(RouteError::Policy(WaitReason::Capacity));
        }
        let capacity = worker
            .effective_capacity()
            .filter(|&capacity| lease::fits(floor, capacity))
            .ok_or(RouteError::Policy(WaitReason::Capacity))?;
        Ok(GrantDisk::Bounds {
            min: floor.disk_bytes,
            max: policy.cap_disk.unwrap_or(u64::MAX).min(capacity.disk_bytes),
        })
    } else {
        let charged =
            g.0.sizing
                .static_charge(worker, policy, lane == JobLane::Package, floor)
                .filter(|&charge| lease::fits(floor, charge))
                .ok_or(RouteError::Policy(WaitReason::Capacity))?;
        Ok(GrantDisk::Bounds {
            min: charged.disk_bytes,
            max: g.0.sizing.max_disk(worker, policy, SizingMode::Off),
        })
    }
}

pub(super) fn classify_wait(
    target: &Arch,
    active_badhosts: &BTreeMap<String, i64>,
    workers: &[Arc<SessionProfile>],
    admits: impl Fn(&SessionProfile) -> Result<(), RouteError>,
) -> Option<WaitDiagnostic> {
    let mut reason = None;
    let mut unfrozen = false;
    let mut excluded = BTreeMap::new();
    for worker in workers
        .iter()
        .filter(|worker| worker.build_arches.contains(target))
    {
        match admits(worker) {
            Ok(()) => {
                let generation = active_badhosts.get(&worker.worker_id)?;
                excluded.insert(worker.worker_id.clone(), *generation);
            }
            Err(error) => {
                unfrozen |= error == RouteError::UnfrozenBootstrap;
                let current = error.wait_reason();
                reason = Some(match reason {
                    None => current,
                    Some(old) if old == current => old,
                    Some(WaitReason::Capacity) => WaitReason::Capacity,
                    Some(_) if current == WaitReason::Capacity => WaitReason::Capacity,
                    Some(_) => WaitReason::Combined,
                });
            }
        }
    }
    if !excluded.is_empty() {
        Some(WaitDiagnostic::Badhost(excluded))
    } else if unfrozen && reason == Some(WaitReason::Capabilities) {
        Some(WaitDiagnostic::UnfrozenInputs)
    } else {
        Some(reason.unwrap_or(WaitReason::NoWorker).into())
    }
}
