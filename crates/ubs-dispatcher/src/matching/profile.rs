use std::collections::BTreeSet;
use std::ops::Deref;
use std::sync::Mutex;

use ubs_config::components::{FixedPackageResources, SizingSettings};
use ubs_db::build::workers::{WorkerHardware, WorkerHello, WorkerLinux};
use ubs_model::types::{Arch, ExecutionCapabilities, ExecutionProvider, ResourceVector};
use ubs_proto::MAX_WORKER_ID_BYTES;
use ubs_proto::execution::decode_capabilities;
use ubs_proto::worker::v1::Hello;

use crate::telemetry::MAX_BYTES;

const MAX_JOBS: u32 = 65_536;

#[derive(Debug)]
pub(crate) struct SessionProfile {
    pub(crate) worker: WorkerHello,
    pub(crate) execution: ExecutionCapabilities,
    pub(crate) fixed_package_resources: Option<FixedPackageResources>,
    free: Mutex<ResourceVector>,
}

impl SessionProfile {
    pub(crate) fn new(
        worker: WorkerHello,
        execution: ExecutionCapabilities,
        sizing: &SizingSettings,
    ) -> Self {
        let fixed_package_resources = if execution.provider() == ExecutionProvider::Kubernetes {
            sizing
                .pools
                .get(&worker.pool)
                .and_then(|pool| pool.fixed_package_resources)
        } else {
            None
        };
        Self {
            worker,
            execution,
            fixed_package_resources,
            free: Mutex::default(),
        }
    }

    pub(crate) fn free(&self) -> ResourceVector {
        *self.free.lock().expect("worker capacity snapshot poisoned")
    }

    pub(crate) fn set_free(&self, free: ResourceVector) -> bool {
        let mut current = self.free.lock().expect("worker capacity snapshot poisoned");
        std::mem::replace(&mut *current, free) != free
    }

    pub(crate) fn effective_capacity(&self) -> Option<ResourceVector> {
        self.capacity
            .filter(|cap| cap.cpu_millis != 0 && cap.memory_bytes != 0 && cap.disk_bytes != 0)
    }
}

impl Deref for SessionProfile {
    type Target = WorkerHello;

    fn deref(&self) -> &WorkerHello {
        &self.worker
    }
}

pub(crate) fn session_profile(hello: &Hello, sizing: &SizingSettings) -> Option<SessionProfile> {
    if !valid_worker_id(&hello.worker_id) || hello.slots == 0 {
        return None;
    }
    let execution = decode_capabilities(hello).ok()?;
    if execution
        .build_arches()
        .iter()
        .any(|arch| !execution.offers().iter().any(|offer| &offer.arch == arch))
    {
        return None;
    }
    let labels: BTreeSet<_> = hello.capabilities.iter().cloned().collect();
    if labels.len() != hello.capabilities.len() {
        return None;
    }
    let host_arch: Arch = execution.host_arch().clone();
    let mut build_arches = execution.build_arches().to_vec();
    if let Some(native) = build_arches.iter().position(|arch| arch == &host_arch) {
        build_arches[..=native].rotate_right(1);
    }
    let worker = WorkerHello {
        capacity: hello.capacity.as_ref().map(|raw| ResourceVector {
            cpu_millis: raw.cpu_millis,
            memory_bytes: known_bytes(raw.memory_bytes),
            disk_bytes: known_bytes(raw.disk_bytes),
        }),
        execution_class: Some(execution.execution_class()),
        capabilities: labels,
        worker_id: hello.worker_id.clone(),
        pool: hello.pool.clone(),
        host_arch,
        build_arches,
        hardware: hello.hardware.as_ref().map(|hardware| WorkerHardware {
            cpu_flags: hardware.cpu_flags.clone(),
            processors: hardware.processors,
            jobs: if hardware.jobs <= MAX_JOBS {
                hardware.jobs
            } else {
                0
            },
            memory: known_bytes(hardware.memory),
            swap: known_bytes(hardware.swap),
            disk: known_bytes(hardware.disk),
            nativeonly: hardware.nativeonly,
        }),
        sandbox: hello.sandbox.clone(),
        host_labels: hello.hostlabels.clone(),
        linux: hello.linux.as_ref().map(|linux| WorkerLinux {
            version: linux.version.clone(),
            flavor: linux.flavor.clone(),
        }),
        worker_version: hello.worker_version.clone(),
        protocol_revision: hello.protocol_revision,
        slots: hello.slots,
    };
    Some(SessionProfile::new(worker, execution, sizing))
}

// Sizing treats zero as unknown; don't turn implausible reports into real capacity.
fn known_bytes(bytes: u64) -> u64 {
    if bytes <= MAX_BYTES { bytes } else { 0 }
}

fn valid_worker_id(id: &str) -> bool {
    // Same byte-level grammar as the workers_id_check PostgreSQL constraint.
    let mut bytes = id.bytes();
    id.len() <= MAX_WORKER_ID_BYTES
        && bytes
            .next()
            .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || b"._:/-".contains(&byte))
}
