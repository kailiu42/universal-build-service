// SPDX-License-Identifier: Apache-2.0

use std::fs::File;

use anyhow::{Context as _, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::{initrd::validate_initrd, overlay::Archive};
use crate::core::TrustedProfile;

/// Largest allowed append, including alignment before the newc archive.
pub const BOOT_MATERIAL_MAX_BYTES: u64 = 32 * 1024 * 1024;
pub(super) const EMBEDDED_AGENT_MAX_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MaterialIdentity {
    pub(super) agent_sha256: [u8; 32],
    pub(super) overlay_sha256: [u8; 32],
    pub(super) profile_sha256: [u8; 32],
    pub(super) overlay_bytes: u64,
}

#[derive(Debug, thiserror::Error)]
#[error("invalid embedded guest agent")]
pub(super) struct MaterialHostError(#[source] pub(super) anyhow::Error);

pub(super) use super::overlay::OutputError as MaterialOutputError;

#[derive(Serialize)]
struct Profile<'a> {
    id: &'a str,
    bootstrap_id: &'a str,
    bootstrap_sha256: String,
    architecture: &'a str,
}

#[derive(Serialize)]
struct EarlyTools {
    modprobe: &'static str,
    mkfs_ext4: Option<&'static str>,
}

pub(super) fn append(
    initrd: &File,
    profile: &TrustedProfile,
    embedded_agent: &[u8],
    fresh_root: bool,
    grant: u64,
) -> Result<MaterialIdentity> {
    validate_initrd(initrd)?;
    let arch = &profile.architecture;
    ensure!(
        arch == std::env::consts::ARCH,
        "boot profile ISA is not native"
    );
    static_agent(embedded_agent).map_err(MaterialHostError)?;
    // The boot package supplies these paths and their dependencies. PID 1
    // invokes modprobe only for drivers that did not register as built-ins.
    let early = serde_json::to_vec(&EarlyTools {
        modprobe: "/sbin/modprobe",
        mkfs_ext4: fresh_root.then_some("/sbin/mkfs.ext4"),
    })?;
    let profile = serde_json::to_vec(&Profile {
        id: &profile.id,
        bootstrap_id: &profile.bootstrap_id,
        bootstrap_sha256: hex::encode(profile.bootstrap_sha256),
        architecture: arch,
    })?;
    let mut archive = Archive::default();
    archive.file("ubs/runner", embedded_agent, true)?;
    archive.file("ubs/profile", &profile, false)?;
    archive.file("ubs/early-tools", &early, false)?;
    let (overlay_sha256, overlay_bytes) = archive.append(initrd, grant)?;
    Ok(MaterialIdentity {
        agent_sha256: Sha256::digest(embedded_agent).into(),
        overlay_sha256,
        profile_sha256: Sha256::digest(&profile).into(),
        overlay_bytes,
    })
}

fn static_agent(bytes: &[u8]) -> Result<()> {
    let machine = match std::env::consts::ARCH {
        "x86_64" => 62,
        "aarch64" => 183,
        _ => bail!("unsupported guest agent architecture"),
    };
    ensure!(
        bytes.len() as u64 <= EMBEDDED_AGENT_MAX_BYTES,
        "guest agent exceeds its size limit"
    );
    let header = span(bytes, 0, 64)?;
    let word = |i| u16::from_le_bytes([header[i], header[i + 1]]);
    let count = word(56);
    ensure!(
        &header[..7] == b"\x7fELF\x02\x01\x01"
            && matches!(word(16), 2 | 3)
            && word(18) == machine
            && u32_at(header, 20)? == 1
            && word(52) == 64
            && word(54) == 56
            && (1..=1024).contains(&count),
        "expected native ELF program"
    );
    let entry = u64_at(header, 24)?;
    let phdr = span(bytes, u64_at(header, 32)?, u64::from(count) * 56)?;
    let mut entry_executable = false;
    let mut dynamic = None;
    for program in phdr.as_chunks::<56>().0 {
        let offset = u64_at(program, 8)?;
        let size = u64_at(program, 32)?;
        match u32_at(program, 0)? {
            1 => {
                span(bytes, offset, size)?;
                let addr = u64_at(program, 16)?;
                ensure!(size <= u64_at(program, 40)?, "invalid ELF load segment");
                entry_executable |= u32_at(program, 4)? & 1 != 0
                    && entry.checked_sub(addr).is_some_and(|delta| delta < size);
            }
            2 => ensure!(
                dynamic.replace(span(bytes, offset, size)?).is_none(),
                "multiple ELF dynamic sections"
            ),
            3 => bail!("guest agent must be statically linked"),
            _ => (),
        }
    }
    ensure!(entry_executable, "ELF has no executable entry point");
    if let Some(dynamic) = dynamic {
        ensure!(
            dynamic.len().is_multiple_of(16),
            "invalid ELF dynamic section length"
        );
        // Static PIE may still have a dynamic section for self-relocation.
        for info in dynamic.as_chunks::<16>().0 {
            match u64_at(info, 0)? {
                0 => return Ok(()),
                1 | 15 | 29 | 0x6fff_fefb | 0x6fff_fefc | 0x7fff_fffd | 0x7fff_ffff => {
                    bail!("guest agent must be statically linked");
                }
                _ => (),
            }
        }
        bail!("unterminated ELF dynamic section");
    }
    Ok(())
}

fn span(bytes: &[u8], offset: u64, len: u64) -> Result<&[u8]> {
    let start = usize::try_from(offset)?;
    let end = start
        .checked_add(usize::try_from(len)?)
        .context("ELF range overflow")?;
    bytes.get(start..end).context("ELF range out of bounds")
}

fn u32_at(bytes: &[u8], offset: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(
        span(bytes, offset as u64, 4)?.try_into()?,
    ))
}

fn u64_at(bytes: &[u8], offset: usize) -> Result<u64> {
    Ok(u64::from_le_bytes(
        span(bytes, offset as u64, 8)?.try_into()?,
    ))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::FileExt as _;

    use ubs_proto::builder::v1::RecipeFormat;

    use super::*;

    fn static_fixture() -> [u8; 128] {
        let mut elf = [0_u8; 128];
        elf[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        elf[16] = 2;
        elf[18] = if cfg!(target_arch = "aarch64") {
            183
        } else {
            62
        };
        elf[20] = 1;
        elf[24] = 120;
        elf[32] = 64;
        elf[52] = 64;
        elf[54] = 56;
        elf[56] = 1;
        elf[64] = 1;
        elf[68] = 5;
        elf[96] = 128;
        elf[104] = 128;
        elf[120] = 0xcc;
        elf
    }

    fn overlay_member<'a>(mut archive: &'a [u8], name: &[u8]) -> Result<(usize, &'a [u8])> {
        while !archive.is_empty() {
            ensure!(archive.starts_with(b"070701"), "invalid newc fixture");
            let parse = |start, end| -> Result<usize> {
                Ok(usize::from_str_radix(
                    std::str::from_utf8(&archive[start..end])?,
                    16,
                )?)
            };
            let len = parse(54, 62)?;
            let name_end = 110 + parse(94, 102)?;
            let body = name_end.next_multiple_of(4);
            if &archive[110..name_end - 1] == name {
                return Ok((parse(14, 22)?, &archive[body..body + len]));
            }
            archive = &archive[(body + len).next_multiple_of(4)..];
        }
        bail!("missing overlay member {}", String::from_utf8_lossy(name))
    }

    #[test]
    fn embedded_runner_is_the_executable_overlay_member_for_each_native_format() -> Result<()> {
        let agent = static_fixture();
        let agent_sha256: [u8; 32] = Sha256::digest(agent.as_slice()).into();
        for format in [
            RecipeFormat::Rpm,
            RecipeFormat::Debian,
            RecipeFormat::Arch,
            RecipeFormat::Alpine,
        ] {
            if !cfg!(target_arch = "x86_64") && format != RecipeFormat::Rpm {
                continue;
            }
            let profile = super::super::trusted_profile_for(format).context("native profile")?;
            for fresh_root in [false, true] {
                let initrd = tempfile::tempfile()?;
                let (_, archive_len) = Archive::default().append(&initrd, 4096)?;
                initrd.write_all_at(&[0], archive_len)?;
                let raw_len = archive_len + 1;
                let overlay_offset = raw_len.next_multiple_of(4);
                let mut raw = vec![0; raw_len as usize];
                initrd.read_exact_at(&mut raw, 0)?;

                let material = append(&initrd, &profile, &agent, fresh_root, 4096)?;
                let mut overlay = vec![0; material.overlay_bytes as usize];
                initrd.read_exact_at(&mut overlay, overlay_offset)?;
                assert_eq!(
                    initrd.metadata()?.len(),
                    overlay_offset + material.overlay_bytes
                );
                let mut prefix = vec![0xff; overlay_offset as usize];
                initrd.read_exact_at(&mut prefix, 0)?;
                assert_eq!(&prefix[..raw.len()], &raw);
                assert_eq!(&prefix[raw.len()..], &[0; 3]);
                assert_eq!(
                    overlay_member(&overlay, b"ubs/runner")?,
                    (0o100755, &agent[..])
                );
                assert_eq!(material.agent_sha256, agent_sha256);
                assert_eq!(
                    material.overlay_sha256,
                    <[u8; 32]>::from(Sha256::digest(&overlay))
                );
                let (_, profile_bytes) = overlay_member(&overlay, b"ubs/profile")?;
                let embedded_profile: serde_json::Value = serde_json::from_slice(profile_bytes)?;
                assert_eq!(embedded_profile["id"].as_str(), Some(profile.id.as_str()));
                assert_eq!(
                    material.profile_sha256,
                    <[u8; 32]>::from(Sha256::digest(profile_bytes))
                );
                let (_, tools_bytes) = overlay_member(&overlay, b"ubs/early-tools")?;
                let tools: serde_json::Value = serde_json::from_slice(tools_bytes)?;
                assert_eq!(tools["modprobe"].as_str(), Some("/sbin/modprobe"));
                assert_eq!(
                    tools["mkfs_ext4"].as_str(),
                    fresh_root.then_some("/sbin/mkfs.ext4")
                );
            }
        }
        Ok(())
    }

    #[test]
    fn invalid_embedded_runner_fails_as_host_error_before_writing() -> Result<()> {
        let initrd = tempfile::tempfile()?;
        let (_, len) = Archive::default().append(&initrd, 4096)?;
        let mut elf = static_fixture();
        elf[18] ^= 1;
        let profile = super::super::trusted_profile();
        assert!(
            append(&initrd, &profile, &elf, true, 4096)
                .is_err_and(|error| error.is::<MaterialHostError>())
        );
        assert_eq!(initrd.metadata()?.len(), len);
        Ok(())
    }

    #[test]
    fn static_agent_rejects_needed_libraries_without_an_interpreter() -> Result<()> {
        let mut elf = [0u8; 256];
        elf[..128].copy_from_slice(&static_fixture());
        elf[16] = 3;
        elf[24] = 240;
        elf[56] = 2;
        elf[97] = 1;
        elf[96] = 0;
        elf[105] = 1;
        elf[104] = 0;
        elf[120] = 2;
        elf[128] = 176;
        elf[152] = 64;
        static_agent(&elf)?;
        elf[176] = 1;
        assert!(static_agent(&elf).is_err_and(|e| e.to_string().contains("statically linked")));
        Ok(())
    }
}
