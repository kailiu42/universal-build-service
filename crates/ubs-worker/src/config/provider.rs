use std::{collections::BTreeMap, net::IpAddr, path::PathBuf};

use anyhow::{Result, ensure};
use schemars::JsonSchema;
use serde::Deserialize;
use ubs_scratch::admission::{KATA_RUNTIME, USERNS_RUNTIME};

use super::{NativeKvm, Vm, VmType, absolute_path, optional_section, size_text};
use crate::kube::{Kubernetes, NativeVolume};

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

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct PodmanSettings {
    quota_root: PathBuf,
    #[schemars(range(min = 1))]
    userns_size: u32,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct KubernetesSettings {
    mode: KubeMode,
    #[serde(default, deserialize_with = "optional_section")]
    runtime_class: Option<String>,
    namespace: String,
    owner: String,
    apparmor_profile: Option<String>,
    storage_ip: IpAddr,
    storage_hostname: String,
    node_selector: BTreeMap<String, String>,
    volume: NativeVolume,
    #[serde(
        default = "crate::kube::default_disk_overhead",
        with = "size_text::mib_u64"
    )]
    #[schemars(schema_with = "size_text::mib_u64_schema")]
    disk_overhead: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum KubeMode {
    Userns,
    Kata,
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
            absolute_path("provider.podman.quota_root", &settings.quota_root)?;
            ensure!(
                settings.userns_size > 0,
                "provider.podman.userns_size must be positive"
            );
        }
        if let Some(settings) = &self.kubernetes {
            match settings.mode {
                KubeMode::Userns => ensure!(
                    settings.runtime_class.is_none(),
                    "provider.kubernetes.runtime_class is only valid in Kata mode"
                ),
                KubeMode::Kata => ensure!(
                    settings.runtime_class.as_deref() == Some(KATA_RUNTIME),
                    "Kata mode requires provider.kubernetes.runtime_class: {KATA_RUNTIME}"
                ),
            }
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
        let runtime = match settings.mode {
            KubeMode::Userns => USERNS_RUNTIME,
            KubeMode::Kata => KATA_RUNTIME,
        };
        Some(Kubernetes {
            namespace: settings.namespace.clone(),
            owner: settings.owner.clone(),
            image,
            apparmor_profile: settings.apparmor_profile.clone(),
            storage_ip: settings.storage_ip,
            storage_hostname: settings.storage_hostname.clone(),
            node_selector: settings.node_selector.clone(),
            native: settings.volume.clone().with_runtime(runtime.into()),
            disk_overhead: settings.disk_overhead,
        })
    }
}
