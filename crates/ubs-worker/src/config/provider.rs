use std::{collections::BTreeMap, net::IpAddr};

use anyhow::{Result, ensure};
use schemars::JsonSchema;
use serde::Deserialize;

use super::{NativeKvm, Vm, VmType, optional_section, size_text};
use crate::kube::Kubernetes;

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Provider {
    kind: Kind,
    #[serde(default = "default_disk_low_percent")]
    #[schemars(range(min = 1, max = 98))]
    disk_low_percent: u8,
    #[serde(default = "default_disk_high_percent")]
    #[schemars(range(min = 2, max = 99))]
    disk_high_percent: u8,
    #[serde(default, deserialize_with = "optional_section")]
    kvm: Option<KvmSettings>,
    #[serde(default, deserialize_with = "optional_section")]
    podman: Option<PodmanSettings>,
    #[serde(default, deserialize_with = "optional_section")]
    kubernetes: Option<KubernetesSettings>,
}

const fn default_disk_low_percent() -> u8 {
    75
}

const fn default_disk_high_percent() -> u8 {
    85
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Kvm,
    Podman,
    Kubernetes,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct KvmSettings {
    vm: Vm,
    budget: NativeKvm,
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct PodmanSettings {
    #[schemars(range(min = 65536))]
    pub(crate) userns_size: u32,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct KubernetesSettings {
    /// Trusted phase image for a Yocto pool. Package uses its workload image.
    #[serde(default, deserialize_with = "optional_section")]
    #[schemars(with = "String")]
    worker_image: Option<String>,
    /// Omit for user namespaces; set to a Kata RuntimeClass name otherwise.
    #[serde(default, deserialize_with = "optional_section")]
    #[schemars(with = "String")]
    runtime_class: Option<String>,
    namespace: String,
    owner: String,
    apparmor_profile: Option<String>,
    storage_ip: IpAddr,
    storage_hostname: String,
    node_selector: BTreeMap<String, String>,
    #[serde(default = "default_budget", with = "size_text::mib_u64")]
    #[schemars(schema_with = "size_text::mib_u64_schema")]
    input_budget: u64,
    #[serde(default = "default_budget", with = "size_text::mib_u64")]
    #[schemars(schema_with = "size_text::mib_u64_schema")]
    output_budget: u64,
    #[serde(
        default = "crate::kube::default_disk_overhead",
        with = "size_text::mib_u64"
    )]
    #[schemars(schema_with = "size_text::mib_u64_schema")]
    disk_overhead: u64,
}

const fn default_budget() -> u64 {
    1024
}

impl Provider {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            matches!(
                (&self.kind, &self.kvm, &self.podman, &self.kubernetes),
                (Kind::Kvm, Some(_), None, None)
                    | (Kind::Podman, None, Some(_), None)
                    | (Kind::Kubernetes, None, None, Some(_))
            ),
            "provider requires exactly one settings section matching provider.kind"
        );
        ensure!(
            0 < self.disk_low_percent
                && self.disk_low_percent < self.disk_high_percent
                && self.disk_high_percent < 100,
            "provider requires 0 < disk_low_percent < disk_high_percent < 100"
        );
        if let Some(settings) = &self.podman {
            ensure!(
                settings.userns_size >= 65_536,
                "provider.podman.userns_size must cover the standard OCI system IDs"
            );
        }
        Ok(())
    }

    pub(super) fn vm_type(&self) -> VmType {
        match self.kind {
            Kind::Kvm => VmType::Kvm,
            Kind::Podman => VmType::Podman,
            Kind::Kubernetes => VmType::Kube,
        }
    }

    pub(super) fn vm(&self) -> &Vm {
        static DEFAULT_VM: Vm = Vm::DEFAULT;
        self.kvm
            .as_ref()
            .map_or(&DEFAULT_VM, |settings| &settings.vm)
    }

    pub(super) fn budget(&self) -> Option<&NativeKvm> {
        self.kvm.as_ref().map(|settings| &settings.budget)
    }

    pub(super) fn podman(&self) -> Option<&PodmanSettings> {
        self.podman.as_ref()
    }

    pub(super) fn disk_watermarks(&self) -> (u8, u8) {
        (self.disk_low_percent, self.disk_high_percent)
    }

    pub(super) fn kubernetes(&self, image: String) -> Option<Kubernetes> {
        let settings = self.kubernetes.as_ref()?;
        Some(Kubernetes {
            namespace: settings.namespace.clone(),
            owner: settings.owner.clone(),
            image,
            apparmor_profile: settings.apparmor_profile.clone(),
            storage_ip: settings.storage_ip,
            storage_hostname: settings.storage_hostname.clone(),
            node_selector: settings.node_selector.clone(),
            runtime_class: settings.runtime_class.clone(),
            input_budget: settings.input_budget,
            output_budget: settings.output_budget,
            disk_overhead: settings.disk_overhead,
        })
    }

    pub(super) fn kubernetes_worker_image(&self) -> Option<&str> {
        self.kubernetes.as_ref()?.worker_image.as_deref()
    }
}
