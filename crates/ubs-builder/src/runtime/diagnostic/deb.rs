// SPDX-License-Identifier: Apache-2.0

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Read, Seek as _, SeekFrom};

use md5::Md5;
use sha2::{Digest as _, Sha256};

use super::stream::{Codec, decode};
use super::tar::{self, Format, Kind, Route};
use super::{Budget, Identity, Reason, Result, View, framed, io, path};
use crate::runtime::debian::debian_identity;

const HEADER: u64 = 60;
const MAX_CONTROL_FILE: u64 = 1024 * 1024;
const MAX_OPTIONAL: usize = 32;

pub(super) fn parse(file: &mut File, size: u64, budget: &mut Budget<'_>) -> Result<View> {
    file.rewind().map_err(io)?;
    let mut magic = [0; 8];
    file.read_exact(&mut magic).map_err(io)?;
    if &magic != b"!<arch>\n" {
        return Err(Reason::Malformed);
    }
    let mut offset = 8;
    let mut names = BTreeSet::new();
    let mut stage = Stage::Marker;
    let mut identity = None;
    let mut tree = None;
    let mut metadata = Sha256::new();
    let mut signatures = None;
    let mut gzip_mtimes = Vec::new();
    let mut optional = 0;
    let mut sums = BTreeMap::new();
    while offset < size {
        budget.entry()?;
        file.seek(SeekFrom::Start(offset)).map_err(io)?;
        let mut header = [0; HEADER as usize];
        file.read_exact(&mut header).map_err(io)?;
        let (name, len) = member(&header)?;
        let start = offset.checked_add(HEADER).ok_or(Reason::Truncated)?;
        let end = start.checked_add(len).ok_or(Reason::Truncated)?;
        offset = end
            .checked_add(len % 2)
            .filter(|&end| end <= size)
            .ok_or(Reason::Truncated)?;
        if !names.insert(name.to_vec()) {
            return Err(Reason::DuplicateKey);
        }
        if stage == Stage::Marker {
            if name != b"debian-binary" || len != 4 {
                return Err(Reason::Malformed);
            }
            let mut marker = [0; 4];
            file.read_exact(&mut marker).map_err(io)?;
            if &marker != b"2.0\n" {
                return Err(Reason::Unsupported);
            }
            stage = Stage::Control;
        } else if name.starts_with(b"_") {
            optional += 1;
            if optional > MAX_OPTIONAL {
                return Err(Reason::LimitEntries);
            }
            // Optional members can bind raw ar members. Their opaque data are
            // compared, but no gzip field is projected in their presence.
            budget.bytes(len)?;
            let mut hash = Sha256::new();
            framed(&mut hash, &header);
            hash_body(file, &mut hash, len)?;
            let digest = hash.finalize();
            if name.starts_with(b"_gpg") {
                if len == 0 {
                    return Err(Reason::Malformed);
                }
                signatures.get_or_insert_with(Sha256::new).update(digest);
            } else {
                metadata.update(digest);
            }
        } else {
            let stem = match stage {
                Stage::Control => b"control.tar".as_slice(),
                Stage::Data => b"data.tar".as_slice(),
                Stage::Done => return Err(Reason::Unsupported),
                Stage::Marker => return Err(Reason::Malformed),
            };
            let (codec, gzip) = match name.strip_prefix(stem) {
                Some(b"") => (Codec::Raw, false),
                Some(b".gz") => (Codec::Gzip, true),
                Some(b".xz") => (Codec::Xz, false),
                Some(b".zst") => (Codec::Zstd, false),
                Some(b".bz2") if stage == Stage::Data => (Codec::Bzip2, false),
                Some(b".lzma") if stage == Stage::Data => (Codec::Lzma, false),
                _ => return Err(Reason::Unsupported),
            };
            if gzip {
                gzip_mtimes.push(start + 4);
            }
            if stage == Stage::Control {
                let (digests, consumed) =
                    decode(file, start, end, codec, budget, |reader, budget| {
                        tar::walk(reader, budget, Format::Standard, |entry, body| {
                            if entry.kind == Kind::Directory && entry.name == b"." {
                                return Ok(Route::Metadata);
                            }
                            if entry.kind != Kind::File || entry.name.contains(&b'/') {
                                return Err(Reason::Unsupported);
                            }
                            match entry.name {
                                b"control" => {
                                    identity =
                                        Some(control(&entry.declaration(body, MAX_CONTROL_FILE)?)?)
                                }
                                b"md5sums" if entry.size != 0 => {
                                    sums = parse_sums(&entry.declaration(body, MAX_CONTROL_FILE)?)?;
                                }
                                _ => {}
                            }
                            Ok(Route::Metadata)
                        })
                    })?;
                if consumed != end {
                    return Err(Reason::TrailingData);
                }
                metadata.update(digests.metadata);
                stage = Stage::Data;
            } else {
                let (digest, consumed) =
                    decode(file, start, end, codec, budget, |reader, budget| {
                        data(reader, budget, &mut sums)
                    })?;
                if consumed != end {
                    return Err(Reason::TrailingData);
                }
                tree = Some(digest);
                stage = Stage::Done;
            }
        }
        if len % 2 != 0 {
            file.seek(SeekFrom::Start(end)).map_err(io)?;
            let mut padding = [0];
            file.read_exact(&mut padding).map_err(io)?;
            if &padding != b"\n" {
                return Err(Reason::Malformed);
            }
        }
    }
    if stage != Stage::Done {
        return Err(Reason::Truncated);
    }
    if optional != 0 {
        gzip_mtimes.clear();
    }
    Ok(View {
        identity: identity.ok_or(Reason::InvalidIdentity)?,
        metadata: metadata.finalize().into(),
        tree: tree.ok_or(Reason::Truncated)?,
        signature: signatures.map(|hash| hash.finalize().into()),
        gzip_mtimes,
    })
}

pub(super) fn parse_source(
    file: &mut File,
    size: u64,
    budget: &mut Budget<'_>,
    name: &[u8],
) -> Result<[u8; 32]> {
    let codec = [
        (b".tar".as_slice(), Codec::Raw),
        (b".tar.gz", Codec::Gzip),
        (b".tar.xz", Codec::Xz),
        (b".tar.zst", Codec::Zstd),
        (b".tar.bz2", Codec::Bzip2),
        (b".tar.lzma", Codec::Lzma),
    ]
    .into_iter()
    .find_map(|(suffix, codec)| name.ends_with(suffix).then_some(codec))
    .ok_or(Reason::Unsupported)?;
    let (digests, end) = decode(file, 0, size, codec, budget, |reader, budget| {
        tar::walk(reader, budget, Format::Standard, |_, _| Ok(Route::Tree))
    })?;
    if end != size {
        return Err(Reason::TrailingData);
    }
    Ok(digests.tree)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Marker,
    Control,
    Data,
    Done,
}

fn member(header: &[u8; HEADER as usize]) -> Result<(&[u8], u64)> {
    if &header[58..] != b"`\n" {
        return Err(Reason::Malformed);
    }
    let name = trim_spaces(&header[..16]);
    let name = name.strip_suffix(b"/").unwrap_or(name);
    if name.is_empty()
        || !name
            .iter()
            .all(|&b| b.is_ascii_graphic() && !matches!(b, b'/' | b'\\'))
    {
        return Err(Reason::Malformed);
    }
    for digits in [&header[16..28], &header[28..34], &header[34..40]] {
        integer(digits, 10)?;
    }
    integer(&header[40..48], 8)?;
    Ok((name, integer(&header[48..58], 10)?))
}

fn integer(bytes: &[u8], radix: u64) -> Result<u64> {
    let bytes = trim_spaces(bytes);
    if bytes.is_empty() {
        return Err(Reason::Malformed);
    }
    bytes.iter().try_fold(0_u64, |v, &b| {
        let digit = u64::from(b.wrapping_sub(b'0'));
        if digit >= radix {
            return Err(Reason::Malformed);
        }
        Ok(v * radix + digit)
    })
}

fn trim_spaces(bytes: &[u8]) -> &[u8] {
    let len = bytes.iter().rposition(|&b| b != b' ').map_or(0, |i| i + 1);
    &bytes[..len]
}

fn control(bytes: &[u8]) -> Result<Identity> {
    let text = std::str::from_utf8(bytes).map_err(|_| Reason::InvalidIdentity)?;
    let mut fields = BTreeSet::new();
    for line in text.lines() {
        if line.bytes().any(|b| b.is_ascii_control() && b != b'\t') {
            return Err(Reason::Malformed);
        }
        if line.is_empty() || line.starts_with([' ', '\t']) {
            continue;
        }
        let Some((name, _)) = line.split_once(':') else {
            return Err(Reason::Malformed);
        };
        if !name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(Reason::Malformed);
        }
        if !fields.insert(name.to_ascii_lowercase()) {
            return Err(Reason::DuplicateKey);
        }
    }
    let (name, version, arch) = debian_identity(text).map_err(|_| Reason::InvalidIdentity)?;
    Ok(Identity {
        name: name.into_bytes(),
        version: version.into_bytes(),
        arch: arch.into_bytes(),
        source: false,
    })
}

fn parse_sums(bytes: &[u8]) -> Result<BTreeMap<Vec<u8>, [u8; 16]>> {
    let mut sums = BTreeMap::new();
    let bytes = bytes.strip_suffix(b"\n").ok_or(Reason::Malformed)?;
    for line in bytes.split(|&b| b == b'\n') {
        let (encoded, rest) = line.split_at_checked(32).ok_or(Reason::Malformed)?;
        let name = rest
            .strip_prefix(b"  ")
            .or_else(|| rest.strip_prefix(b" *"))
            .ok_or(Reason::Malformed)?;
        if name.ends_with(b"/") {
            return Err(Reason::Malformed);
        }
        let mut digest = [0; 16];
        hex::decode_to_slice(encoded, &mut digest).map_err(|_| Reason::Malformed)?;
        if sums.insert(path(name)?.to_vec(), digest).is_some() {
            return Err(Reason::DuplicateKey);
        }
    }
    Ok(sums)
}

fn data(
    reader: &mut dyn Read,
    budget: &mut Budget<'_>,
    sums: &mut BTreeMap<Vec<u8>, [u8; 16]>,
) -> Result<[u8; 32]> {
    if sums.is_empty() {
        return Ok(tar::walk(reader, budget, Format::Standard, |_, _| Ok(Route::Tree))?.tree);
    }
    let mut hashes = BTreeMap::new();
    let mut links = Vec::new();
    let mut buf = [0; 16 * 1024];
    let tree = tar::walk(reader, budget, Format::Standard, |entry, body| {
        let expected = sums.remove(entry.name);
        match (entry.kind, expected, entry.target) {
            (Kind::File, expected, _) => {
                let mut hash = Md5::new();
                let mut left = entry.size;
                while left != 0 {
                    let count = left.min(buf.len() as u64) as usize;
                    body.read_exact(&mut buf[..count]).map_err(io)?;
                    hash.update(&buf[..count]);
                    left -= count as u64;
                }
                let hash: [u8; 16] = hash.finalize().into();
                if expected.is_some_and(|expected| expected != hash) {
                    return Err(Reason::BindingMismatch);
                }
                hashes.insert(entry.name.to_vec(), hash);
            }
            (Kind::Hardlink, Some(expected), Some(target)) => {
                links.push((target.to_vec(), expected))
            }
            (_, Some(_), _) => return Err(Reason::BindingMismatch),
            _ => {}
        }
        Ok(Route::Tree)
    })?
    .tree;
    if !sums.is_empty()
        || links
            .iter()
            .any(|(target, expected)| hashes.get(target) != Some(expected))
    {
        return Err(Reason::BindingMismatch);
    }
    Ok(tree)
}

fn hash_body(reader: &mut dyn Read, hash: &mut Sha256, mut len: u64) -> Result<()> {
    let mut buf = [0; 16 * 1024];
    while len != 0 {
        let n = len.min(buf.len() as u64) as usize;
        reader.read_exact(&mut buf[..n]).map_err(io)?;
        hash.update(&buf[..n]);
        len -= n as u64;
    }
    Ok(())
}
