//! Resource quotes against the current worker's execution capabilities and free budget.

use std::{collections::BTreeMap, num::NonZeroU64};

use ubs_config::components::{PoolSizingConfig, SizingSettings};
use ubs_db::build::jobs::PricedCandidate;
use ubs_model::types::{
    EffectivePolicy, ExecutionProvider, GrantRecord, ResourceGrant, ResourceVector,
};
use ubs_sizing::{Allocation, FixedShape, allocate};

use crate::{lease, matching::SessionProfile};

const MIB: u64 = 1 << 20;
const KVM_MEMORY_GRANULARITY: NonZeroU64 = NonZeroU64::new(MIB).expect("positive MiB");

#[derive(Clone, Copy)]
struct PoolDefaults {
    resources: ResourceVector,
    max_jobs: u32,
}

impl From<&PoolSizingConfig> for PoolDefaults {
    fn from(config: &PoolSizingConfig) -> Self {
        let max_jobs = config.max_jobs.get();
        Self {
            resources: ResourceVector {
                cpu_millis: u64::from(max_jobs) * 1_000,
                memory_bytes: config.default_memory_bytes.get(),
                disk_bytes: config.default_disk_bytes.get(),
            },
            max_jobs,
        }
    }
}

pub(crate) struct Sizing {
    default: PoolDefaults,
    pools: BTreeMap<String, PoolDefaults>,
}

impl Sizing {
    pub(crate) fn new(settings: &SizingSettings) -> Self {
        Self {
            default: (&PoolSizingConfig::default()).into(),
            pools: settings
                .pools
                .iter()
                .map(|(pool, config)| (pool.clone(), config.into()))
                .collect(),
        }
    }

    pub(crate) fn quote<P>(
        &self,
        candidate: &PricedCandidate<P>,
        worker: &SessionProfile,
        free: ResourceVector,
    ) -> Option<GrantRecord> {
        let package = candidate.buildinfo.is_some();
        let fixed = if package {
            worker.fixed_package_resources.map(|shape| FixedShape {
                cpu_request_millis: shape.cpu_request_millis,
                cpu_limit_millis: shape.cpu_limit_millis,
                memory_bytes: shape.memory_bytes,
            })
        } else {
            None
        };
        let total = self.capacity(worker);
        let defaults = self.pools.get(&worker.pool).unwrap_or(&self.default);
        let provider = worker.execution.provider();
        let (memory_min, disk_min, runtime_jobs) = match (provider, package) {
            // Native Package guests need enough RAM and disk for QEMU's minimum geometry.
            (ExecutionProvider::Kvm, true) => (MIB, 8 * MIB, u32::MAX),
            // Yocto reserves a quarter of the disk outside its minimum guest workspace.
            (ExecutionProvider::Kvm, false) => (128 * MIB, (128 * MIB).div_ceil(3) * 4, 255),
            (ExecutionProvider::Podman, _) => (1, 1, 4096),
            (ExecutionProvider::Kubernetes, _) => (1, 1, u32::MAX),
        };
        let worker_jobs = worker
            .hardware
            .as_ref()
            .map(|hardware| hardware.jobs)
            .filter(|&jobs| jobs != 0)
            .unwrap_or(u32::MAX);
        let actual = allocate(Allocation {
            defaults: defaults.resources,
            runtime_minimum: ResourceVector {
                cpu_millis: 0,
                memory_bytes: memory_min,
                disk_bytes: disk_min,
            },
            memory_granularity: if provider == ExecutionProvider::Kvm {
                KVM_MEMORY_GRANULARITY
            } else {
                NonZeroU64::MIN
            },
            free: ResourceVector {
                cpu_millis: total.cpu_millis.min(free.cpu_millis),
                memory_bytes: total.memory_bytes.min(free.memory_bytes),
                disk_bytes: total.disk_bytes.min(free.disk_bytes),
            },
            profile: candidate.profile.unwrap_or_default(),
            floor: candidate.resource_floor.unwrap_or_default(),
            policy: &candidate.policy,
            max_jobs: defaults.max_jobs.min(runtime_jobs).min(worker_jobs),
            recipe_max_jobs: candidate.recipe_max_jobs,
            fixed,
        })?;
        if package && !fixed_package_fits(worker, &candidate.policy, actual) {
            return None;
        }
        Some(GrantRecord {
            attempt: 0, // Stamped by the claim transaction.
            pool: worker.pool.clone(),
            actual,
            recipe_type: candidate
                .recipe_type
                .as_deref()
                .unwrap_or("unknown")
                .to_owned(),
            execution_class: worker.execution.execution_class(),
        })
    }

    pub(crate) fn capacity(&self, worker: &SessionProfile) -> ResourceVector {
        worker.effective_capacity().unwrap_or_default()
    }

    pub(crate) fn max_disk(&self, worker: &SessionProfile, policy: &EffectivePolicy) -> u64 {
        self.capacity(worker)
            .disk_bytes
            .min(policy.cap_disk.unwrap_or(u64::MAX))
    }
}

pub(crate) fn fixed_package_fits(
    worker: &SessionProfile,
    policy: &EffectivePolicy,
    actual: ResourceGrant,
) -> bool {
    let Some(shape) = worker.fixed_package_resources else {
        // The Package CPU/memory shape is independent of the workspace class.
        return worker.execution.provider() != ExecutionProvider::Kubernetes;
    };
    actual.cpu_limit_millis == shape.cpu_limit_millis
        && actual.charged.cpu_millis == shape.cpu_request_millis
        && actual.charged.memory_bytes == shape.memory_bytes
        && worker.effective_capacity().is_some_and(|capacity| {
            actual.cpu_limit_millis <= capacity.cpu_millis && lease::fits(actual.charged, capacity)
        })
        && policy
            .cap_cpu
            .is_none_or(|cap| actual.cpu_limit_millis <= cap)
        && policy
            .cap_memory
            .is_none_or(|cap| actual.charged.memory_bytes <= cap)
        && policy
            .cap_disk
            .is_none_or(|cap| actual.charged.disk_bytes <= cap)
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use ubs_db::build::workers::WorkerHello;
    use ubs_model::types::{
        Arch, DiskClass, ExecutionCapabilities, ExecutionClass, ExecutionOffer, OfferedWorkload,
        PackageFormat,
    };

    use super::*;

    #[test]
    fn fixed_package_admission_requires_exact_current_shape() -> anyhow::Result<()> {
        let arch: Arch = "x86_64".parse()?;
        let hello = WorkerHello {
            worker_id: "certified".into(),
            pool: "unconfigured".into(),
            host_arch: arch.clone(),
            build_arches: vec![arch.clone()],
            capacity: Some(ResourceVector {
                cpu_millis: 4000,
                memory_bytes: 8 << 30,
                disk_bytes: 20 << 30,
            }),
            hardware: None,
            sandbox: "kubernetes".into(),
            host_labels: Vec::new(),
            linux: None,
            worker_version: "test".into(),
            protocol_revision: 2,
            slots: 1,
            execution_class: None,
            capabilities: Default::default(),
        };
        let settings: SizingSettings = serde_json::from_value(json!({
            "pools": {"fixed": {"fixed_package_resources": {
                "cpu_request_millis": 500,
                "cpu_limit_millis": 2000,
                "memory_bytes": 4_u64 << 30,
            }}}
        }))?;
        let grant = ResourceGrant {
            charged: ResourceVector {
                cpu_millis: 500,
                memory_bytes: 4 << 30,
                disk_bytes: 20 << 30,
            },
            jobs: 2,
            cpu_limit_millis: 2000,
        };
        let policy = EffectivePolicy::default();
        let limited = EffectivePolicy {
            cap_cpu: Some(1500),
            ..policy.clone()
        };
        for (class, disk_class) in [
            (
                ExecutionClass::Container,
                DiskClass::Dynamic {
                    min_bytes: 20 << 30,
                    max_bytes: 40 << 30,
                    step_bytes: 20 << 30,
                },
            ),
            (ExecutionClass::Kata, DiskClass::Fixed { bytes: 20 << 30 }),
        ] {
            let execution = ExecutionCapabilities::new(
                ExecutionProvider::Kubernetes,
                class,
                arch.clone(),
                vec![arch.clone()],
                vec![ExecutionOffer {
                    arch: arch.clone(),
                    workload: OfferedWorkload::Package {
                        format: PackageFormat::Rpm,
                    },
                    features: Vec::new(),
                    disk_classes: vec![disk_class],
                }],
            )?;
            let mut hello = hello.clone();
            hello.execution_class = Some(class);
            let missing = SessionProfile::new(hello.clone(), execution.clone(), &settings);
            assert!(!fixed_package_fits(&missing, &policy, grant));

            hello.pool = "fixed".into();
            let configured = SessionProfile::new(hello, execution, &settings);
            assert!(fixed_package_fits(&configured, &policy, grant));
            assert!(!fixed_package_fits(&configured, &limited, grant));
            assert!(!fixed_package_fits(
                &configured,
                &policy,
                ResourceGrant {
                    cpu_limit_millis: 1500,
                    ..grant
                },
            ));
        }
        Ok(())
    }
}
