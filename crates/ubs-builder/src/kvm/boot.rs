// SPDX-License-Identifier: Apache-2.0

use std::{env::consts::ARCH, fs::File, os::unix::fs::FileExt as _, path::Path, time::Instant};

use anyhow::{Context as _, Result, anyhow};
use sha2::{Digest as _, Sha256};
use ubs_proto::builder::{
    PROTOCOL_MINOR,
    v1::{IsolationClass, RecipeFormat},
};

use super::{
    bundle::{Machine, TRANSPORT, seal},
    extract::{self, FrozenObject, ProjectPair, SelectionError},
};
use crate::{
    core::{TrustedProfile, ValidatedSpec},
    driver::Cancellation,
};

/// The trusted RPM bootstrap contract, independent of the project boot inputs.
#[must_use]
pub fn trusted_profile() -> TrustedProfile {
    profile("native-kvm-rpm-v1", "native-kvm-rpm-bootstrap-v1")
}

/// Returns the native KVM profile when this host supports the recipe format.
#[must_use]
pub fn trusted_profile_for(format: RecipeFormat) -> Option<TrustedProfile> {
    Machine::for_architecture(ARCH)?;
    match format {
        RecipeFormat::Rpm => Some(trusted_profile()),
        RecipeFormat::Debian if ARCH == "x86_64" => {
            Some(profile("native-kvm-deb-v1", "native-kvm-deb-bootstrap-v1"))
        }
        RecipeFormat::Arch if ARCH == "x86_64" => Some(profile(
            "native-kvm-arch-v1",
            "native-kvm-arch-bootstrap-v1",
        )),
        RecipeFormat::Alpine if ARCH == "x86_64" => {
            Some(profile("native-kvm-apk-v1", "native-kvm-apk-bootstrap-v1"))
        }
        _ => None,
    }
}

fn profile(id: &str, bootstrap: &str) -> TrustedProfile {
    TrustedProfile {
        id: id.into(),
        bootstrap_id: bootstrap.into(),
        bootstrap_sha256: Sha256::digest(bootstrap).into(),
        isolation: IsolationClass::Kvm,
        architecture: ARCH.into(),
    }
}

/// Provenance of the kernel and raw initrd chosen for one native VM.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BootSource {
    /// Pair extracted from the same frozen binary package.
    Project {
        /// Repository recorded in the validated build spec.
        repository: String,
        /// Digest of the exact package object selected by the job.
        object_sha256: [u8; 32],
        /// Native binary package format.
        format: RecipeFormat,
    },
}

/// Content and provenance of the actual KVM inputs, not guest attestation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BootIdentity {
    /// Provenance of the project kernel pair.
    pub source: BootSource,
    /// Native architecture.
    pub architecture: &'static str,
    /// QEMU platform used for this architecture.
    pub machine: &'static str,
    /// Authenticated guest transport.
    pub transport: &'static str,
    /// SHA-256 of the exact kernel handed to QEMU.
    pub kernel_sha256: [u8; 32],
    /// SHA-256 of the raw project initrd before appending the overlay.
    pub initrd_sha256: [u8; 32],
    /// SHA-256 of the exact initrd handed to QEMU after appending the overlay.
    pub final_initrd_sha256: [u8; 32],
    /// SHA-256 of the generated overlay.
    pub overlay_sha256: [u8; 32],
    /// SHA-256 of the execution and bootstrap profile.
    pub profile_sha256: [u8; 32],
    /// SHA-256 of the embedded static runner.
    pub agent_sha256: [u8; 32],
    /// Guest wire protocol minor version of the embedded runner.
    pub protocol_minor: u32,
    /// Optional digest of project cmdline metadata; never forwarded to QEMU.
    pub cmdline_sha256: Option<[u8; 32]>,
    /// Optional project console hint; never forwarded to QEMU.
    pub console_hint: Option<String>,
}

/// Verified, immutable boot inputs for exactly one project selection.
#[derive(Debug)]
pub struct BootPlan {
    machine: Machine,
    profile: TrustedProfile,
    kernel: File,
    initrd: File,
    identity: BootIdentity,
    temporary_peak_bytes: u64,
    object: FrozenObject,
}

impl BootPlan {
    /// Select the sole eligible project kernel and append the embedded static
    /// runner to the matching initrd using the restricted extractor.
    ///
    /// # Errors
    /// Distinguishes invalid project input, storage integrity, host errors and cancellation.
    /// `grant_bytes` covers the kernel, initrd and append-only overlay; `group` must be an
    /// existing trusted job cgroup when supplied.
    pub fn select(
        spec: &ValidatedSpec,
        objects: &File,
        grant_bytes: u64,
        cancel: &Cancellation,
        group: Option<&Path>,
        embedded_agent: &[u8],
        fresh_root: bool,
    ) -> Result<Self, SelectionError> {
        let machine = Machine::for_architecture(ARCH)
            .context("unsupported native KVM architecture")
            .map_err(SelectionError::Host)?;
        let format = spec.spec().format();
        let profile = trusted_profile_for(format)
            .context("unsupported native KVM package format for this architecture")
            .map_err(SelectionError::Project)?;
        let selection = extract::Selection::new(spec, objects, grant_bytes, cancel, group)?;
        let ProjectPair {
            kernel,
            initrd,
            object,
            repository,
            cmdline_sha256,
            console,
        } = selection
            .kernel()
            .map_err(|error| selection.with_target(error))?;
        let kernel_bytes = kernel.metadata().map_err(host_io)?.len();
        let initrd_bytes = initrd.metadata().map_err(host_io)?.len();
        let mut kernel_hash = Sha256::new();
        hash_range(&mut kernel_hash, &kernel, 0..kernel_bytes, cancel)?;
        let mut initrd_hash = Sha256::new();
        hash_range(&mut initrd_hash, &initrd, 0..initrd_bytes, cancel)?;
        let kernel_sha256 = kernel_hash.finalize().into();
        let initrd_sha256 = initrd_hash.clone().finalize().into();
        let used = kernel_bytes + initrd_bytes;
        let remaining = grant_bytes.checked_sub(used).ok_or_else(|| {
            SelectionError::Project(anyhow!("kernel and initrd exceed the boot grant"))
        })?;
        let material = selection
            .material(&initrd, remaining, embedded_agent, fresh_root)
            .map_err(|error| selection.with_target(error))?;
        let actual = initrd.metadata().map_err(host_io)?.len();
        let appended = actual
            .checked_sub(initrd_bytes)
            .context("project initrd shrank")
            .map_err(SelectionError::Host)?;
        if appended > remaining || appended != material.overlay_bytes + (4 - initrd_bytes % 4) % 4 {
            return Err(SelectionError::Host(anyhow!(
                "inconsistent project initrd overlay length"
            )));
        }
        seal(&initrd)
            .context("seal composed project initrd")
            .map_err(SelectionError::Host)?;
        hash_range(&mut initrd_hash, &initrd, initrd_bytes..actual, cancel)?;
        let final_initrd_sha256 = initrd_hash.finalize().into();
        let identity = BootIdentity {
            source: BootSource::Project {
                repository,
                object_sha256: object.digest,
                format,
            },
            architecture: ARCH,
            machine: machine.model,
            transport: TRANSPORT,
            kernel_sha256,
            initrd_sha256,
            final_initrd_sha256,
            overlay_sha256: material.overlay_sha256,
            profile_sha256: material.profile_sha256,
            agent_sha256: material.agent_sha256,
            protocol_minor: PROTOCOL_MINOR,
            cmdline_sha256,
            console_hint: console,
        };
        Ok(Self {
            machine,
            profile,
            kernel,
            initrd,
            temporary_peak_bytes: used + appended,
            object,
            identity,
        })
    }

    /// Returns the trusted execution and bootstrap profile for this attempt.
    #[must_use]
    pub fn profile(&self) -> &TrustedProfile {
        &self.profile
    }

    /// Returns the digest of the exact frozen package supplying the kernel and initrd.
    #[must_use]
    pub fn object_sha256(&self) -> [u8; 32] {
        self.object.digest
    }

    /// Returns the extra per-attempt peak of the boot files, including alignment.
    #[must_use]
    pub fn temporary_peak_bytes(&self) -> u64 {
        self.temporary_peak_bytes
    }

    /// Returns the selected kernel source.
    #[must_use]
    pub fn source(&self) -> &BootSource {
        &self.identity.source
    }

    /// Returns the provenance and digests of the actual boot inputs.
    #[must_use]
    pub fn identity(&self) -> &BootIdentity {
        &self.identity
    }

    pub(super) fn kernel(&self) -> &File {
        &self.kernel
    }

    pub(super) fn initrd(&self) -> &File {
        &self.initrd
    }

    pub(super) fn machine(&self) -> &Machine {
        &self.machine
    }

    pub(super) fn matches_spec(&self, spec: &ValidatedSpec) -> Result<(), SelectionError> {
        let BootSource::Project {
            format, repository, ..
        } = self.source();
        if *format != spec.spec().format() || extract::boot_object(spec, repository)? != self.object
        {
            return Err(SelectionError::Project(anyhow!(
                "sealed boot inputs do not match the frozen VMinstall kernel object"
            )));
        }
        Ok(())
    }

    pub(super) fn verify_object(
        &self,
        objects: &File,
        cancel: &Cancellation,
        deadline: Instant,
    ) -> Result<(), SelectionError> {
        // The boot memfds are sealed; recheck their original backing package.
        self.object.verify(objects, cancel, deadline)
    }
}

fn host_io(error: std::io::Error) -> SelectionError {
    SelectionError::Host(error.into())
}

fn hash_range(
    hash: &mut Sha256,
    file: &File,
    range: std::ops::Range<u64>,
    cancel: &Cancellation,
) -> Result<(), SelectionError> {
    let mut offset = range.start;
    let mut buffer = [0; 32 * 1024];
    while offset < range.end {
        if cancel.reason().is_some() {
            return Err(SelectionError::Canceled);
        }
        let count = (range.end - offset).min(buffer.len() as u64) as usize;
        let chunk = &mut buffer[..count];
        file.read_exact_at(chunk, offset).map_err(host_io)?;
        hash.update(chunk);
        offset += count as u64;
    }
    Ok(())
}
