use std::{collections::BTreeMap, sync::Arc};

use ubs_buildrecipe::{prjconf::RepositoryFormat, recipe::RecipeType};
use ubs_db::build::{
    jobs::{PricedCandidate, WaitingJob, WaitingYoctoJob, YoctoDispatchSpec},
    scheduling::WaitDiagnostic,
};
use ubs_model::{
    types::{
        Arch, DiskClass, EffectivePolicy, ExecutionFeature, ExecutionOffer, ExecutionRejection,
        ExecutionRequirement, ExecutionSession, FrozenWorkload, GrantRecord, OfferedWorkload,
        PackageFormat, ResourceVector, WaitReason, YoctoExecutor, YoctoTaskSchema,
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
use crate::{Gateway, capability, inputs, pesign};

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
        JobLane::Package.admit(target, policy, worker)?;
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

    fn check<'a>(
        &self,
        target: &Arch,
        policy: &EffectivePolicy,
        worker: &'a SessionProfile,
        disk: GrantDisk,
        requires_pesign: bool,
        badhost: bool,
    ) -> Result<(&'a ExecutionOffer, u64), RouteError> {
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
    JobLane::Yocto.admit(target, policy, worker)?;
    Query {
        target,
        policy,
        worker,
        disk: GrantDisk::Exact(charged),
        features: &[],
        badhost,
    }
    .check(workload)
    .map(|(offer, _)| selection(worker, offer, policy, &[]))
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
                self.check(FrozenWorkload::Yocto {
                    executor: &executor(context.release, &context.executor_image)?,
                    task_schema: if spec.check_disabled_units.is_empty() {
                        YoctoTaskSchema::V1
                    } else {
                        YoctoTaskSchema::V2
                    },
                })
            }
            YoctoDispatchSpec::Prepare(spec) => self.check(FrozenWorkload::YoctoPrepare {
                executor: &executor(spec.release, &spec.executor_image)?,
                schema_version: PREPARE_SCHEMA_V1,
            }),
        }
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

pub(crate) fn quote_package(
    g: &Gateway,
    candidate: &PricedCandidate,
    target: &Arch,
    worker: &SessionProfile,
    free: ResourceVector,
) -> Result<(GrantRecord, Selection), RouteError> {
    let (grant, offer, features) = price_package(g, candidate, target, worker, free)?;
    Ok((grant, selection(worker, offer, &candidate.policy, features)))
}

fn price_package<'a>(
    g: &Gateway,
    candidate: &PricedCandidate,
    target: &Arch,
    worker: &'a SessionProfile,
    free: ResourceVector,
) -> Result<(GrantRecord, &'a ExecutionOffer, &'static [ExecutionFeature]), RouteError> {
    JobLane::Package.admit(target, &candidate.policy, worker)?;
    let info = candidate
        .buildinfo
        .as_ref()
        .ok_or(RouteError::UnfrozenBootstrap)?;
    let requires_pesign = pesign::required_for_info(g, info, candidate.pesign_followup)
        .ok_or(RouteError::Policy(WaitReason::Capabilities))?;
    let route = PackageRoute::from_info(info, target);
    let (grant, offer) = fund(g, candidate, worker, free, |disk| {
        route.check(
            target,
            &candidate.policy,
            worker,
            disk,
            requires_pesign,
            false,
        )
    })?;
    Ok((grant, offer, pesign_features(requires_pesign)))
}

pub(crate) fn quote_yocto(
    g: &Gateway,
    candidate: &PricedCandidate<String>,
    spec: &YoctoDispatchSpec,
    target: &Arch,
    worker: &SessionProfile,
    free: ResourceVector,
) -> Result<(GrantRecord, Selection), RouteError> {
    let (grant, offer) = price_yocto(g, candidate, spec, target, worker, free)?;
    Ok((grant, selection(worker, offer, &candidate.policy, &[])))
}

fn price_yocto<'a>(
    g: &Gateway,
    candidate: &PricedCandidate<String>,
    spec: &YoctoDispatchSpec,
    target: &Arch,
    worker: &'a SessionProfile,
    free: ResourceVector,
) -> Result<(GrantRecord, &'a ExecutionOffer), RouteError> {
    JobLane::Yocto.admit(target, &candidate.policy, worker)?;
    fund(g, candidate, worker, free, |disk| {
        let query = Query {
            target,
            policy: &candidate.policy,
            worker,
            disk,
            badhost: false,
            features: &[],
        };
        query.yocto_spec(spec)
    })
}

fn fund<'a, P>(
    g: &Gateway,
    candidate: &PricedCandidate<P>,
    worker: &'a SessionProfile,
    free: ResourceVector,
    route: impl FnOnce(GrantDisk) -> Result<(&'a ExecutionOffer, u64), RouteError>,
) -> Result<(GrantRecord, &'a ExecutionOffer), RouteError> {
    let max_disk = g.0.sizing.max_disk(worker, &candidate.policy);
    let grant = g.0.sizing.quote(candidate, worker, free);
    let disk = match &grant {
        Some(grant) => GrantDisk::Bounds {
            min: grant.actual.charged.disk_bytes,
            max: max_disk.min(free.disk_bytes),
        },
        // Preserve exact input and offer diagnostics even on a worker whose
        // current credit cannot fund this workload.
        None => GrantDisk::Bounds {
            min: 0,
            max: max_disk,
        },
    };
    let (offer, disk_bytes) = route(disk)?;
    let mut grant = grant.ok_or(RouteError::Policy(WaitReason::Capacity))?;
    grant.actual.charged.disk_bytes = disk_bytes;
    Ok((grant, offer))
}

pub(crate) struct WorkerSnapshot {
    pub(crate) profile: Arc<SessionProfile>,
    pub(crate) free: ResourceVector,
}

pub(crate) fn wait_reason(
    job: &WaitingJob,
    workers: &[WorkerSnapshot],
    g: &Gateway,
) -> Option<WaitDiagnostic> {
    if job.candidate.buildinfo.is_none() {
        return Some(WaitDiagnostic::UnfrozenInputs);
    }
    classify_wait(&job.arch, &job.active_badhosts, workers, |worker| {
        price_package(g, &job.candidate, &job.arch, &worker.profile, worker.free).map(|_| ())
    })
}

pub(crate) fn yocto_wait_reason(
    job: &WaitingYoctoJob,
    workers: &[WorkerSnapshot],
    g: &Gateway,
) -> Option<WaitDiagnostic> {
    let Some(spec) = &job.task_spec else {
        return Some(WaitDiagnostic::UnfrozenInputs);
    };
    job.domain.as_ref()?;
    classify_wait(&job.arch, &job.active_badhosts, workers, |worker| {
        price_yocto(
            g,
            &job.candidate,
            spec,
            &job.arch,
            &worker.profile,
            worker.free,
        )?;
        if job.domain_full {
            return Err(RouteError::Policy(WaitReason::Capacity));
        }
        Ok(())
    })
}

pub(super) fn classify_wait(
    target: &Arch,
    active_badhosts: &BTreeMap<String, i64>,
    workers: &[WorkerSnapshot],
    admits: impl Fn(&WorkerSnapshot) -> Result<(), RouteError>,
) -> Option<WaitDiagnostic> {
    let mut reason = None;
    let mut unfrozen = false;
    let mut excluded = BTreeMap::new();
    for worker in workers
        .iter()
        .filter(|worker| worker.profile.build_arches.contains(target))
    {
        match admits(worker) {
            Ok(()) => {
                let generation = active_badhosts.get(&worker.profile.worker_id)?;
                excluded.insert(worker.profile.worker_id.clone(), *generation);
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
