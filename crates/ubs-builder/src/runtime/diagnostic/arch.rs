// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{Read as _, Seek as _};

use super::stream::{Codec, decode};
use super::tar::{self, Format, Kind, Route};
use super::{Budget, Identity, Reason, Result, View, io};
use crate::core::arch::{package_name, parse_pkginfo, version_parts};

const MAX_DECLARATION: u64 = 1024 * 1024;

pub(super) fn archive_name(name: &[u8]) -> bool {
    let stem = [b".gz".as_slice(), b".xz", b".zst", b".bz2"]
        .into_iter()
        .find_map(|suffix| name.strip_suffix(suffix))
        .unwrap_or(name);
    [b".pkg.tar".as_slice(), b".src.tar"]
        .into_iter()
        .any(|suffix| {
            stem.strip_suffix(suffix)
                .is_some_and(|base| !base.is_empty())
        })
}

pub(super) fn parse(file: &mut File, size: u64, budget: &mut Budget<'_>) -> Result<View> {
    file.rewind().map_err(io)?;
    let mut magic = [0; 6];
    file.read_exact(&mut magic).map_err(io)?;
    let (codec, gzip) = if magic.starts_with(&[0x1f, 0x8b]) {
        (Codec::Gzip, true)
    } else if magic == *b"\xfd7zXZ\0" {
        (Codec::Xz, false)
    } else if magic.starts_with(b"\x28\xb5\x2f\xfd") {
        (Codec::Zstd, false)
    } else if magic.starts_with(b"BZh") {
        (Codec::Bzip2, false)
    } else {
        (Codec::Raw, false)
    };
    let mut binary = None;
    let mut source = None;
    let mut archive = SourceArchive::default();
    let (digests, consumed) = decode(file, 0, size, codec, budget, |reader, budget| {
        tar::walk(reader, budget, Format::Standard, |entry, body| {
            let mut parts = entry.name.splitn(3, |&b| b == b'/');
            let root = parts.next().ok_or(Reason::Malformed)?;
            let leaf = parts.next();
            let direct = parts.next().is_none();
            archive.observe(root, leaf, direct, entry.kind, entry.size);
            if direct && leaf == Some(b".SRCINFO") {
                if source.is_some() {
                    return Err(Reason::DuplicateKey);
                }
                source = Some(source_identity(
                    &entry.declaration(body, MAX_DECLARATION)?,
                    root,
                )?);
                return Ok(Route::Metadata);
            }
            if leaf.is_some() {
                return Ok(Route::Tree);
            }
            match root {
                b".PKGINFO" => {
                    let contents = entry.declaration(body, MAX_DECLARATION)?;
                    let text =
                        std::str::from_utf8(&contents).map_err(|_| Reason::InvalidIdentity)?;
                    let info = parse_pkginfo(text).map_err(|_| Reason::InvalidIdentity)?;
                    binary = Some(Identity {
                        name: info.name.into_bytes(),
                        version: info.version.into_bytes(),
                        arch: info.arch.into_bytes(),
                        source: false,
                    });
                    Ok(Route::Metadata)
                }
                b".BUILDINFO" | b".MTREE" | b".INSTALL" | b".CHANGELOG"
                    if entry.kind == Kind::File =>
                {
                    Ok(Route::Metadata)
                }
                b".BUILDINFO" | b".MTREE" | b".INSTALL" | b".CHANGELOG" | b".SRCINFO" => {
                    Err(Reason::Malformed)
                }
                _ => Ok(Route::Tree),
            }
        })
    })?;
    if consumed != size {
        return Err(Reason::TrailingData);
    }
    let identity = match (binary, source) {
        (Some(identity), None) => identity,
        (None, Some(identity)) if archive.valid(&identity.name) => identity,
        _ => return Err(Reason::InvalidIdentity),
    };
    Ok(View {
        identity,
        metadata: digests.metadata,
        tree: digests.tree,
        signature: None,
        gzip_mtimes: if gzip { vec![4] } else { Vec::new() },
    })
}

#[derive(Default)]
struct SourceArchive {
    root: Vec<u8>,
    incompatible: bool,
    pkgbuild: bool,
}

impl SourceArchive {
    fn observe(&mut self, root: &[u8], leaf: Option<&[u8]>, direct: bool, kind: Kind, size: u64) {
        if self.incompatible || root == b"." {
            return;
        }
        if self.root.is_empty() {
            self.root.extend_from_slice(root);
        }
        if self.root != root || !matches!(kind, Kind::Directory | Kind::File) {
            self.incompatible = true;
        } else if direct {
            match leaf {
                None if kind != Kind::Directory => self.incompatible = true,
                Some(b"PKGBUILD") if kind == Kind::File && size != 0 => self.pkgbuild = true,
                Some(b".PKGINFO") => self.incompatible = true,
                _ => {}
            }
        }
    }

    fn valid(&self, base: &[u8]) -> bool {
        !self.incompatible && self.pkgbuild && self.root == base
    }
}

fn source_identity(contents: &[u8], root: &[u8]) -> Result<Identity> {
    let text = std::str::from_utf8(contents).map_err(|_| Reason::InvalidIdentity)?;
    let (mut base, mut epoch, mut version, mut release) = (None, None, None, None);
    let mut packages = BTreeSet::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = line.split_once('=').ok_or(Reason::InvalidIdentity)?;
        let (key, value) = (key.trim(), value.trim());
        if key.is_empty()
            || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || value.bytes().any(|b| b.is_ascii_control())
            || (key != "pkgbase" && base.is_none())
        {
            return Err(Reason::InvalidIdentity);
        }
        let slot = match key {
            "pkgbase" if package_name(value) && value.as_bytes() == root => &mut base,
            "epoch" if packages.is_empty() => &mut epoch,
            "pkgver" if packages.is_empty() => &mut version,
            "pkgrel" if packages.is_empty() => &mut release,
            "pkgname" if package_name(value) => {
                if !packages.insert(value) {
                    return Err(Reason::DuplicateKey);
                }
                continue;
            }
            "pkgbase" | "pkgname" | "epoch" | "pkgver" | "pkgrel" => {
                return Err(Reason::InvalidIdentity);
            }
            _ => continue,
        };
        if slot.replace(value).is_some() {
            return Err(Reason::DuplicateKey);
        }
    }
    if packages.is_empty() {
        return Err(Reason::InvalidIdentity);
    }
    let base = base.ok_or(Reason::InvalidIdentity)?;
    let version = version.ok_or(Reason::InvalidIdentity)?;
    let release = release.ok_or(Reason::InvalidIdentity)?;
    let epoch = epoch.unwrap_or("0");
    if epoch.is_empty() || !epoch.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Reason::InvalidIdentity);
    }
    let version = if epoch.bytes().all(|b| b == b'0') {
        format!("{version}-{release}")
    } else {
        format!("{epoch}:{version}-{release}")
    };
    if version_parts(&version).is_none() {
        return Err(Reason::InvalidIdentity);
    }
    Ok(Identity {
        name: base.as_bytes().to_vec(),
        version: version.into_bytes(),
        arch: b"src".to_vec(),
        source: true,
    })
}
