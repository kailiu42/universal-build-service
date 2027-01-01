//! Runtime qualification and ownership for one worker identity.

pub(crate) mod kvm;
pub(crate) mod podman;
pub(crate) mod podman_yocto;

use std::{collections::BTreeSet, ffi::OsStr, fs::File, net::Ipv4Addr, sync::Arc};

use anyhow::{Context, Result, bail, ensure};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ubs_model::{
    types::{
        Arch, ExecutionCapabilities, ExecutionClass, ExecutionFeature, ExecutionOffer,
        ExecutionProvider, OfferedWorkload, PackageFormat, Sha256, YoctoExecutor, YoctoTaskSchema,
    },
    yocto::YoctoRelease,
};
use ubs_proto::worker::v1::YoctoRelease as WireRelease;
use ubs_proto::{
    execution::{encode_class, encode_offer, encode_provider},
    worker::v1::Hello,
    yocto::PREPARE_SCHEMA_V1,
};

use crate::{
    EMBEDDED_AGENT, Runtime, cgroup,
    config::WorkerConfig,
    executor::{self, VmType, native},
    kube,
    resources::Resources,
    slot, yocto,
};

pub(crate) struct Probed {
    pub(crate) native_kvm: Option<native::Profiles>,
    pub(crate) cgroups: Option<Arc<cgroup::Cgroups>>,
    pub(crate) kube: Option<kube::Controller>,
    pub(crate) podman: Option<Arc<podman::Podman>>,
    pub(crate) yocto: Option<yocto::Host>,
}

pub(crate) enum PackageProvider<'a> {
    Kvm,
    Kubernetes(&'a kube::Controller),
    Podman(&'a podman::Podman),
}

/// A deployment-owned attachment. Its configuration is not an egress ACL.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(tag = "provider", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum SourceNetwork {
    Kvm {
        tap: String,
        address: Ipv4Addr,
        prefix: u8,
        gateway: Ipv4Addr,
        dns: Ipv4Addr,
    },
    Podman {
        network: String,
        dns: Ipv4Addr,
    },
}

impl SourceNetwork {
    pub(crate) fn validate(&self) -> Result<()> {
        match self {
            Self::Kvm {
                tap,
                address,
                prefix,
                gateway,
                dns,
            } => {
                ensure!(
                    network_name(tap, 15) && tap != "lo",
                    "invalid source TAP name"
                );
                ensure!(
                    (1..=30).contains(prefix)
                        && [address, gateway, dns].into_iter().all(|ip| unicast(*ip)),
                    "source TAP requires a usable IPv4 address, gateway and DNS server"
                );
                let host = u32::MAX >> *prefix;
                let address = u32::from(*address);
                let gateway = u32::from(*gateway);
                ensure!(
                    address != gateway
                        && address & !host == gateway & !host
                        && ![0, host].contains(&(address & host))
                        && ![0, host].contains(&(gateway & host)),
                    "source TAP gateway must be a different host on the configured subnet"
                );
            }
            Self::Podman { network, dns } => {
                ensure!(
                    network_name(network, 128)
                        && !matches!(
                            network.as_str(),
                            "bridge"
                                | "default"
                                | "host"
                                | "none"
                                | "pasta"
                                | "podman"
                                | "private"
                                | "slirp4netns"
                        ),
                    "source network must name a non-default Podman network"
                );
                ensure!(
                    unicast(*dns),
                    "source network requires an explicit IPv4 DNS server"
                );
            }
        }
        Ok(())
    }

    pub(crate) fn validate_for(&self, provider: ExecutionProvider) -> Result<()> {
        ensure!(
            matches!(
                (provider, self),
                (ExecutionProvider::Kvm, Self::Kvm { .. })
                    | (ExecutionProvider::Podman, Self::Podman { .. })
            ),
            "Yocto source network does not match the worker provider"
        );
        self.validate()
    }
}

fn network_name(name: &str, max: usize) -> bool {
    name.len() <= max
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
}

fn unicast(ip: Ipv4Addr) -> bool {
    let first = ip.octets()[0];
    first > 0 && first < 224 && !ip.is_loopback() && !ip.is_link_local()
}

fn stage_network(
    stage: kvm::Stage,
    network: Option<&SourceNetwork>,
) -> Result<Option<&SourceNetwork>> {
    ensure!(
        stage.needs_source_network() == network.is_some(),
        "Yocto {} stage {} a source network",
        stage.name(),
        if stage.needs_source_network() {
            "requires"
        } else {
            "cannot use"
        },
    );
    Ok(network)
}

impl Runtime {
    pub(crate) fn package_provider(&self) -> Result<PackageProvider<'_>> {
        ensure!(
            self.config.package().is_some(),
            "worker has no Package workload"
        );
        match (self.config.vm_type(), &self.kube) {
            (VmType::Kvm, None) if self.native_kvm.is_some() => Ok(PackageProvider::Kvm),
            (VmType::Kube, Some(controller)) => Ok(PackageProvider::Kubernetes(controller)),
            (VmType::Podman, None) => Ok(PackageProvider::Podman(
                self.podman
                    .as_deref()
                    .context("missing qualified Podman provider")?,
            )),
            _ => bail!("worker has no qualified Package provider"),
        }
    }
}

impl Probed {
    pub(crate) async fn open(config: &WorkerConfig, build_root: &File) -> Result<Self> {
        let native_kvm = native::load(config)?;
        let podman = if config.podman().is_some() {
            Some(Arc::new(podman::Podman::open(config, build_root).await?))
        } else {
            None
        };
        let (kube, cgroups) = match config.vm_type() {
            VmType::Kvm => {
                let groups = if config.yocto().is_some() {
                    cgroup::Cgroups::setup_yocto()?
                } else {
                    cgroup::Cgroups::setup_native()?
                };
                (None, Some(Arc::new(groups)))
            }
            VmType::Kube => {
                let settings = config.kubernetes().context("missing Kubernetes provider")?;
                let controller =
                    kube::Controller::new(settings, config.build.root_dir.clone()).await?;
                controller.bind_identity(&config.worker.id, &config.worker.pool)?;
                (Some(controller), None)
            }
            VmType::Podman => (None, None),
        };
        let yocto = match config.yocto() {
            Some(settings) => Some(yocto::Host::open(settings, config, podman.as_deref()).await?),
            None => None,
        };
        if let Some(groups) = &cgroups {
            reap_local_slots(config, groups).await?;
        }
        if let Some(host) = &yocto {
            host.cleanup_workspaces()?;
        }
        Ok(Self {
            native_kvm,
            cgroups,
            kube,
            podman,
            yocto,
        })
    }

    pub(crate) async fn qualify(&self, resources: &mut Resources) -> Result<()> {
        if let Some(controller) = &self.kube {
            resources.include_runtime_overhead(controller.overhead().await?)?;
            controller.preflight().await?;
        }
        Ok(())
    }

    pub(crate) fn describe(
        &self,
        config: &WorkerConfig,
        resources: &Resources,
        hello: &mut Hello,
    ) -> Result<ExecutionCapabilities> {
        let host = Arch::try_from(hello.hostarch.as_str())?;
        let mut arches = hello
            .buildarch
            .iter()
            .map(|value| Arch::try_from(value.as_str()))
            .collect::<Result<Vec<_>, _>>()?;
        let (provider, class) = match config.vm_type() {
            VmType::Kvm => (ExecutionProvider::Kvm, ExecutionClass::Kvm),
            VmType::Kube if config.kubernetes().is_some_and(kube::Kubernetes::is_kata) => {
                (ExecutionProvider::Kubernetes, ExecutionClass::Kata)
            }
            VmType::Kube => (ExecutionProvider::Kubernetes, ExecutionClass::Container),
            VmType::Podman => {
                ensure!(
                    self.podman.is_some(),
                    "provider.podman has no qualified runtime"
                );
                (ExecutionProvider::Podman, ExecutionClass::Container)
            }
        };
        let mut offers = Vec::new();
        hello.capabilities.clone_from(&config.worker.capabilities);
        hello.capacity = Some(resources.advertised(resources.remaining([])));
        hello.execution_class = encode_class(class).into();
        hello.provider = encode_provider(provider).into();
        if let Some(yocto) = &self.yocto {
            // A Yocto worker has no other workload to offer, and capabilities
            // cannot be empty. Fail startup rather than register an unusable worker.
            let disk_class = resources
                .yocto_disk_class()
                .context("nominal Yocto disk budget cannot provide an executable disk class")?;
            for (release, digest) in yocto.verified_executors() {
                let release = match release {
                    WireRelease::Scarthgap => YoctoRelease::Scarthgap,
                    WireRelease::Unspecified => bail!("unrecognized probed Yocto release"),
                };
                let manifest_digest =
                    Sha256::try_from(digest.strip_prefix("sha256:").unwrap_or(digest))?;
                let executor = YoctoExecutor {
                    release,
                    manifest_digest,
                };
                offers.push(ExecutionOffer {
                    arch: host.clone(),
                    workload: OfferedWorkload::Yocto {
                        executor,
                        task_schemas: vec![YoctoTaskSchema::V1, YoctoTaskSchema::V2],
                        prepare_schemas: if yocto.supports_preparation() {
                            vec![PREPARE_SCHEMA_V1]
                        } else {
                            Vec::new()
                        },
                    },
                    features: Vec::new(),
                    disk_classes: vec![disk_class],
                });
            }
        } else {
            let disk_classes = resources.package_disk_classes();
            ensure!(
                !disk_classes.is_empty(),
                "nominal Package disk budget cannot provide an executable disk class"
            );
            let pesign = offers_pesign(config, EMBEDDED_AGENT);
            for (format, wire_format) in [
                (
                    PackageFormat::Rpm,
                    ubs_proto::builder::v1::RecipeFormat::Rpm,
                ),
                (
                    PackageFormat::Deb,
                    ubs_proto::builder::v1::RecipeFormat::Debian,
                ),
                (
                    PackageFormat::Arch,
                    ubs_proto::builder::v1::RecipeFormat::Arch,
                ),
                (
                    PackageFormat::Apk,
                    ubs_proto::builder::v1::RecipeFormat::Alpine,
                ),
            ] {
                if !config.admits_package(format)
                    || self
                        .native_kvm
                        .as_ref()
                        .is_some_and(|p| !p.formats().any(|f| f == wire_format))
                    || self
                        .podman
                        .as_ref()
                        .is_some_and(|p| !p.offers_package(format))
                {
                    continue;
                }
                let features = if format == PackageFormat::Rpm && pesign {
                    vec![ExecutionFeature::PesignFollowup]
                } else {
                    Vec::new()
                };
                offers.push(ExecutionOffer {
                    arch: host.clone(),
                    workload: OfferedWorkload::Package { format },
                    features,
                    disk_classes: disk_classes.clone(),
                });
            }
        }
        arches.retain(|arch| offers.iter().any(|offer| &offer.arch == arch));
        hello
            .buildarch
            .retain(|arch| arches.iter().any(|offered| offered.as_str() == arch));
        let capabilities = ExecutionCapabilities::new(provider, class, host, arches, offers)?;
        hello.offers = capabilities.offers().iter().map(encode_offer).collect();
        for offer in capabilities.offers() {
            tracing::info!(
                worker = %hello.worker_id,
                pool = %hello.pool,
                ?provider,
                execution_class = ?class,
                arch = %offer.arch.as_str(),
                workload = ?offer.workload,
                "qualified execution offer"
            );
        }
        Ok(capabilities)
    }
}

pub(crate) fn offers_pesign(config: &WorkerConfig, agent: &[u8]) -> bool {
    config.vm_type() == VmType::Kvm
        && config.admits_package(PackageFormat::Rpm)
        && config.package().is_some_and(|pkg| pkg.pesign())
        && !agent.is_empty()
}

async fn reap_local_slots(config: &WorkerConfig, groups: &cgroup::Cgroups) -> Result<()> {
    let mut slots = groups.slots()?.into_iter().collect::<BTreeSet<_>>();
    for entry in std::fs::read_dir(&config.build.root_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(slot) = name.to_str().and_then(|name| name.parse::<u32>().ok()) else {
            continue;
        };
        if name == OsStr::new(&slot.to_string())
            && (slot < config.worker.slots
                || (entry.file_type()?.is_dir()
                    && entry
                        .path()
                        .join(slot::OWNER)
                        .symlink_metadata()
                        .is_ok_and(|meta| meta.is_file())))
        {
            slots.insert(slot);
        }
    }
    for slot in slots {
        let root = config.build.root_dir.join(slot.to_string());
        if root.try_exists()? {
            ensure!(
                root.symlink_metadata()?.is_dir()
                    && root.join(slot::OWNER).symlink_metadata()?.is_file(),
                "refusing cleanup of an unmanaged slot directory"
            );
        }
        groups.cleanup(slot, config.build.kill_grace).await?;
        executor::clear_root(&root).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_source_stages_accept_an_attachment() -> Result<()> {
        let network = SourceNetwork::Podman {
            network: "source-1-0".into(),
            dns: "192.0.2.53".parse()?,
        };
        for stage in [kvm::Stage::Resolve, kvm::Stage::Fetch] {
            assert!(stage_network(stage, None).is_err());
            assert!(stage_network(stage, Some(&network))?.is_some());
        }
        for stage in [kvm::Stage::Plan, kvm::Stage::Build] {
            assert!(stage_network(stage, Some(&network)).is_err());
            assert!(stage_network(stage, None)?.is_none());
        }
        assert!(network.validate_for(ExecutionProvider::Kvm).is_err());
        network.validate_for(ExecutionProvider::Podman)?;
        Ok(())
    }

    #[test]
    fn source_network_rejects_namespace_modes_and_impossible_guest_routes() -> Result<()> {
        let dns = "192.0.2.53".parse()?;
        for network in [
            "host",
            "podman",
            "none",
            "pasta",
            "other:ip=1",
            "other,bridge",
        ] {
            let source = SourceNetwork::Podman {
                network: network.into(),
                dns,
            };
            assert!(source.validate().is_err(), "{network}");
        }
        let address = "192.0.2.2".parse()?;
        for (gateway, prefix) in [
            ("192.0.2.2", 24),
            ("192.0.2.255", 24),
            ("192.0.2.0", 24),
            ("198.51.100.1", 24),
            ("192.0.2.1", 32),
        ] {
            let network = SourceNetwork::Kvm {
                tap: "source-1-0".into(),
                address,
                prefix,
                gateway: gateway.parse()?,
                dns,
            };
            assert!(network.validate().is_err(), "{gateway}/{prefix}");
        }
        Ok(())
    }
}
