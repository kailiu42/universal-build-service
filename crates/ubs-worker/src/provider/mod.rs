//! Runtime qualification and ownership for one worker identity.

pub(crate) mod kvm;
pub(crate) mod podman;

use std::{collections::BTreeSet, ffi::OsStr, sync::Arc};

use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256 as Hasher};
use ubs_model::{
    types::{
        Arch, ExecutionCapabilities, ExecutionClass, ExecutionFeature, ExecutionOffer,
        ExecutionProvider, OfferedWorkload, PackageFormat, Sha256, YoctoExecutor,
    },
    yocto::{YoctoRelease, YoctoSchemaVersion},
};
use ubs_proto::worker::v1::YoctoRelease as WireRelease;
use ubs_proto::{
    PROJECT_BOOT_PROTOCOL_REVISION, RESOURCE_PROTOCOL_REVISION, YOCTO_CAPABILITY,
    YOCTO_PROTOCOL_REVISION,
    worker::v1::{ExecutionClass as WireClass, Hello},
};

use crate::{
    EMBEDDED_AGENT, Runtime, cgroup,
    config::WorkerConfig,
    executor::{self, VmType, native, pesign},
    kube,
    resources::Resources,
    slot, yocto,
};

// Revision 3 has no selection message. Retain its capability labels until the
// control plane switches to the typed offers.
pub(crate) struct Probed {
    pub(crate) native_kvm: Option<native::Profiles>,
    pub(crate) cgroups: Option<Arc<cgroup::Cgroups>>,
    pub(crate) kube: Option<kube::Controller>,
    pub(crate) yocto: Option<yocto::Host>,
}

pub(crate) enum PackageProvider<'a> {
    Kvm,
    Kubernetes(&'a kube::Controller),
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
            _ => bail!("worker has no qualified Package provider"),
        }
    }
}

pub(crate) fn check_supported(config: &WorkerConfig) -> Result<()> {
    ensure!(
        config.podman().is_none() && config.vm_type() != VmType::Podman,
        "provider.podman: {}",
        podman::UNAVAILABLE
    );
    Ok(())
}

impl Probed {
    pub(crate) async fn open(config: &WorkerConfig) -> Result<Self> {
        check_supported(config)?;
        let native_kvm = native::load(config)?;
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
                controller.bind_identity(
                    &config.worker.id,
                    &config.worker.pool,
                    config
                        .package_profile_digest()
                        .context("missing Package profile")?,
                )?;
                (Some(controller), None)
            }
            VmType::Podman => unreachable!("unsupported provider rejected"),
        };
        let yocto = match config.yocto() {
            Some(settings) => Some(yocto::Host::open(settings, config).await?),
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
        let arches = hello
            .buildarch
            .iter()
            .map(|value| Arch::try_from(value.as_str()))
            .collect::<Result<Vec<_>, _>>()?;
        let (provider, class, wire_class) = match config.vm_type() {
            VmType::Kvm => (ExecutionProvider::Kvm, ExecutionClass::Kvm, WireClass::Kvm),
            VmType::Kube if config.kubernetes().is_some_and(kube::Kubernetes::is_kata) => (
                ExecutionProvider::Kubernetes,
                ExecutionClass::Kata,
                WireClass::Kata,
            ),
            VmType::Kube => (
                ExecutionProvider::Kubernetes,
                ExecutionClass::Container,
                WireClass::Container,
            ),
            VmType::Podman => bail!("provider.podman has no certified workload"),
        };
        let mut offers = Vec::new();
        hello.capabilities.clone_from(&config.worker.capabilities);
        hello.capacity = Some(resources.advertised(resources.remaining([])));
        hello.execution_class = wire_class as i32;
        hello.protocol_revision = RESOURCE_PROTOCOL_REVISION;
        if let Some(yocto) = &self.yocto {
            // A Yocto worker has no other workload to offer, and capabilities
            // cannot be empty. Fail startup rather than register an unusable worker.
            let disk_class = resources
                .yocto_disk_class()
                .context("Yocto disk capacity cannot provide an executable disk class")?;
            hello.capabilities.push(YOCTO_CAPABILITY.to_owned());
            hello.protocol_revision = YOCTO_PROTOCOL_REVISION;
            let profile = config
                .yocto_profile_digest()
                .context("missing Yocto profile")?;
            for (release, digest) in yocto.verified_executors() {
                let (release, boundary) = match release {
                    WireRelease::Kirkstone => {
                        (YoctoRelease::Kirkstone, b"kvm-yocto-kirkstone".as_slice())
                    }
                    WireRelease::Scarthgap => {
                        (YoctoRelease::Scarthgap, b"kvm-yocto-scarthgap".as_slice())
                    }
                    WireRelease::Unspecified => bail!("unrecognized probed Yocto release"),
                };
                let manifest_digest =
                    Sha256::try_from(digest.strip_prefix("sha256:").unwrap_or(digest))?;
                let executor = YoctoExecutor {
                    release,
                    manifest_digest,
                };
                let digest = profile_digest(
                    profile,
                    boundary,
                    executor.manifest_digest.as_str().as_bytes(),
                )?;
                // These are model job-document versions, not legacy wire task
                // revisions; D maps them when it binds the selection.
                for arch in &arches {
                    offers.push(ExecutionOffer {
                        arch: arch.clone(),
                        workload: OfferedWorkload::Yocto {
                            executor: executor.clone(),
                            task_schemas: vec![YoctoSchemaVersion::V1],
                        },
                        profile_digest: digest.clone(),
                        features: Vec::new(),
                        disk_classes: vec![disk_class],
                    });
                }
            }
        } else {
            let disk_classes = resources.disk_classes();
            let profile = config
                .package_profile_digest()
                .context("missing Package profile")?;
            if let Some(native) = &self.native_kvm {
                hello.protocol_revision = PROJECT_BOOT_PROTOCOL_REVISION;
                hello
                    .capabilities
                    .extend(native.capabilities().map(str::to_owned));
                if offers_pesign(config, EMBEDDED_AGENT) {
                    hello.capabilities.push(pesign::CAPABILITY.to_owned());
                }
            } else {
                hello.capabilities.push(kube::NATIVE_CAPABILITY.to_owned());
            }
            let boundary = config
                .kubernetes()
                .map_or("kvm", kube::Kubernetes::probe_identity);
            for (format, wire_format, key) in [
                (
                    PackageFormat::Rpm,
                    ubs_proto::builder::v1::RecipeFormat::Rpm,
                    b"rpm".as_slice(),
                ),
                (
                    PackageFormat::Deb,
                    ubs_proto::builder::v1::RecipeFormat::Debian,
                    b"deb",
                ),
                (
                    PackageFormat::Arch,
                    ubs_proto::builder::v1::RecipeFormat::Arch,
                    b"arch",
                ),
                (
                    PackageFormat::Apk,
                    ubs_proto::builder::v1::RecipeFormat::Alpine,
                    b"apk",
                ),
            ] {
                if !config.admits_package(format)
                    || self
                        .native_kvm
                        .as_ref()
                        .is_some_and(|p| !p.formats().any(|f| f == wire_format))
                {
                    continue;
                }
                let features =
                    if format == PackageFormat::Rpm && offers_pesign(config, EMBEDDED_AGENT) {
                        vec![ExecutionFeature::PesignFollowup]
                    } else {
                        Vec::new()
                    };
                offers.push(ExecutionOffer {
                    arch: host.clone(),
                    workload: OfferedWorkload::Package { format },
                    profile_digest: profile_digest(profile, boundary.as_bytes(), key)?,
                    features,
                    disk_classes: disk_classes.clone(),
                });
            }
        }
        Ok(ExecutionCapabilities::new(
            provider, class, host, arches, offers,
        )?)
    }
}

pub(crate) fn offers_pesign(config: &WorkerConfig, agent: &[u8]) -> bool {
    config.vm_type() == VmType::Kvm
        && config.admits_package(PackageFormat::Rpm)
        && config.package().is_some_and(|pkg| pkg.pesign())
        && !agent.is_empty()
}

fn profile_digest(profile: [u8; 32], boundary: &[u8], workload: &[u8]) -> Result<Sha256> {
    let mut hash = Hasher::new();
    hash.update(b"ubs-worker/provider-probe/v1\0");
    hash.update(profile);
    hash.update(boundary);
    hash.update(b"\0");
    hash.update(workload);
    Ok(Sha256::try_from(hex::encode(hash.finalize()))?)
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
