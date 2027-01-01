// SPDX-License-Identifier: Apache-2.0

use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom};

use sha2::{Digest as _, Sha256};

use super::stream::{Codec, decode};
use super::tar::{self, Format, Kind, Route};
use super::{Budget, Identity, Reason, Result, View, io};
use crate::core::alpine::parse_pkginfo;

const MAX_CONTROL_FILE: u64 = 128 * 1024;
const MAX_SIGNATURE: u64 = 8 * 1024;

pub(super) fn parse(file: &mut File, size: u64, budget: &mut Budget<'_>) -> Result<View> {
    file.rewind().map_err(io)?;
    let mut magic = [0; 3];
    file.read_exact(&mut magic).map_err(io)?;
    if &magic == b"ADB" {
        return Err(Reason::Unsupported);
    }
    let (first, next) = segment(file, 0, size, budget, true)?;
    let (signature, metadata, pkginfo, data_start) = match first {
        Segment::Signature(signature) => match segment(file, next, size, budget, false)? {
            (Segment::Control(metadata, pkginfo), data_start) => {
                (Some(signature), metadata, pkginfo, data_start)
            }
            (Segment::Signature(_), _) => return Err(Reason::Malformed),
        },
        Segment::Control(metadata, pkginfo) => (None, metadata, pkginfo, next),
    };
    let text = std::str::from_utf8(&pkginfo).map_err(|_| Reason::InvalidIdentity)?;
    let info = parse_pkginfo(text).map_err(|_| Reason::InvalidIdentity)?;
    let (digests, end) = decode(
        file,
        data_start,
        size,
        Codec::Gzip,
        budget,
        |reader, budget| {
            tar::walk(reader, budget, Format::ApkData, |entry, _| {
                if control_name(entry.name)
                    || entry.name.starts_with(b".SIGN.") && !entry.name.contains(&b'/')
                {
                    return Err(Reason::Malformed);
                }
                Ok(Route::Tree)
            })
        },
    )?;
    if end != size {
        return Err(Reason::TrailingData);
    }
    if digest_range(file, data_start, end)? != info.datahash {
        return Err(Reason::BindingMismatch);
    }
    // Offset 4 is the first member's MTIME. For unsigned packages this is
    // control; for signed packages it is the signature *wrapper*. In either
    // case the compressed data member is bound by .PKGINFO's datahash, and
    // in signed APKs the signature also binds the compressed control member.
    Ok(View {
        identity: Identity {
            name: info.pkgname.as_bytes().to_vec(),
            version: info.pkgver.as_bytes().to_vec(),
            arch: info.arch.as_bytes().to_vec(),
            source: false,
        },
        metadata,
        tree: digests.tree,
        signature,
        gzip_mtimes: vec![4],
    })
}

enum Segment {
    Signature([u8; 32]),
    Control([u8; 32], Vec<u8>),
}

fn segment(
    file: &mut File,
    offset: u64,
    size: u64,
    budget: &mut Budget<'_>,
    allow_signature: bool,
) -> Result<(Segment, u64)> {
    let mut signature = false;
    let mut entries = 0;
    let mut pkginfo = None;
    let (digests, end) = decode(file, offset, size, Codec::Gzip, budget, |reader, budget| {
        tar::walk(reader, budget, Format::ApkSegment, |entry, body| {
            entries += 1;
            if entry.name.starts_with(b".SIGN.") {
                if !allow_signature || entries != 1 || entry.kind != Kind::File || entry.size == 0 {
                    return Err(Reason::Malformed);
                }
                if !signature_name(entry.name) {
                    return Err(Reason::Unsupported);
                }
                if entry.size > MAX_SIGNATURE {
                    return Err(Reason::LimitBytes);
                }
                signature = true;
            } else {
                if signature || entry.kind != Kind::File || !control_name(entry.name) {
                    return Err(Reason::Malformed);
                }
                if entry.size > MAX_CONTROL_FILE {
                    return Err(Reason::LimitBytes);
                }
                if entry.name == b".PKGINFO" {
                    pkginfo = Some(entry.declaration(body, MAX_CONTROL_FILE)?);
                }
            }
            Ok(Route::Metadata)
        })
    })?;
    if signature {
        Ok((Segment::Signature(digests.metadata), end))
    } else {
        Ok((
            Segment::Control(digests.metadata, pkginfo.ok_or(Reason::InvalidIdentity)?),
            end,
        ))
    }
}

fn signature_name(name: &[u8]) -> bool {
    !name.contains(&b'/')
        && [
            b".SIGN.RSA.".as_slice(),
            b".SIGN.RSA256.",
            b".SIGN.RSA512.",
            b".SIGN.DSA.",
        ]
        .into_iter()
        .any(|prefix| name.strip_prefix(prefix).is_some_and(|key| !key.is_empty()))
}

fn control_name(name: &[u8]) -> bool {
    matches!(
        name,
        b".PKGINFO"
            | b".pre-install"
            | b".post-install"
            | b".pre-upgrade"
            | b".post-upgrade"
            | b".pre-deinstall"
            | b".post-deinstall"
            | b".trigger"
    )
}

fn digest_range(file: &mut File, start: u64, end: u64) -> Result<[u8; 32]> {
    file.seek(SeekFrom::Start(start)).map_err(io)?;
    let mut hash = Sha256::new();
    let mut remaining = end - start;
    let mut buffer = [0; 32 * 1024];
    while remaining != 0 {
        let count = remaining.min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..count]).map_err(io)?;
        hash.update(&buffer[..count]);
        remaining -= count as u64;
    }
    Ok(hash.finalize().into())
}
