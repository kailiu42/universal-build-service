use std::num::NonZeroU64;

use ubs_model::types::{EffectivePolicy, ResourceGrant, ResourceProfile, ResourceVector};

/// Exact CPU request, CPU limit and memory allocation required by the executor.
#[derive(Debug, Clone, Copy)]
pub struct FixedShape {
    /// CPU accounted against worker capacity.
    pub cpu_request_millis: u64,
    /// CPU enforced by the executor.
    pub cpu_limit_millis: u64,
    /// Memory accounted against worker capacity and enforced by the executor.
    pub memory_bytes: u64,
}

/// Inputs for sizing one build attempt within the current worker's free resources.
#[derive(Debug, Clone, Copy)]
pub struct Allocation<'a> {
    /// Pool defaults for CPU budget and unknown memory or disk requirements.
    pub defaults: ResourceVector,
    /// Minimum memory and disk that the runtime can enforce.
    pub runtime_minimum: ResourceVector,
    /// Unit in which the runtime allocates memory, in bytes.
    pub memory_granularity: NonZeroU64,
    /// Worker credits after accounting for in-flight assignments.
    pub free: ResourceVector,
    /// Known peaks for this job's resource-profile key.
    pub profile: ResourceProfile,
    /// Minimum resources requested for the next attempt.
    pub floor: ResourceVector,
    /// Effective resource caps.
    pub policy: &'a EffectivePolicy,
    /// Parallelism ceiling from the pool and executor.
    pub max_jobs: u32,
    /// Parallelism ceiling from the recipe, when declared.
    pub recipe_max_jobs: Option<u32>,
    /// Required fixed executor shape, if any.
    pub fixed: Option<FixedShape>,
}

/// Returns an allocation that covers the requirements without trimming memory or disk.
///
/// The selected executor offer may require rounding the disk allocation up.
#[must_use]
pub fn allocate(input: Allocation<'_>) -> Option<ResourceGrant> {
    let Allocation {
        defaults,
        runtime_minimum,
        memory_granularity,
        free,
        profile,
        floor,
        policy,
        max_jobs,
        recipe_max_jobs,
        fixed,
    } = input;
    let memory = profile
        .memory_peak
        .unwrap_or(fixed.map_or(defaults.memory_bytes, |shape| shape.memory_bytes))
        .max(runtime_minimum.memory_bytes)
        .max(floor.memory_bytes)
        .checked_next_multiple_of(memory_granularity.get())?;
    let disk = profile
        .disk_peak
        .unwrap_or(defaults.disk_bytes)
        .max(runtime_minimum.disk_bytes)
        .max(floor.disk_bytes);
    if disk > free.disk_bytes.min(policy.cap_disk.unwrap_or(u64::MAX)) {
        return None;
    }

    let policy_cpu = policy.cap_cpu.unwrap_or(u64::MAX);
    let (cpu, limit, memory) = if let Some(shape) = fixed {
        if shape.cpu_limit_millis > policy_cpu
            || shape.cpu_request_millis > free.cpu_millis
            || memory > shape.memory_bytes
        {
            return None;
        }
        (
            shape.cpu_request_millis,
            shape.cpu_limit_millis,
            shape.memory_bytes,
        )
    } else {
        let limit = defaults.cpu_millis.min(free.cpu_millis).min(policy_cpu);
        (limit, limit, memory)
    };
    if cpu == 0
        || cpu < floor.cpu_millis
        || memory > free.memory_bytes.min(policy.cap_memory.unwrap_or(u64::MAX))
    {
        return None;
    }

    // A sub-core budget can still run serially under an enforced CPU quota.
    let cpu_jobs = u32::try_from((limit.min(free.cpu_millis) / 1_000).max(1)).unwrap_or(u32::MAX);
    let jobs = max_jobs
        .min(cpu_jobs)
        .min(recipe_max_jobs.unwrap_or(u32::MAX))
        .min(policy.max_jobs.unwrap_or(u32::MAX));
    (jobs != 0).then_some(ResourceGrant {
        charged: ResourceVector {
            cpu_millis: cpu,
            memory_bytes: memory,
            disk_bytes: disk,
        },
        jobs,
        cpu_limit_millis: limit,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;
    const MIB: u64 = 1 << 20;

    fn cold(policy: &EffectivePolicy) -> Allocation<'_> {
        Allocation {
            defaults: ResourceVector {
                cpu_millis: 4000,
                memory_bytes: 8 * GIB,
                disk_bytes: 20 * GIB,
            },
            runtime_minimum: ResourceVector::default(),
            memory_granularity: NonZeroU64::MIN,
            free: ResourceVector {
                cpu_millis: 8000,
                memory_bytes: 32 * GIB,
                disk_bytes: 80 * GIB,
            },
            profile: ResourceProfile::default(),
            floor: ResourceVector::default(),
            policy,
            max_jobs: 4,
            recipe_max_jobs: None,
            fixed: None,
        }
    }

    #[test]
    fn uses_defaults_only_for_unknown_dimensions() {
        let policy = EffectivePolicy::default();
        let mut input = cold(&policy);
        input.profile.memory_peak = Some(3 * GIB);
        let grant = allocate(input).expect("cold disk and known memory fit");
        assert_eq!(grant.charged.memory_bytes, 3 * GIB);
        assert_eq!(grant.charged.disk_bytes, 20 * GIB);

        input.profile.disk_peak = Some(23 * GIB);
        input.floor.memory_bytes = 12 * GIB;
        let grant = allocate(input).expect("larger retry requirement fits");
        assert_eq!(grant.charged.memory_bytes, 12 * GIB);
        assert_eq!(grant.charged.disk_bytes, 23 * GIB);

        input.free.disk_bytes = 22 * GIB;
        assert_eq!(allocate(input), None);
        input.free.disk_bytes = 24 * GIB;
        input.free.memory_bytes = 11 * GIB;
        assert_eq!(allocate(input), None);

        let limited = EffectivePolicy {
            cap_memory: Some(10 * GIB),
            ..EffectivePolicy::default()
        };
        input.policy = &limited;
        input.free.memory_bytes = 24 * GIB;
        assert_eq!(allocate(input), None);
    }

    #[test]
    fn rounded_guest_memory_must_fit_without_downshifting() {
        let policy = EffectivePolicy {
            cap_memory: Some(9 * MIB + 1),
            ..EffectivePolicy::default()
        };
        let mut input = cold(&policy);
        input.memory_granularity = NonZeroU64::new(MIB).expect("positive MiB");
        input.profile.memory_peak = Some(9 * MIB + 1);
        input.floor.memory_bytes = 8 * MIB;
        assert_eq!(allocate(input), None);

        let roomy = EffectivePolicy::default();
        input.policy = &roomy;
        input.free.memory_bytes = 9 * MIB + 1;
        assert_eq!(allocate(input), None);

        input.free.memory_bytes = 10 * MIB;
        let grant = allocate(input).expect("rounded allocation fits");
        assert_eq!(grant.charged.memory_bytes, 10 * MIB);
        input.profile.memory_peak = Some(u64::MAX);
        assert_eq!(allocate(input), None);
    }

    #[test]
    fn parallelism_checks_every_ceiling_without_lowering_the_cpu_limit() {
        let policy = EffectivePolicy {
            max_jobs: Some(2),
            ..EffectivePolicy::default()
        };
        let mut input = cold(&policy);
        let grant = allocate(input).expect("policy parallelism ceiling applies");
        assert_eq!((grant.jobs, grant.cpu_limit_millis), (2, 4000));

        input.recipe_max_jobs = Some(1);
        let grant = allocate(input).expect("recipe parallelism ceiling applies");
        assert_eq!((grant.jobs, grant.cpu_limit_millis), (1, 4000));

        let cpu_limited = EffectivePolicy {
            cap_cpu: Some(1500),
            ..EffectivePolicy::default()
        };
        input.policy = &cpu_limited;
        input.recipe_max_jobs = Some(9);
        let grant = allocate(input).expect("hard CPU limit applies");
        assert_eq!((grant.jobs, grant.cpu_limit_millis), (1, 1500));

        let unrestricted = EffectivePolicy::default();
        input.policy = &unrestricted;
        let grant = allocate(input).expect("pool ceiling applies");
        assert_eq!((grant.jobs, grant.cpu_limit_millis), (4, 4000));
        input.free.cpu_millis = 2700;
        let grant = allocate(input).expect("live CPU bounds parallelism");
        assert_eq!((grant.jobs, grant.cpu_limit_millis), (2, 2700));
        input.free.cpu_millis = 500;
        let grant = allocate(input).expect("sub-core CPU supports serial execution");
        assert_eq!((grant.jobs, grant.cpu_limit_millis), (1, 500));
        input.free.cpu_millis = 0;
        assert_eq!(allocate(input), None);
    }

    #[test]
    fn fixed_executor_preserves_its_shape_and_respects_known_requirements() {
        let policy = EffectivePolicy::default();
        let mut input = cold(&policy);
        input.fixed = Some(FixedShape {
            cpu_request_millis: 500,
            cpu_limit_millis: 2000,
            memory_bytes: 3 * GIB,
        });
        input.free.cpu_millis = 500;
        let grant = allocate(input).expect("charge fits even though the limit exceeds free CPU");
        assert_eq!(grant.charged.cpu_millis, 500);
        assert_eq!(grant.cpu_limit_millis, 2000);
        assert_eq!(grant.charged.memory_bytes, 3 * GIB);
        assert_eq!(grant.jobs, 1);

        input.profile.memory_peak = Some(3 * GIB + 1);
        assert_eq!(allocate(input), None);
        input.profile.memory_peak = None;
        input.floor.memory_bytes = 4 * GIB;
        assert_eq!(allocate(input), None);
    }
}
