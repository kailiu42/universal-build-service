use anyhow::{Context, Result, ensure};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use ubs_model::types::PackageFormat;

use super::{VmType, optional_section, provider::Provider};
use crate::{kube::Kubernetes, yocto};

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Workloads {
    #[serde(default, deserialize_with = "optional_section")]
    pub(super) package: Option<PackageSettings>,
    #[serde(default, deserialize_with = "optional_section")]
    pub(super) yocto: Option<yocto::Settings>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct PackageSettings {
    #[schemars(length(min = 1))]
    formats: Vec<Format>,
    #[serde(default, deserialize_with = "optional_section")]
    #[schemars(with = "PackageImages")]
    images: Option<PackageImages>,
    #[serde(default)]
    pesign: bool,
}

#[derive(Debug, Deserialize, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
struct PackageImages {
    #[serde(default, deserialize_with = "optional_section")]
    #[schemars(with = "String")]
    rpm: Option<String>,
    #[serde(default, deserialize_with = "optional_section")]
    #[schemars(with = "String")]
    deb: Option<String>,
    #[serde(default, deserialize_with = "optional_section")]
    #[schemars(with = "String")]
    arch: Option<String>,
    #[serde(default, deserialize_with = "optional_section")]
    #[schemars(with = "String")]
    apk: Option<String>,
}

impl PackageImages {
    fn get(&self, format: Format) -> Option<&str> {
        match format {
            Format::Rpm => self.rpm.as_deref(),
            Format::Deb => self.deb.as_deref(),
            Format::Arch => self.arch.as_deref(),
            Format::Apk => self.apk.as_deref(),
        }
    }
}

impl PackageSettings {
    pub(crate) fn pesign(&self) -> bool {
        self.pesign
    }

    pub(super) fn admits(&self, format: PackageFormat) -> bool {
        self.formats.contains(&Format::from(format))
    }

    pub(super) fn image(&self, format: PackageFormat) -> Option<&str> {
        self.images.as_ref()?.get(format.into())
    }

    fn validate(&self, vm: VmType) -> Result<()> {
        ensure!(
            !self.formats.is_empty()
                && self
                    .formats
                    .iter()
                    .enumerate()
                    .all(|(i, format)| !self.formats[..i].contains(format)),
            "workloads.package.formats must be nonempty and contain no duplicates"
        );
        ensure!(
            !self.pesign() || vm == VmType::Kvm && self.admits(PackageFormat::Rpm),
            "workloads.package.pesign requires a KVM worker with the rpm format"
        );
        if vm == VmType::Kvm {
            ensure!(
                self.images.is_none(),
                "workloads.package.images must be omitted for KVM"
            );
            return Ok(());
        }
        let images = self
            .images
            .as_ref()
            .context("workloads.package.images is required for container Package workers")?;
        let mut shared = None;
        for format in Format::ALL {
            let image = images.get(format);
            ensure!(
                self.formats.contains(&format) == image.is_some(),
                "workloads.package.images must match workloads.package.formats (format: {format:?})"
            );
            let Some(image) = image else { continue };
            if vm == VmType::Kube {
                ensure!(
                    pinned_image(image),
                    "Kubernetes package images must be pinned by SHA-256 digest (format: {format:?})"
                );
                ensure!(
                    shared.is_none_or(|first| first == image),
                    "Kubernetes package formats must use the same image"
                );
                shared = Some(image);
            } else {
                ensure!(
                    image_reference(image),
                    "invalid Podman package image reference (format: {format:?})"
                );
            }
        }
        Ok(())
    }

    fn digest(&self) -> Result<[u8; 32]> {
        // Formats form a set; use enum order, not YAML sequence order, for lease identity.
        let formats = Format::ALL.map(|format| self.formats.contains(&format));
        workload_digest("package", &(formats, &self.images, self.pesign))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Format {
    Rpm,
    Deb,
    Arch,
    Apk,
}

impl Format {
    const ALL: [Self; 4] = [Self::Rpm, Self::Deb, Self::Arch, Self::Apk];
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

#[derive(Debug, Default)]
pub(super) struct Resolved {
    pub(super) kubernetes: Option<Kubernetes>,
    pub(super) package_digest: Option<[u8; 32]>,
    pub(super) yocto_digest: Option<[u8; 32]>,
}

impl Workloads {
    pub(super) fn validate(&self, vm: VmType) -> Result<()> {
        ensure!(
            self.package.is_some() != self.yocto.is_some(),
            "workloads requires exactly one of package or yocto"
        );
        if let Some(package) = &self.package {
            package.validate(vm)?;
        }
        if let Some(yocto) = &self.yocto {
            yocto.validate(vm)?;
        }
        Ok(())
    }

    pub(super) fn resolve(&self, provider: &Provider) -> Result<Resolved> {
        let mut resolved = Resolved::default();
        if let Some(package) = &self.package {
            resolved.package_digest = Some(package.digest()?);
            if provider.vm_type() == VmType::Kube {
                let image = package
                    .formats
                    .first()
                    .and_then(|&format| package.images.as_ref()?.get(format))
                    .context("missing Kubernetes package image")?;
                resolved.kubernetes = provider.kubernetes(image.to_owned());
            }
        }
        if let Some(yocto) = &self.yocto {
            resolved.yocto_digest = Some(workload_digest("yocto", yocto)?);
        }
        Ok(resolved)
    }
}

fn workload_digest(kind: &str, value: &impl Serialize) -> Result<[u8; 32]> {
    let mut digest = Sha256::new();
    digest.update(b"ubs-worker-inline-workload-v1\0");
    digest.update(kind);
    digest.update(b"\0");
    digest.update(serde_json::to_vec(value).context("serializing inline worker workload")?);
    Ok(digest.finalize().into())
}

pub(crate) fn pinned_image(value: &str) -> bool {
    value.split_once('@').is_some_and(|(name, digest)| {
        image_name(name) && ubs_scratch::protocol::valid_digest(digest)
    })
}

pub(crate) fn image_reference(value: &str) -> bool {
    if value.contains('@') {
        return pinned_image(value);
    }
    image_name(value)
}

fn image_name(value: &str) -> bool {
    !value.starts_with('-')
        && value
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
        && value.bytes().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-' | b'/' | b':' | b'[' | b']')
        })
        && value.rsplit('/').next().is_some_and(|last| {
            last.split_once(':').is_none_or(|(name, tag)| {
                !name.is_empty()
                    && tag.len() <= 128
                    && tag
                        .as_bytes()
                        .first()
                        .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_')
                    && tag
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_images_match_formats_and_provider() -> Result<()> {
        let package = |yaml: &str| serde_saphyr::from_str::<PackageSettings>(yaml);
        let kvm = package("formats: [rpm, deb]")?;
        kvm.validate(VmType::Kvm)?;
        assert!(kvm.validate(VmType::Podman).is_err());
        assert!(
            package("formats: [rpm]\nimages: {}")?
                .validate(VmType::Kvm)
                .is_err()
        );
        assert!(package("formats: [rpm]\nimages: null").is_err());
        assert!(package("formats: [rpm]\nimages: {rpm: null}").is_err());
        assert!(package("formats: [rpm]\nimages: {foo: worker:one}").is_err());
        assert!(package("formats: [rpm]\nimages: {rpm: worker:one, rpm: worker:two}").is_err());
        for images in [
            "{}",
            "{deb: worker:one}",
            "{rpm: worker:one, deb: worker:two}",
        ] {
            let settings = package(&format!("formats: [rpm]\nimages: {images}"))?;
            assert!(settings.validate(VmType::Podman).is_err(), "{images}");
        }

        let pinned = format!("registry.example/worker@sha256:{}", "a".repeat(64));
        let tag = "registry.example:5000/worker:stable";
        let settings = |rpm: &str, deb: &str| {
            package(&format!(
                "formats: [rpm, deb]\nimages: {{rpm: {rpm}, deb: {deb}}}"
            ))
        };
        let podman = settings(&pinned, tag)?;
        podman.validate(VmType::Podman)?;
        assert_eq!(podman.image(PackageFormat::Deb), Some(tag));
        assert!(podman.validate(VmType::Kube).is_err());
        settings(&pinned, &pinned)?.validate(VmType::Kube)?;
        let other = format!("registry.example/worker@sha256:{}", "b".repeat(64));
        assert!(settings(&pinned, &other)?.validate(VmType::Kube).is_err());
        for invalid in [
            "",
            "--privileged",
            "name:",
            "a b",
            "a//b",
            "a@sha256:bad",
            "https://registry.example/worker",
        ] {
            assert!(!image_reference(invalid), "{invalid}");
        }
        Ok(())
    }
}
