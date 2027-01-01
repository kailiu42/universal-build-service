use std::{
    fs::File,
    io::Read,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, openat2};
use schemars::JsonSchema;
use serde::{Deserialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use ubs_model::types::PackageFormat;

use super::{VmType, absolute_path, optional_section, provider::Provider};
use crate::{kube::Kubernetes, yocto};

const MAX_PROFILE_BYTES: usize = 1024 * 1024;

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Workloads {
    #[serde(default, deserialize_with = "optional_section")]
    pub(super) package: Option<PackageSettings>,
    #[serde(default, deserialize_with = "optional_section")]
    yocto: Option<YoctoSettings>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct PackageSettings {
    #[schemars(length(min = 1))]
    formats: Vec<Format>,
    profile: PathBuf,
    #[serde(default)]
    pesign: bool,
}

impl PackageSettings {
    pub(crate) fn pesign(&self) -> bool {
        self.pesign
    }

    pub(super) fn admits(&self, format: PackageFormat) -> bool {
        self.formats.contains(&Format::from(format))
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct YoctoSettings {
    profile: PathBuf,
    workspace_dir: PathBuf,
    cache_dir: PathBuf,
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Format {
    Rpm,
    Deb,
    Arch,
    Apk,
}

impl From<PackageFormat> for Format {
    fn from(value: PackageFormat) -> Self {
        match value {
            PackageFormat::Rpm => Self::Rpm,
            PackageFormat::Deb => Self::Deb,
            PackageFormat::Arch => Self::Arch,
            PackageFormat::Apk => Self::Apk,
        }
    }
}

impl From<Format> for PackageFormat {
    fn from(value: Format) -> Self {
        match value {
            Format::Rpm => Self::Rpm,
            Format::Deb => Self::Deb,
            Format::Arch => Self::Arch,
            Format::Apk => Self::Apk,
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct Resolved {
    pub(super) kubernetes: Option<Kubernetes>,
    pub(super) podman_images: Vec<(PackageFormat, String)>,
    pub(super) package_digest: Option<[u8; 32]>,
    pub(super) yocto: Option<(yocto::Settings, [u8; 32])>,
}

impl Workloads {
    pub(super) fn validate(&self, vm: VmType) -> Result<()> {
        ensure!(
            self.package.is_some() != self.yocto.is_some(),
            "workloads requires exactly one of package or yocto"
        );
        ensure!(
            self.yocto.is_none() || vm != VmType::Kube,
            "Kubernetes does not support workloads.yocto"
        );
        if let Some(package) = &self.package {
            ensure!(
                !package.formats.is_empty()
                    && package
                        .formats
                        .iter()
                        .enumerate()
                        .all(|(i, format)| !package.formats[..i].contains(format)),
                "workloads.package.formats must be nonempty and contain no duplicates"
            );
            ensure!(
                !package.pesign() || vm == VmType::Kvm && package.admits(PackageFormat::Rpm),
                "workloads.package.pesign requires a KVM worker with the rpm format"
            );
        }
        Ok(())
    }

    pub(super) fn resolve(&self, provider: &Provider) -> Result<Resolved> {
        let vm = provider.vm_type();
        let mut resolved = Resolved::default();
        if let Some(package) = &self.package {
            let (profile, digest): (PackageProfile, _) =
                load_profile("workloads.package.profile", &package.profile)?;
            resolved.package_digest = Some(digest);
            let images = profile.validate(vm, &package.formats)?;
            match vm {
                VmType::Kube => {
                    resolved.kubernetes = images
                        .into_iter()
                        .next()
                        .and_then(|(_, image)| provider.kubernetes(image));
                }
                VmType::Podman => resolved.podman_images = images,
                VmType::Kvm => {}
            }
        }
        if let Some(yocto) = &self.yocto {
            let (profile, digest) = load_profile("workloads.yocto.profile", &yocto.profile)?;
            let settings = yocto::Settings::from_profile(
                profile,
                yocto.workspace_dir.clone(),
                yocto.cache_dir.clone(),
            )?;
            settings.validate(vm)?;
            resolved.yocto = Some((settings, digest));
        }
        Ok(resolved)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PackageProfile {
    version: u8,
    #[serde(default, deserialize_with = "optional_section")]
    rpm: Option<Entry>,
    #[serde(default, deserialize_with = "optional_section")]
    deb: Option<Entry>,
    #[serde(default, deserialize_with = "optional_section")]
    arch: Option<Entry>,
    #[serde(default, deserialize_with = "optional_section")]
    apk: Option<Entry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    #[serde(default, deserialize_with = "optional_section")]
    boot: Option<Boot>,
    #[serde(default, deserialize_with = "optional_section")]
    image: Option<String>,
    #[serde(default)]
    podman_certified: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Boot {
    Project,
}

impl PackageProfile {
    fn validate(self, vm: VmType, enabled: &[Format]) -> Result<Vec<(PackageFormat, String)>> {
        ensure!(self.version == 1, "unsupported package profile version");
        let entries = [
            (Format::Rpm, self.rpm),
            (Format::Deb, self.deb),
            (Format::Arch, self.arch),
            (Format::Apk, self.apk),
        ];
        let mut images = Vec::<(PackageFormat, String)>::new();
        for (format, entry) in entries {
            ensure!(
                enabled.contains(&format) == entry.is_some(),
                "package profile entries must match workloads.package.formats (format: {format:?})"
            );
            let Some(entry) = entry else { continue };
            ensure!(
                !entry.podman_certified || vm == VmType::Podman,
                "podman_certified is only meaningful on Podman Package entries"
            );
            if vm == VmType::Kvm {
                ensure!(
                    entry.boot.is_some() && entry.image.is_none(),
                    "KVM package profiles require boot: project and no image (format: {format:?})"
                );
                continue;
            }
            let image = entry.image.filter(|image| entry.boot.is_none() && pinned_image(image))
                .with_context(|| format!("container package profiles require a SHA-256 pinned image and no boot (format: {format:?})"))?;
            if vm == VmType::Podman && !entry.podman_certified {
                continue;
            }
            if vm == VmType::Kube {
                ensure!(
                    images.first().is_none_or(|(_, first)| *first == image),
                    "Kubernetes package formats must use the same image"
                );
                if !images.is_empty() {
                    continue;
                }
            }
            images.push((format.into(), image));
        }
        Ok(images)
    }
}

pub(crate) fn pinned_image(value: &str) -> bool {
    value.split_once('@').is_some_and(|(name, digest)| {
        !name.is_empty()
            && name.bytes().all(|byte| byte.is_ascii_graphic())
            && ubs_scratch::protocol::valid_digest(digest)
    })
}

fn load_profile<T: DeserializeOwned>(field: &str, path: &Path) -> Result<(T, [u8; 32])> {
    absolute_path(field, path)?;
    // ConfigMap atomic-writer symlinks are allowed. Inspect and read the same descriptor,
    // never follow procfs magic links, and do not block on a replacement FIFO.
    let file = File::from(
        openat2(
            CWD,
            path,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
            ResolveFlags::NO_MAGICLINKS,
        )
        .with_context(|| format!("opening {field} at {}", path.display()))?,
    );
    let metadata = file
        .metadata()
        .with_context(|| format!("checking {field}"))?;
    ensure!(
        metadata.is_file()
            && (metadata.uid() == 0 || metadata.uid() == rustix::process::geteuid().as_raw())
            && metadata.mode() & 0o222 == 0,
        "{field} must be a read-only regular file owned by root or the worker"
    );
    ensure!(
        metadata.len() <= MAX_PROFILE_BYTES as u64,
        "{field} exceeds the profile size limit"
    );
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take((MAX_PROFILE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .with_context(|| format!("reading {field}"))?;
    ensure!(
        bytes.len() <= MAX_PROFILE_BYTES,
        "{field} exceeds the profile size limit"
    );
    let text = std::str::from_utf8(&bytes).with_context(|| format!("{field} must be UTF-8"))?;
    let options = serde_saphyr::options! {
        strict_booleans: true,
        reject_unsupported_tags: true,
    };
    let profile = serde_saphyr::from_str_with_options(text, options).map_err(|error| {
        if let Some(at) = error.location() {
            anyhow::anyhow!(
                "invalid {field} YAML at line {}, column {}",
                at.line(),
                at.column()
            )
        } else {
            anyhow::anyhow!("invalid {field} YAML")
        }
    })?;
    Ok((profile, Sha256::digest(bytes).into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_profile_matches_selected_formats_and_provider() -> Result<()> {
        let boot = "version: 1\nrpm: {boot: project}\ndeb: {boot: project}";
        let both = [Format::Rpm, Format::Deb];
        let profile = |yaml: &str| serde_saphyr::from_str::<PackageProfile>(yaml);
        assert!(profile(boot)?.validate(VmType::Kvm, &both)?.is_empty());
        assert!(
            profile(boot)?
                .validate(VmType::Kvm, &[Format::Rpm])
                .is_err()
        );
        assert!(profile(boot)?.validate(VmType::Kube, &both).is_err());

        let image = format!("registry.example/worker@sha256:{}", "a".repeat(64));
        let other = format!("registry.example/worker@sha256:{}", "b".repeat(64));
        let container =
            |deb: &str| format!("version: 1\nrpm: {{image: {image}}}\ndeb: {{image: {deb}}}");
        assert_eq!(
            profile(&container(&image))?.validate(VmType::Kube, &both)?,
            vec![(PackageFormat::Rpm, image.clone())]
        );
        assert!(
            profile(&container(&other))?
                .validate(VmType::Kube, &both)
                .is_err()
        );
        let podman = container(&other).replace('}', ", podman_certified: true}");
        assert_eq!(
            profile(&podman)?.validate(VmType::Podman, &both)?,
            vec![
                (PackageFormat::Rpm, image.clone()),
                (PackageFormat::Deb, other.clone())
            ]
        );
        assert_eq!(
            profile(&podman.replacen(", podman_certified: true", "", 1))?
                .validate(VmType::Podman, &both)?,
            vec![(PackageFormat::Deb, other)]
        );
        assert!(
            profile(&container("registry.example/worker:latest"))?
                .validate(VmType::Podman, &both)
                .is_err()
        );
        assert!(
            profile(&container(&image))?
                .validate(VmType::Kvm, &both)
                .is_err()
        );
        assert!(
            profile("version: 2\nrpm: {boot: project}")?
                .validate(VmType::Kvm, &[Format::Rpm])
                .is_err()
        );
        assert!(profile("version: 1\nrpm: {boot: project, workspace_dir: /workspace}").is_err());
        assert!(profile("version: 1\nrpm: {boot: project}\nrpm: {boot: project}").is_err());
        Ok(())
    }
}
