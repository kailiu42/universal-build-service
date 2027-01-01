//! Host capacity and resource accounting for worker slot assignments.

pub(crate) mod disk;

use std::{fs, io, os::unix::fs::MetadataExt, path::Path};

use anyhow::{Context, Result, anyhow, ensure};
use rustix::fs::statvfs;
use rustix::thread::{self, CpuSet};
use ubs_model::types::DiskClass;
use ubs_proto::worker::v1::{RejectReason, ResourceGrant, ResourceVector};

use crate::{cgroup, config::WorkerConfig, executor::VmType, hostinfo, provider::kvm::Budget};

pub(crate) const MIB: u64 = 1024 * 1024;
const SUPERVISOR_MEMORY: u64 = 1024 * MIB;
const YOCTO_OVERHEAD: ResourceVector = ResourceVector {
    cpu_millis: 0,
    memory_bytes: 128 * MIB,
    disk_bytes: 256 * MIB,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Execution {
    NativeKvm,
    NativePod,
    RootlessPodman,
    Yocto,
}

pub(crate) struct Resources {
    capacity: ResourceVector,
    // Disk budget for offer geometry. For Podman it is also the grant budget.
    certified_disk_budget: u64,
    overhead: ResourceVector,
    native: Option<NativeCharge>,
    native_pod: Option<crate::kube::NativePod>,
    podman_slot_disk: Option<u64>,
    vm: VmType,
    delegated: bool,
}

struct NativeCharge {
    disk_overhead: u64,
    memory_overhead: u64,
    root_overcommit_ratio: u8,
    static_budget: ResourceVector,
}

impl NativeCharge {
    fn disk_charge(&self, root: u64, capacity: u64) -> Option<u64> {
        let full = root.checked_add(self.disk_overhead)?;
        if full > capacity {
            return None;
        }
        disk::disk_cost(full, root, self.root_overcommit_ratio)
    }

    fn static_charge(&self, capacity: u64) -> Result<ResourceVector, RejectReason> {
        let disk_bytes = self
            .disk_charge(self.static_budget.disk_bytes, capacity)
            .ok_or(RejectReason::ExceedsCapacity)?;
        Ok(ResourceVector {
            disk_bytes,
            ..self.static_budget
        })
    }

    fn advertised_disk(&self, remaining: u64, capacity: u64) -> u64 {
        // The next root must fit at full size on an idle host, and its charge
        // (including real input, output and filesystem space) must fit now.
        capacity.saturating_sub(self.disk_overhead).min(
            remaining
                .saturating_sub(self.disk_overhead)
                .saturating_mul(u64::from(self.root_overcommit_ratio)),
        )
    }
}

impl Resources {
    pub(crate) fn discover(
        config: &WorkerConfig,
        cache_growth: u64,
        delegated: bool,
    ) -> Result<Self> {
        if let Some(kube) = config.kubernetes() {
            let explicit = config
                .capacity
                .as_ref()
                .context("missing Kubernetes capacity")?;
            let capacity = ResourceVector {
                cpu_millis: explicit
                    .cpu_millis
                    .context("missing Kubernetes CPU capacity")?,
                memory_bytes: explicit
                    .memory
                    .context("missing Kubernetes memory capacity")?
                    * MIB,
                disk_bytes: explicit.disk.context("missing Kubernetes disk capacity")? * MIB,
            };
            return Ok(Self {
                capacity,
                certified_disk_budget: capacity.disk_bytes,
                overhead: ResourceVector {
                    disk_bytes: kube.disk_overhead * MIB,
                    ..Default::default()
                },
                native: None,
                native_pod: Some(kube.native.clone()),
                podman_slot_disk: None,
                vm: VmType::Kube,
                delegated: false,
            });
        }
        let (memory, _) = hostinfo::physical_memory()?;
        let limits = match cgroup::current_path() {
            Ok(path) => cgroup_limits(&path)?,
            Err(_) if !delegated => Limits::default(),
            Err(error) => return Err(error).context("reading worker cgroup capacity"),
        };
        // available_parallelism folds in the cgroup quota at whole-CPU precision.
        let affinity = thread::sched_getaffinity(None).context("reading worker CPU affinity")?;
        let memory_budget = memory.min(limits.memory_bytes);
        let default_memory = memory
            .saturating_sub(SUPERVISOR_MEMORY.max(memory / 20))
            .min(limits.memory_bytes.saturating_sub(SUPERVISOR_MEMORY));
        let disk_path = config.disk_pressure_path();
        let disk = statvfs(disk_path).context("reading build filesystem capacity")?;
        let nominal = disk.f_blocks.saturating_mul(disk.f_frsize);
        let (available, cache_growth) = if config.vm_type() == VmType::Podman {
            (0, 0)
        } else {
            let available = disk.f_bavail.saturating_mul(disk.f_frsize);
            let cache_growth =
                if fs::metadata(disk_path)?.dev() == fs::metadata(&config.cache.dir)?.dev() {
                    cache_growth
                } else {
                    0
                };
            (available, cache_growth)
        };
        let explicit = config.capacity.as_ref();
        let capacity = ResourceVector {
            cpu_millis: cpu_capacity(
                &affinity,
                limits.cpu_millis,
                explicit.and_then(|cfg| cfg.cpu_millis),
            )?,
            memory_bytes: configured(
                "memory",
                explicit.and_then(|cfg| cfg.memory),
                MIB,
                memory_budget,
                default_memory,
            )?,
            disk_bytes: 0,
        };
        Self::with_local_disk(
            config,
            capacity,
            nominal,
            available,
            cache_growth,
            delegated,
        )
    }

    fn with_local_disk(
        config: &WorkerConfig,
        mut capacity: ResourceVector,
        nominal: u64,
        available: u64,
        cache_growth: u64,
        delegated: bool,
    ) -> Result<Self> {
        let reserve = config.yocto().map_or(0, |settings| settings.disk_reserve);
        let nominal = nominal.saturating_sub(reserve);
        let explicit = config.capacity.as_ref().and_then(|cfg| cfg.disk);
        let podman = config.vm_type() == VmType::Podman;
        let certified_disk_budget = if podman && explicit.is_none() {
            let (_, high) = config.disk_watermarks();
            // The validated percentage is below 100, so the result fits in u64.
            (u128::from(nominal) * u128::from(high) / 100) as u64
        } else {
            configured("disk", explicit, MIB, nominal, nominal)
                .context("configured disk budget exceeds nominal build filesystem capacity")?
        };
        capacity.disk_bytes = if podman {
            // Filesystem pressure gates admission separately from grant accounting.
            certified_disk_budget
        } else {
            // Keep startup reservations and inferred headroom out of offer geometry.
            let free_budget = available
                .saturating_sub(cache_growth)
                .saturating_sub(reserve);
            let free_budget = if explicit.is_none() {
                free_budget.saturating_sub(available / 20)
            } else {
                free_budget
            };
            free_budget.min(certified_disk_budget)
        };
        let podman_slot_disk = if podman {
            let bytes = capacity.disk_bytes / u64::from(config.worker.slots);
            ensure!(
                bytes > 0 && bytes <= i64::MAX as u64,
                "invalid Podman fixed disk class"
            );
            if config.package().is_some() {
                crate::executor::podman::validate_disk_budget(bytes, config.build.logsizelimit)?;
            }
            Some(bytes)
        } else {
            None
        };
        let native = config
            .native_kvm()
            .map(|profile| -> Result<_> {
                let disk_overhead = (u64::from(profile.input)
                    + u64::from(profile.output)
                    + u64::from(profile.filesystem))
                    * MIB;
                let memory_overhead = crate::executor::native::memory_overhead(config, profile);
                Ok(NativeCharge {
                    disk_overhead,
                    memory_overhead,
                    root_overcommit_ratio: profile.root_overcommit_ratio,
                    static_budget: ResourceVector {
                        cpu_millis: u64::from(config.worker.jobs) * 1000,
                        disk_bytes: u64::from(config.vm().disk) * MIB,
                        memory_bytes: (u64::from(config.vm().memory) * MIB)
                            .checked_add(memory_overhead)
                            .context("native static KVM memory exceeds accounting")?,
                    },
                })
            })
            .transpose()?;
        let slots = u128::from(config.worker.slots);
        if let Some(native) = &native {
            let static_charge = native.static_charge(capacity.disk_bytes);
            if !static_charge.is_ok_and(|charge| {
                slots * u128::from(charge.cpu_millis) <= u128::from(capacity.cpu_millis)
                    && slots * u128::from(charge.memory_bytes) <= u128::from(capacity.memory_bytes)
                    && slots * u128::from(charge.disk_bytes) <= u128::from(capacity.disk_bytes)
            }) {
                tracing::warn!(
                    slots,
                    ?capacity,
                    ?static_charge,
                    "configured slots at static sizing exceed the resource budget; grants may reduce usable concurrency"
                );
            }
        }
        Ok(Self {
            capacity,
            certified_disk_budget,
            overhead: if config.yocto().is_some() {
                ResourceVector {
                    memory_bytes: if config.vm_type() == VmType::Kvm {
                        crate::yocto::KVM_MEMORY_OVERHEAD
                    } else {
                        YOCTO_OVERHEAD.memory_bytes
                    },
                    disk_bytes: if podman_slot_disk.is_some() {
                        0 // The fixed class accounts for the entire workspace.
                    } else {
                        YOCTO_OVERHEAD.disk_bytes
                    },
                    cpu_millis: YOCTO_OVERHEAD.cpu_millis,
                }
            } else {
                ResourceVector::default()
            },
            native,
            native_pod: None,
            podman_slot_disk,
            vm: config.vm_type(),
            delegated,
        })
    }

    pub(crate) fn package_disk_classes(&self) -> Vec<DiskClass> {
        if let Some(bytes) = self.podman_slot_disk {
            return vec![DiskClass::Fixed { bytes }];
        }
        if let Some(native) = &self.native_pod {
            let budget = self
                .certified_disk_budget
                .saturating_sub(self.overhead.disk_bytes);
            return native
                .disk_sizes()
                .filter(|&bytes| bytes <= budget.saturating_sub(native.disk_overhead(Some(bytes))))
                .map(|bytes| DiskClass::Fixed { bytes })
                .collect();
        }
        let overhead = self
            .native
            .as_ref()
            .map_or(0, |native| native.disk_overhead);
        dynamic_disk_class(MIB, self.certified_disk_budget.saturating_sub(overhead))
            .into_iter()
            .collect()
    }

    pub(crate) fn yocto_disk_class(&self) -> Option<DiskClass> {
        if let Some(bytes) = self.podman_slot_disk {
            return Some(DiskClass::Fixed { bytes });
        }
        let budget = self
            .certified_disk_budget
            .saturating_sub(self.overhead.disk_bytes)
            .min(Budget::DISK_MAX);
        dynamic_disk_class(Budget::DISK_MIN, budget)
    }

    pub(crate) fn podman_slot_disk(&self) -> Option<u64> {
        self.podman_slot_disk
    }

    pub(crate) fn certified_disk_budget(&self) -> u64 {
        self.certified_disk_budget
    }

    pub(crate) fn yocto_grant(&self, config: &WorkerConfig) -> ResourceGrant {
        self.yocto_static_grant(config.worker.slots, config.worker.jobs)
    }

    fn yocto_static_grant(&self, slots: u32, jobs: u32) -> ResourceGrant {
        let slots = u64::from(slots);
        let cpu_share = self.capacity.cpu_millis / slots;
        let jobs = jobs.min(u32::try_from((cpu_share / 1000).max(1)).unwrap_or(u32::MAX));
        let cpu_limit_millis = cpu_share.min(u64::from(jobs) * 1000);
        ResourceGrant {
            charged: Some(subtract(
                ResourceVector {
                    cpu_millis: cpu_limit_millis,
                    memory_bytes: self.capacity.memory_bytes / slots,
                    disk_bytes: self.capacity.disk_bytes / slots,
                },
                self.overhead,
            )),
            jobs,
            cpu_limit_millis,
        }
    }

    pub(crate) fn static_charge(
        &self,
        execution: Execution,
    ) -> Result<ResourceVector, RejectReason> {
        match execution {
            Execution::NativeKvm => self
                .native
                .as_ref()
                .ok_or(RejectReason::ExceedsCapacity)?
                .static_charge(self.capacity.disk_bytes),
            Execution::NativePod | Execution::RootlessPodman | Execution::Yocto => {
                Err(RejectReason::InvalidGrant)
            }
        }
    }

    pub(crate) fn static_disk_bytes(&self) -> Option<u64> {
        self.native
            .as_ref()
            .map(|native| native.static_budget.disk_bytes)
    }

    pub(crate) fn charge(
        &self,
        grant: &ResourceGrant,
        execution: Execution,
    ) -> Result<ResourceVector, RejectReason> {
        let Some(mut charge) = grant.charged else {
            return Err(RejectReason::InvalidGrant);
        };
        let minimum_bytes = if self.vm == VmType::Kvm { MIB } else { 1 };
        if grant.jobs == 0
            || grant.cpu_limit_millis == 0
            || grant.cpu_limit_millis > u64::MAX / 1000
            || charge.cpu_millis == 0
            || charge.memory_bytes < minimum_bytes
            || charge.disk_bytes < minimum_bytes
            || (self.vm == VmType::Kube
                && (charge.cpu_millis > grant.cpu_limit_millis
                    || charge.memory_bytes > i64::MAX as u64
                    || charge.disk_bytes > i64::MAX as u64 - self.overhead.disk_bytes))
        {
            return Err(RejectReason::InvalidGrant);
        }
        if (execution == Execution::RootlessPodman && self.podman_slot_disk.is_none())
            || self.podman_slot_disk.is_some_and(|bytes| {
                !matches!(execution, Execution::RootlessPodman | Execution::Yocto)
                    || charge.disk_bytes != bytes
                    || charge.cpu_millis > grant.cpu_limit_millis
                    || charge.memory_bytes > i64::MAX as u64
                    || grant.jobs > 4096
            })
        {
            return Err(RejectReason::InvalidGrant);
        }
        if self.vm == VmType::Kvm
            && !self.delegated
            && grant.cpu_limit_millis < u64::from(grant.jobs) * 1000
        {
            // Without CPU delegation --jobs is the only enforceable CPU cap.
            return Err(RejectReason::ExceedsCapacity);
        }
        let overhead = match execution {
            Execution::NativePod => {
                let native = self.native_pod.as_ref().ok_or(RejectReason::InvalidGrant)?;
                if !native.accepts(grant) {
                    return Err(RejectReason::InvalidGrant);
                }
                ResourceVector {
                    disk_bytes: self.overhead.disk_bytes
                        + native.disk_overhead(Some(charge.disk_bytes)),
                    ..self.overhead
                }
            }
            Execution::NativeKvm => {
                let native = self.native.as_ref().ok_or(RejectReason::ExceedsCapacity)?;
                charge.cpu_millis = charge.cpu_millis.max(grant.cpu_limit_millis);
                charge.disk_bytes = native
                    .disk_charge(charge.disk_bytes, self.capacity.disk_bytes)
                    .ok_or(RejectReason::ExceedsCapacity)?;
                ResourceVector {
                    disk_bytes: 0,
                    memory_bytes: native.memory_overhead,
                    ..self.overhead
                }
            }
            Execution::RootlessPodman | Execution::Yocto => {
                // Reserve the enforced burst limit, not just the requested share.
                charge.cpu_millis = charge.cpu_millis.max(grant.cpu_limit_millis);
                self.overhead
            }
        };
        let available = subtract(self.capacity, overhead);
        if !fits(charge, available)
            || (self.vm == VmType::Kube && grant.cpu_limit_millis > available.cpu_millis)
        {
            return Err(RejectReason::ExceedsCapacity);
        }
        charge.cpu_millis += overhead.cpu_millis;
        charge.memory_bytes += overhead.memory_bytes;
        charge.disk_bytes += overhead.disk_bytes;
        Ok(charge)
    }

    pub(crate) fn remaining(
        &self,
        used: impl IntoIterator<Item = ResourceVector>,
    ) -> ResourceVector {
        used.into_iter().fold(self.capacity, subtract)
    }

    pub(crate) fn advertised(&self, remaining: ResourceVector) -> ResourceVector {
        // Wire quantities are the largest grant we can still accept, excluding overhead.
        let mut available = subtract(remaining, self.overhead);
        if let Some(native) = &self.native {
            let native_disk =
                native.advertised_disk(remaining.disk_bytes, self.capacity.disk_bytes);
            available.memory_bytes = remaining
                .memory_bytes
                .saturating_sub(native.memory_overhead);
            available.disk_bytes = native_disk;
        }
        if let Some(native) = &self.native_pod {
            available.disk_bytes = native.advertised_disk(available.disk_bytes);
        }
        if let Some(slot) = self.podman_slot_disk {
            available.disk_bytes = available.disk_bytes / slot * slot;
        }
        available
    }

    pub(crate) fn metrics(&self, available: ResourceVector) {
        let used = subtract(self.capacity, available);
        for (dimension, capacity, occupied) in [
            ("cpu_millis", self.capacity.cpu_millis, used.cpu_millis),
            (
                "memory_bytes",
                self.capacity.memory_bytes,
                used.memory_bytes,
            ),
            ("disk_bytes", self.capacity.disk_bytes, used.disk_bytes),
        ] {
            metrics::gauge!("ubs_worker_resource_capacity", "dimension" => dimension)
                .set(capacity as f64);
            metrics::gauge!("ubs_worker_resource_occupied", "dimension" => dimension)
                .set(occupied as f64);
        }
    }

    pub(crate) fn include_runtime_overhead(&mut self, overhead: ResourceVector) -> Result<()> {
        self.overhead.cpu_millis = overhead.cpu_millis;
        self.overhead.memory_bytes = overhead.memory_bytes;
        ensure!(
            fits(self.overhead, self.capacity),
            "Kubernetes overhead exceeds worker capacity"
        );
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn fixture(capacity: ResourceVector, static_charge: ResourceVector) -> Self {
        Self {
            capacity,
            certified_disk_budget: capacity.disk_bytes,
            overhead: ResourceVector::default(),
            native: Some(NativeCharge {
                disk_overhead: 0,
                memory_overhead: 0,
                root_overcommit_ratio: 1,
                static_budget: static_charge,
            }),
            native_pod: None,
            podman_slot_disk: None,
            vm: VmType::Podman,
            delegated: true,
        }
    }

    #[cfg(test)]
    pub(crate) fn local_disk_fixture(
        config: &WorkerConfig,
        capacity: ResourceVector,
        nominal: u64,
        available: u64,
    ) -> Result<Self> {
        Self::with_local_disk(config, capacity, nominal, available, 0, true)
    }

    #[cfg(test)]
    pub(crate) fn pod_fixture(capacity: ResourceVector, overhead: ResourceVector) -> Result<Self> {
        let native_pod = serde_json::from_value(serde_json::json!({
            "runtime": "ubs-scratch-userns",
            "profile_digest": format!("sha256:{}", "a".repeat(64)),
            "node_name": "scratch",
            "node_uid": "20bd5c94-d2ae-47ea-a29e-484dbc03dc26",
            "broker_url": "https://10.10.0.2:9443",
            "ca": "/ca.pem",
            "identity": "/identity.pem",
            "cpu_request_millis": 1000,
            "cpu_limit_millis": 2000,
            "memory_bytes": 2 * MIB,
            "input_bytes": 4 * MIB,
            "output_bytes": 8 * MIB,
            "preflight_bytes": 4 * MIB,
            "geometry": {
                ((4 * MIB).to_string()): {
                    "length": 5 * MIB, "free_blocks": 1000, "inodes": 256, "journal_blocks": 128
                },
                ((8 * MIB).to_string()): {
                    "length": 20 * MIB, "free_blocks": 2000, "inodes": 256, "journal_blocks": 128
                }
            }
        }))?;
        Ok(Self {
            capacity,
            certified_disk_budget: capacity.disk_bytes,
            overhead,
            native: None,
            native_pod: Some(native_pod),
            podman_slot_disk: None,
            vm: VmType::Kube,
            delegated: false,
        })
    }
}

fn dynamic_disk_class(min: u64, max: u64) -> Option<DiskClass> {
    let min_bytes = min.div_ceil(MIB) * MIB;
    let max_bytes = max / MIB * MIB;
    (min_bytes <= max_bytes).then_some(DiskClass::Dynamic {
        min_bytes,
        max_bytes,
        step_bytes: MIB,
    })
}

pub(crate) const fn fits(charge: ResourceVector, available: ResourceVector) -> bool {
    charge.cpu_millis <= available.cpu_millis
        && charge.memory_bytes <= available.memory_bytes
        && charge.disk_bytes <= available.disk_bytes
}

fn subtract(start: ResourceVector, used: ResourceVector) -> ResourceVector {
    ResourceVector {
        cpu_millis: start.cpu_millis.saturating_sub(used.cpu_millis),
        memory_bytes: start.memory_bytes.saturating_sub(used.memory_bytes),
        disk_bytes: start.disk_bytes.saturating_sub(used.disk_bytes),
    }
}

fn configured(name: &str, value: Option<u64>, unit: u64, limit: u64, default: u64) -> Result<u64> {
    let Some(value) = value else {
        return Ok(default);
    };
    ensure!(
        value <= limit / unit,
        "capacity.{name}={value} exceeds available capacity ({})",
        limit / unit,
    );
    Ok(value * unit)
}

fn cpu_capacity(affinity: &CpuSet, quota_millis: u64, explicit: Option<u64>) -> Result<u64> {
    let limit = (u64::from(affinity.count()) * 1000).min(quota_millis);
    configured("cpu_millis", explicit, 1, limit, limit)
}

struct Limits {
    cpu_millis: u64,
    memory_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            cpu_millis: u64::MAX,
            memory_bytes: u64::MAX,
        }
    }
}

fn cgroup_limits(worker: &Path) -> Result<Limits> {
    let mut limits = Limits::default();
    for group in worker
        .ancestors()
        .take_while(|dir| dir.starts_with("/sys/fs/cgroup"))
    {
        if let Some(value) = controller(&group.join("cpu.max"))? {
            limits.cpu_millis = limits.cpu_millis.min(cpu_limit(&value)?);
        }
        if let Some(value) = controller(&group.join("memory.max"))?
            && value.trim() != "max"
        {
            limits.memory_bytes = limits
                .memory_bytes
                .min(value.trim().parse().context("invalid cgroup memory.max")?);
        }
    }
    Ok(limits)
}

fn controller(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

fn cpu_limit(value: &str) -> Result<u64> {
    let mut words = value.split_ascii_whitespace();
    match (words.next(), words.next()) {
        (Some("max"), Some(_)) => Ok(u64::MAX),
        (Some(quota), Some(period)) => {
            let quota = quota
                .parse::<u64>()
                .context("invalid cgroup cpu.max quota")?;
            let period = period
                .parse::<u64>()
                .context("invalid cgroup cpu.max period")?;
            ensure!(period > 0, "cgroup cpu.max period must be positive");
            Ok(u64::try_from(u128::from(quota) * 1000 / u128::from(period)).unwrap_or(u64::MAX))
        }
        _ => Err(anyhow!("invalid cgroup cpu.max")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::os::unix::fs::PermissionsExt;
    use ubs_proto::{
        WORKER_PROTOCOL_REVISION,
        execution::{decode_capabilities, offer_digest},
        worker::v1::Hello,
    };

    const GIB: u64 = 1024 * MIB;
    const PODMAN_WORKER: &str = "\
worker: {id: worker, pool: test, hostarch: x86_64, slots: 2}
gateway: {url: 'https://gateway.example'}
oidc: {issuer: 'https://idp.example', client_id: test, client_secret_file: /unused}
storage: {trusted_origins: ['https://storage.example']}
build: {root_dir: /unused/build}
cache: {dir: /unused/cache}
provider:
  kind: podman
  podman: {userns_size: 65536}
";
    const PODMAN_RPM: &str =
        "workloads: {package: {formats: [rpm], images: {rpm: 'registry.example/rpm:stable'}}}\n";

    fn vector(cpu_millis: u64, memory_bytes: u64, disk_bytes: u64) -> ResourceVector {
        ResourceVector {
            cpu_millis,
            memory_bytes,
            disk_bytes,
        }
    }

    #[test]
    fn podman_reserves_the_entire_fixed_slot_and_cpu_ceiling() {
        let slot_disk = 8 * MIB;
        let capacity = vector(4000, 8 * MIB, 2 * slot_disk);
        let resources = Resources {
            podman_slot_disk: Some(slot_disk),
            native: None,
            ..Resources::fixture(capacity, ResourceVector::default())
        };
        for execution in [Execution::RootlessPodman, Execution::Yocto] {
            let mut grant = ResourceGrant {
                charged: Some(vector(1000, 4 * MIB, slot_disk)),
                jobs: 2,
                cpu_limit_millis: 2000,
            };
            let charge = resources.charge(&grant, execution).unwrap();
            assert_eq!(charge, vector(2000, 4 * MIB, slot_disk));
            assert!(fits(charge, resources.remaining([charge])));
            assert!(!fits(charge, resources.remaining([charge, charge])));
            assert_eq!(resources.remaining([charge]), charge);
            for bad_disk in [slot_disk - 1, slot_disk + 1] {
                grant.charged.as_mut().unwrap().disk_bytes = bad_disk;
                assert_eq!(
                    resources.charge(&grant, execution),
                    Err(RejectReason::InvalidGrant)
                );
            }
        }
        assert_eq!(
            resources.static_charge(Execution::RootlessPodman),
            Err(RejectReason::InvalidGrant)
        );
    }

    #[test]
    fn podman_infers_a_stable_fixed_tier_that_grows_with_the_high_watermark() -> Result<()> {
        let nominal = 80 * GIB + 7;
        let capacity = vector(4000, 16 * MIB, 0);
        let default = serde_saphyr::from_str(&format!("{PODMAN_WORKER}{PODMAN_RPM}"))?;
        let higher = serde_saphyr::from_str(&format!(
            "{PODMAN_WORKER}  disk_high_percent: 90\n{PODMAN_RPM}"
        ))?;
        for (config, budget) in [(&default, 68 * GIB + 5), (&higher, 72 * GIB + 6)] {
            let slot = budget / 2;
            for (free, growth) in [(nominal, 0), (GIB, 2 * GIB)] {
                let resources =
                    Resources::with_local_disk(config, capacity, nominal, free, growth, true)?;
                assert_eq!(
                    resources.package_disk_classes(),
                    [DiskClass::Fixed { bytes: slot }]
                );
                let remaining = resources.remaining([]);
                assert_eq!(remaining.disk_bytes, budget);
                assert_eq!(resources.advertised(remaining).disk_bytes, 2 * slot);
            }
        }
        let large = Resources::with_local_disk(&default, capacity, u64::MAX, 0, 0, true)?;
        assert_eq!(large.remaining([]).disk_bytes, 15_679_732_462_653_118_872);
        Ok(())
    }

    #[test]
    fn podman_explicit_budget_accounts_for_two_fixed_slots() -> Result<()> {
        let config = serde_saphyr::from_str(&format!(
            "{PODMAN_WORKER}{PODMAN_RPM}capacity: {{disk: 20GiB}}\n"
        ))?;
        let capacity = vector(4000, 16 * MIB, 0);
        let resources =
            Resources::with_local_disk(&config, capacity, 22 * GIB, GIB, 2 * GIB, true)?;
        let slot = 10 * GIB;
        assert_eq!(
            resources.package_disk_classes(),
            [DiskClass::Fixed { bytes: slot }]
        );
        let charge = resources
            .charge(&root_grant(slot), Execution::RootlessPodman)
            .unwrap();
        assert_eq!(resources.remaining([]).disk_bytes, 20 * GIB);
        let after_one = resources.remaining([charge]);
        assert_eq!(after_one.disk_bytes, slot);
        assert!(fits(charge, after_one));
        let after_two = resources.remaining([charge, charge]);
        assert_eq!(after_two.disk_bytes, 0);
        assert!(!fits(charge, after_two));
        assert!(Resources::with_local_disk(&config, capacity, 20 * GIB - 1, GIB, 0, true).is_err());
        Ok(())
    }

    #[test]
    fn podman_yocto_deducts_the_reserve_before_sizing_fixed_slots() -> Result<()> {
        let config = serde_saphyr::from_str(&format!(
            "{PODMAN_WORKER}\
workloads:
  yocto:
    workspace_dir: /unused/workspace
    cache_dir: /unused/yocto-cache
    disk_reserve: 8GiB
    trusted_origins: ['https://source.example']
    cachestore_url: 'https://cache.example'
    executors: {{scarthgap: {{image: 'registry.example/yocto:stable'}}}}
"
        ))?;
        let capacity = vector(4000, 16 * GIB, 0);
        let resources = Resources::with_local_disk(&config, capacity, 88 * GIB, 0, 0, true)?;
        let slot = 34 * GIB;
        assert_eq!(
            resources.yocto_disk_class(),
            Some(DiskClass::Fixed { bytes: slot })
        );
        assert_eq!(
            resources.yocto_grant(&config).charged.unwrap().disk_bytes,
            slot
        );
        assert!(Resources::with_local_disk(&config, capacity, 7 * GIB, 0, 0, true).is_err());
        Ok(())
    }

    fn native_resources(capacity: ResourceVector) -> Resources {
        Resources {
            vm: VmType::Kvm,
            native: Some(NativeCharge {
                disk_overhead: 7 * MIB,
                memory_overhead: MIB,
                root_overcommit_ratio: 2,
                static_budget: vector(1000, 2 * MIB, 12 * MIB),
            }),
            ..Resources::fixture(capacity, vector(1000, 2 * MIB, 16 * MIB))
        }
    }

    fn root_grant(root: u64) -> ResourceGrant {
        ResourceGrant {
            charged: Some(vector(1000, MIB, root)),
            jobs: 1,
            cpu_limit_millis: 1000,
        }
    }

    #[test]
    fn package_hello_certifies_disk_geometry_not_free_space() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().display();
        let secret = dir.path().join("secret");
        fs::write(&secret, b"test-secret")?;
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o600))?;
        let yaml = format!(
            "\
worker: {{id: worker-1, pool: default, hostarch: x86_64}}
gateway: {{url: 'https://gateway.example'}}
oidc: {{issuer: 'https://idp.example', client_id: worker, client_secret_file: {root}/secret}}
storage: {{trusted_origins: ['https://storage.example']}}
build: {{root_dir: {root}/roots}}
provider: {{kind: kvm, kvm: {{vm: {{}}, budget: {{}}}}}}
workloads: {{package: {{formats: [rpm]}}}}
cache: {{dir: {root}/cache}}
"
        );
        let config_path = dir.path().join("worker.yaml");
        let probed = crate::provider::Probed {
            native_kvm: None,
            cgroups: None,
            kube: None,
            podman: None,
            yocto: None,
        };
        let qualify = |config: &WorkerConfig, nominal, free, growth| -> Result<_> {
            let resources = Resources::with_local_disk(
                config,
                vector(4000, 16 * GIB, 0),
                nominal,
                free,
                growth,
                true,
            )?;
            let mut hello = Hello {
                hostarch: config.worker.hostarch.clone(),
                buildarch: vec![config.worker.hostarch.clone()],
                protocol_revision: WORKER_PROTOCOL_REVISION,
                ..Default::default()
            };
            probed.describe(config, &resources, &mut hello)?;
            let wire = decode_capabilities(&hello)?;
            assert_eq!(wire.offers().len(), 1);
            Ok((resources, hello, wire))
        };

        for (capacity, expected_max) in [("", 57 * GIB), ("capacity: {disk: 40GiB}", 33 * GIB)] {
            fs::write(&config_path, format!("{yaml}{capacity}\n"))?;
            let config = WorkerConfig::load(&config_path)?;
            let (healthy, before, before_caps) = qualify(&config, 64 * GIB, 48 * GIB, 2 * GIB)?;
            let (pressured, after, after_caps) = qualify(&config, 64 * GIB, 19 * GIB, 3 * GIB)?;
            assert_eq!(
                before_caps.offers()[0].disk_classes,
                [DiskClass::Dynamic {
                    min_bytes: MIB,
                    max_bytes: expected_max,
                    step_bytes: MIB,
                }]
            );
            assert_eq!(
                offer_digest(&before_caps.offers()[0]),
                offer_digest(&after_caps.offers()[0])
            );
            assert!(before.capacity.unwrap().disk_bytes > after.capacity.unwrap().disk_bytes);
            assert!(healthy.static_charge(Execution::NativeKvm).is_ok());
            assert_eq!(
                pressured.static_charge(Execution::NativeKvm),
                Err(RejectReason::ExceedsCapacity)
            );
            assert_eq!(
                pressured.charge(&root_grant(16 * GIB), Execution::NativeKvm),
                Err(RejectReason::ExceedsCapacity)
            );

            if capacity.is_empty() {
                let (_, _, resized) = qualify(&config, 56 * GIB, 48 * GIB, 2 * GIB)?;
                assert_ne!(
                    offer_digest(&before_caps.offers()[0]),
                    offer_digest(&resized.offers()[0])
                );
            } else {
                assert!(qualify(&config, 39 * GIB, 19 * GIB, 3 * GIB).is_err());
                fs::write(&config_path, format!("{yaml}capacity: {{disk: 32GiB}}\n"))?;
                let changed = WorkerConfig::load(&config_path)?;
                let (_, _, recertified) = qualify(&changed, 64 * GIB, 48 * GIB, 2 * GIB)?;
                assert_ne!(
                    offer_digest(&before_caps.offers()[0]),
                    offer_digest(&recertified.offers()[0])
                );
            }
        }
        Ok(())
    }

    #[test]
    fn yocto_disk_class_only_offers_executable_whole_mib_grants() {
        let overhead = YOCTO_OVERHEAD.disk_bytes;
        let mut resources = Resources {
            overhead: YOCTO_OVERHEAD,
            native: None,
            vm: VmType::Kvm,
            ..Resources::fixture(
                vector(1000, 4096 * MIB, overhead - 1),
                ResourceVector::default(),
            )
        };
        assert_eq!(resources.yocto_disk_class(), None);
        resources.certified_disk_budget = overhead + 170 * MIB;
        assert_eq!(resources.yocto_disk_class(), None);
        resources.certified_disk_budget = overhead + 171 * MIB;
        assert_eq!(
            resources.yocto_disk_class(),
            Some(DiskClass::Dynamic {
                min_bytes: 171 * MIB,
                max_bytes: 171 * MIB,
                step_bytes: MIB,
            })
        );
        assert_eq!(resources.advertised(resources.remaining([])).disk_bytes, 0);
        resources.certified_disk_budget = overhead + i64::MAX as u64 + 1;
        assert_eq!(
            resources.yocto_disk_class(),
            Some(DiskClass::Dynamic {
                min_bytes: 171 * MIB,
                max_bytes: i64::MAX as u64 / MIB * MIB,
                step_bytes: MIB,
            })
        );
    }

    #[test]
    fn yocto_static_grants_fit_the_slot_share_including_executor_overhead() {
        let capacity = vector(3500, 4096 * MIB, 8192 * MIB);
        let resources = Resources {
            overhead: YOCTO_OVERHEAD,
            native: None,
            ..Resources::fixture(capacity, ResourceVector::default())
        };
        let grant = resources.yocto_static_grant(2, 8);
        assert_eq!(
            grant,
            ResourceGrant {
                charged: Some(vector(1000, 1920 * MIB, 3840 * MIB)),
                jobs: 1,
                cpu_limit_millis: 1000,
            }
        );
        let charge = resources.charge(&grant, Execution::Yocto).unwrap();
        assert_eq!(charge, vector(1000, 2048 * MIB, 4096 * MIB));
        assert!(fits(charge, resources.remaining([charge])));
        assert!(!fits(charge, resources.remaining([charge, charge])));
    }

    #[test]
    fn yocto_cpu_burst_limit_must_fit_even_if_its_nominal_charge_fits() {
        let capacity = vector(1500, 4096 * MIB, 8192 * MIB);
        let resources = Resources {
            overhead: YOCTO_OVERHEAD,
            native: None,
            ..Resources::fixture(capacity, ResourceVector::default())
        };
        let grant = ResourceGrant {
            charged: Some(vector(1000, MIB, MIB)),
            jobs: 2,
            cpu_limit_millis: 2000,
        };
        assert_eq!(
            resources.charge(&grant, Execution::Yocto),
            Err(RejectReason::ExceedsCapacity)
        );
    }

    #[test]
    fn kvm_without_delegation_does_not_admit_unenforceable_cpu_cap() {
        let resources = Resources {
            delegated: false,
            vm: VmType::Kvm,
            ..Resources::fixture(vector(2000, 2 * MIB, 2 * MIB), ResourceVector::default())
        };
        let mut grant = ResourceGrant {
            charged: Some(vector(1000, MIB, MIB)),
            jobs: 2,
            cpu_limit_millis: 1500,
        };
        assert_eq!(
            resources.charge(&grant, Execution::NativeKvm),
            Err(RejectReason::ExceedsCapacity)
        );
        grant.cpu_limit_millis = 2000;
        assert_eq!(
            resources.charge(&grant, Execution::NativeKvm),
            Ok(vector(2000, MIB, MIB))
        );
    }

    #[test]
    fn native_static_and_granted_jobs_use_the_same_storage_budget() {
        let capacity = vector(4000, 8192 * MIB, 30 * MIB);
        let static_native = vector(1000, 2304 * MIB, 19 * MIB);
        let resources = Resources {
            vm: VmType::Kvm,
            native: Some(NativeCharge {
                disk_overhead: 7 * MIB,
                memory_overhead: 768 * MIB,
                root_overcommit_ratio: 1,
                static_budget: vector(1000, 2304 * MIB, 12 * MIB),
            }),
            ..Resources::fixture(capacity, vector(1000, 2048 * MIB, 22 * MIB))
        };
        let grant = ResourceGrant {
            charged: Some(vector(1000, 1536 * MIB, 12 * MIB)),
            jobs: 1,
            cpu_limit_millis: 1000,
        };
        assert_eq!(
            resources.charge(&grant, Execution::NativeKvm),
            Ok(static_native)
        );
        assert_eq!(
            resources.static_charge(Execution::NativeKvm),
            Ok(static_native)
        );
        assert!(!fits(static_native, resources.remaining([static_native])));
        assert_eq!(resources.advertised(capacity).disk_bytes, 23 * MIB);
        assert_eq!(resources.advertised(capacity).memory_bytes, 7424 * MIB);
        let oversized = ResourceGrant {
            charged: Some(vector(1000, 7424 * MIB + 1, MIB)),
            ..grant
        };
        assert_eq!(
            resources.charge(&oversized, Execution::NativeKvm),
            Err(RejectReason::ExceedsCapacity)
        );
        assert_eq!(resources.remaining([]), capacity);
    }

    #[test]
    fn native_overcommit_allows_the_last_of_24_slots_and_releases_the_same_charge() {
        let capacity = vector(24_000, 48 * MIB, 315 * MIB);
        let resources = native_resources(capacity);
        let static_charge = resources.static_charge(Execution::NativeKvm).unwrap();
        let grant = root_grant(12 * MIB);
        assert_eq!(static_charge, vector(1000, 2 * MIB, 13 * MIB));
        assert_eq!(
            resources.charge(&grant, Execution::NativeKvm),
            Ok(static_charge)
        );
        let remaining = resources.remaining([static_charge; 23]);
        assert_eq!(resources.advertised(remaining).disk_bytes, 18 * MIB);
        assert!(fits(static_charge, remaining));
        assert_eq!(
            resources.remaining([static_charge; 24]),
            vector(0, 0, 3 * MIB)
        );
        assert!(!fits(
            static_charge,
            resources.remaining([static_charge; 24])
        ));
        let mut live = [Some(static_charge); 24];
        live[7] = None;
        assert_eq!(resources.remaining(live.into_iter().flatten()), remaining);
    }

    #[test]
    fn native_grants_round_up_only_the_root_and_check_the_full_per_job_requirement() {
        let mut resources = native_resources(vector(2000, 4 * MIB, 19 * MIB));
        let grant = root_grant(12 * MIB);
        assert_eq!(
            resources.charge(&grant, Execution::NativeKvm),
            Ok(vector(1000, 2 * MIB, 13 * MIB))
        );
        assert_eq!(
            resources.charge(&root_grant(MIB + 1), Execution::NativeKvm),
            Ok(vector(1000, 2 * MIB, 7 * MIB + MIB / 2 + 1))
        );
        resources.capacity.disk_bytes -= 1;
        assert_eq!(
            resources.charge(&grant, Execution::NativeKvm),
            Err(RejectReason::ExceedsCapacity)
        );
        assert_eq!(
            resources.static_charge(Execution::NativeKvm),
            Err(RejectReason::ExceedsCapacity)
        );
    }

    #[test]
    fn native_reserves_cpu_burst_and_advertises_the_largest_root_that_fits() {
        let resources = native_resources(vector(8000, 16 * MIB, 100 * MIB));
        for (disk_left, advertised) in [(20, 26), (8, 2)] {
            let remaining = resources.remaining([vector(0, 0, (100 - disk_left) * MIB)]);
            assert_eq!(resources.advertised(remaining).disk_bytes, advertised * MIB);
            let grant = ResourceGrant {
                cpu_limit_millis: 1500,
                ..root_grant(advertised * MIB)
            };
            let charge = resources.charge(&grant, Execution::NativeKvm).unwrap();
            assert_eq!(charge.cpu_millis, 1500);
            assert!(fits(charge, remaining));
            let too_large = resources
                .charge(&root_grant(advertised * MIB + 1), Execution::NativeKvm)
                .unwrap();
            assert!(!fits(too_large, remaining));
        }
    }

    #[test]
    fn native_full_disk_overflow_is_rejected_without_inflating_advertised_capacity() {
        let capacity = vector(2000, 4 * MIB, u64::MAX);
        let resources = native_resources(capacity);
        let advertised = resources.advertised(capacity);
        assert_eq!(advertised.disk_bytes, u64::MAX - 7 * MIB);
        assert_eq!(
            resources.charge(&root_grant(u64::MAX), Execution::NativeKvm),
            Err(RejectReason::ExceedsCapacity)
        );
        assert_eq!(
            resources.charge(&root_grant(advertised.disk_bytes), Execution::NativeKvm),
            Ok(vector(
                1000,
                2 * MIB,
                7 * MIB + advertised.disk_bytes.div_ceil(2)
            ))
        );
    }

    #[test]
    fn kube_checks_enforceable_cpu_limit_against_capacity() -> Result<()> {
        let capacity = vector(2000, 4 * MIB, 31 * MIB);
        let mut resources = Resources::pod_fixture(capacity, vector(250, MIB, MIB))?;
        let grant = ResourceGrant {
            cpu_limit_millis: 2000,
            charged: Some(vector(1000, 2 * MIB, 4 * MIB)),
            jobs: 1,
        };
        assert_eq!(
            resources.charge(&grant, Execution::NativePod),
            Err(RejectReason::ExceedsCapacity)
        );
        resources.capacity.cpu_millis = 2250;
        assert_eq!(
            resources.charge(&grant, Execution::NativePod),
            Ok(vector(1250, 3 * MIB, 31 * MIB))
        );
        Ok(())
    }

    #[test]
    fn native_pod_advertises_only_certified_workspace_that_fits_physical_budget() -> Result<()> {
        let capacity = vector(3000, 6 * MIB, 77 * MIB - 1);
        let mut resources = Resources::pod_fixture(capacity, vector(0, 0, MIB))?;
        let runtime_overhead = vector(250, MIB, 0);
        // I, A and E cost 5 + 20 + 1 MiB before accounting for either D.
        for (disk_budget, advertised_disk) in [
            (31 * MIB - 1, 0),
            (31 * MIB, 4 * MIB),
            (46 * MIB - 1, 4 * MIB),
            (46 * MIB, 8 * MIB),
        ] {
            resources.capacity.disk_bytes = disk_budget;
            resources.include_runtime_overhead(runtime_overhead)?;
            assert_eq!(
                resources.package_disk_classes(),
                [
                    DiskClass::Fixed { bytes: 4 * MIB },
                    DiskClass::Fixed { bytes: 8 * MIB },
                ]
            );
            assert_eq!(
                resources.advertised(resources.remaining([])),
                vector(2750, 5 * MIB, advertised_disk),
                "disk budget {disk_budget}"
            );
        }
        resources.certified_disk_budget = 46 * MIB - 1;
        assert_eq!(
            resources.package_disk_classes(),
            [DiskClass::Fixed { bytes: 4 * MIB }]
        );

        resources.capacity = capacity;
        for (workspace, physical_disk, next_workspace) in
            [(4 * MIB, 31 * MIB, 4 * MIB), (8 * MIB, 46 * MIB, 0)]
        {
            let grant = ResourceGrant {
                charged: Some(vector(1000, 2 * MIB, workspace)),
                jobs: 1,
                cpu_limit_millis: 2000,
            };
            let charge = resources.charge(&grant, Execution::NativePod).unwrap();
            assert_eq!(charge, vector(1250, 3 * MIB, physical_disk));
            assert_eq!(
                resources.advertised(resources.remaining([charge])),
                vector(1500, 2 * MIB, next_workspace),
                "after admitting workspace {workspace}"
            );
        }
        Ok(())
    }

    #[test]
    fn fractional_cpu_limits_and_explicit_capacity_bound() -> Result<()> {
        let mut affinity = CpuSet::new();
        for cpu in [0, 2, 4, 6] {
            affinity.set(cpu);
        }
        let quota = cpu_limit("350000 100000\n")?;
        assert_eq!(cpu_capacity(&affinity, quota, None)?, 3500);
        assert_eq!(cpu_capacity(&affinity, quota, Some(3500))?, 3500);
        assert_eq!(
            cpu_capacity(&affinity, quota, Some(3501))
                .unwrap_err()
                .to_string(),
            "capacity.cpu_millis=3501 exceeds available capacity (3500)"
        );
        assert_eq!(
            cpu_capacity(&affinity, cpu_limit("max 100000\n")?, None)?,
            4000
        );
        affinity.unset(6);
        assert_eq!(cpu_capacity(&affinity, quota, None)?, 3000);
        assert_eq!(cpu_limit("55000 100000\n")?, 550);
        Ok(())
    }

    #[test]
    fn explicit_memory_cannot_overflow_bytes() {
        assert!(configured("memory", Some(u64::MAX), MIB, u64::MAX, 0).is_err());
    }

    proptest! {
        #[test]
        fn resource_ledger_reduces_only_for_live_assignments(
            events in prop::collection::vec((0u8..5, 0usize..8, any::<u64>(), 1u64..200, 1u64..200), 0..128)
        ) {
            let capacity = vector(200, 200, 200);
            let resources = Resources::fixture(capacity, vector(200, 200, 200));
            let mut live = [None; 8];
            for (event, slot, cpu, memory, disk) in events {
                match event {
                    0 if live[slot].is_none() => {
                        let grant = ResourceGrant {
                            charged: Some(vector(cpu % 210, memory, disk)),
                            jobs: 1,
                            cpu_limit_millis: (cpu % 210).max(1),
                        };
                        let free = resources.remaining(live.iter().copied().flatten());
                        if let Ok(charge) = resources.charge(&grant, Execution::NativeKvm)
                            && fits(charge, free)
                        {
                            live[slot] = Some(charge);
                        }
                    }
                    1 => live[slot] = None, // Completion or cancellation acknowledged.
                    4 => live.fill(None), // Process restart after cleanup.
                    _ => {} // Disconnect, renewal or duplicate assignment retain the charge.
                }
                let mut occupied = vector(0, 0, 0);
                for charge in live.iter().flatten() {
                    occupied.cpu_millis += charge.cpu_millis;
                    occupied.memory_bytes += charge.memory_bytes;
                    occupied.disk_bytes += charge.disk_bytes;
                }
                prop_assert!(fits(occupied, capacity));
                prop_assert_eq!(
                    resources.remaining(live.iter().copied().flatten()),
                    vector(200 - occupied.cpu_millis, 200 - occupied.memory_bytes, 200 - occupied.disk_bytes),
                );
            }
        }
    }
}
