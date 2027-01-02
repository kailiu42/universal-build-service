// SPDX-License-Identifier: Apache-2.0

use std::collections::{BTreeMap, BTreeSet};
use std::io::{ErrorKind, Read};

use md5::Md5;
use sha1::Sha1;
use sha2::{Digest as _, Sha256};

use super::{Budget, Reason, Result, framed, io, path};

const BLOCK: usize = 512;
const MAX_PATH: usize = 4095;
const MAX_PATH_BYTES: usize = 16 * 1024 * 1024;
const MAX_PAX: u64 = 64 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Format {
    Standard,
    ApkSegment,
    ApkData,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    File,
    Directory,
    Hardlink,
    Symlink,
    Special,
}

#[derive(Clone, Copy)]
pub(super) struct Entry<'a> {
    pub(super) name: &'a [u8],
    pub(super) kind: Kind,
    pub(super) size: u64,
    pub(super) target: Option<&'a [u8]>,
}

impl Entry<'_> {
    pub(super) fn declaration(&self, body: &mut dyn Read, limit: u64) -> Result<Vec<u8>> {
        if self.kind != Kind::File || self.size == 0 {
            return Err(Reason::InvalidIdentity);
        }
        bounded_body(body, self.size, limit)
    }
}

#[derive(Clone, Copy)]
pub(super) enum Route {
    Tree,
    Metadata,
}

pub(super) struct Digests {
    pub(super) metadata: [u8; 32],
    pub(super) tree: [u8; 32],
}

pub(super) struct MemberEvidence {
    pub(super) mode: u64,
    pub(super) uid: u64,
    pub(super) gid: u64,
    pub(super) mtime: i128,
    pub(super) sha256: [u8; 32],
    pub(super) md5: Option<[u8; 16]>,
}

type Observer<'a> = dyn FnMut(Entry<'_>, MemberEvidence) -> Result<()> + 'a;

/// Hash raw headers, extension records and bodies in wire order within each
/// route. End markers and padding are validated; the outer raw hash covers them.
pub(super) fn walk(
    reader: &mut dyn Read,
    budget: &mut Budget<'_>,
    format: Format,
    visit: impl FnMut(Entry<'_>, &mut dyn Read) -> Result<Route>,
) -> Result<Digests> {
    walk_members(reader, budget, format, visit, None)
}

pub(super) fn walk_members(
    reader: &mut dyn Read,
    budget: &mut Budget<'_>,
    format: Format,
    mut visit: impl FnMut(Entry<'_>, &mut dyn Read) -> Result<Route>,
    mut observe: Option<&mut Observer<'_>>,
) -> Result<Digests> {
    let mut metadata = Sha256::new();
    let mut tree = Sha256::new();
    let mut extensions = Extensions::default();
    let mut record = Sha256::new();
    let mut names = BTreeMap::<Vec<u8>, Kind>::new();
    let mut hardlinks = Vec::<Vec<u8>>::new();
    let mut path_bytes = 0;
    let mut block = [0; BLOCK];
    let mut joined = [0; 256];
    let mut buf = [0; 16 * 1024];
    loop {
        if !read_block(reader, &mut block)? {
            if format != Format::ApkSegment || extensions.present() {
                return Err(Reason::Truncated);
            }
            break;
        }
        if zero(&block) {
            if extensions.present() {
                return Err(Reason::Malformed);
            }
            end(reader, &mut block, &mut buf)?;
            break;
        }
        budget.entry()?;
        let header = Header::parse(&block, format)?;
        if matches!(header.flag, b'x' | b'L' | b'K') {
            let extension_name = header.name(&mut joined);
            match header.flag {
                b'x' if extension_name
                    .iter()
                    .any(|b| b.is_ascii_control() || *b == b'\\') =>
                {
                    return Err(Reason::Malformed);
                }
                b'L' | b'K' if !matches!(extension_name, b"././@LongLink" | b"@LongLink") => {
                    return Err(Reason::Unsupported);
                }
                _ => {}
            }
            record.update(block);
            let limit = if header.flag == b'x' {
                MAX_PAX
            } else {
                MAX_PATH as u64 + 1
            };
            let body = bounded_body(reader, header.size, limit)?;
            framed(&mut record, &body);
            padding(reader, header.size)?;
            match header.flag {
                b'x' => extensions.pax(&body, format)?,
                _ if format != Format::Standard => return Err(Reason::Unsupported),
                flag => extensions.gnu(flag, body)?,
            }
            continue;
        }
        let raw_name = header.name(&mut joined);
        let effective = extensions.name.as_deref().unwrap_or(raw_name);
        let kind = match header.flag {
            0 | b'0' | b'7' => Kind::File,
            b'1' => Kind::Hardlink,
            b'2' => Kind::Symlink,
            b'5' => Kind::Directory,
            b'3' | b'4' | b'6' if format == Format::Standard => Kind::Special,
            _ => return Err(Reason::Unsupported),
        };
        let name = member_path(effective, kind)?;
        if effective != raw_name {
            member_path(raw_name, kind)?;
        }
        if format == Format::ApkSegment && name != effective {
            return Err(Reason::Unsupported);
        }
        let size = extensions.size.unwrap_or(header.size);
        if kind != Kind::File && (size != 0 || header.size != 0) {
            return Err(Reason::Malformed);
        }
        let link = extensions.link.as_deref().unwrap_or(header.link);
        let target = match kind {
            Kind::Hardlink => {
                let target = member_path(link, Kind::File)?;
                charge_path(&mut path_bytes, target.len())?;
                hardlinks.push(target.to_vec());
                Some(target)
            }
            Kind::Symlink => {
                validate_link(link)?;
                Some(link)
            }
            _ if !link.is_empty() || !header.link.is_empty() || extensions.link.is_some() => {
                return Err(Reason::Malformed);
            }
            _ => None,
        };
        if names.contains_key(name) {
            return Err(Reason::DuplicateKey);
        }
        charge_path(&mut path_bytes, name.len())?;
        names.insert(name.to_vec(), kind);
        let mut body = Body {
            reader: (&mut *reader).take(size),
            sha256: Sha256::new(),
            md5: (observe.is_some() && kind == Kind::File && name != b".MTREE").then(Md5::new),
            expected: extensions.checksum.take(),
        };
        if kind == Kind::Symlink {
            // abuild hashes the wire linkname, not a PAX linkpath override.
            body.hash_extra(header.link);
        } else if kind != Kind::File && body.expected.is_some() {
            return Err(Reason::Malformed);
        }
        let entry = Entry {
            name,
            kind,
            size,
            target,
        };
        let route = visit(entry, &mut body)?;
        while body.reader.limit() != 0 {
            if read_some(&mut body, &mut buf)? == 0 {
                return Err(Reason::Truncated);
            }
        }
        record.update(block);
        let (sha256, md5) = body.finish()?;
        if let Some(observe) = &mut observe {
            observe(
                entry,
                MemberEvidence {
                    mode: number(&block[100..108], false, false)?,
                    uid: match extensions.uid {
                        Some(uid) => uid,
                        None => number(&block[108..116], false, false)?,
                    },
                    gid: match extensions.gid {
                        Some(gid) => gid,
                        None => number(&block[116..124], false, false)?,
                    },
                    mtime: match extensions.mtime.transpose()? {
                        Some(time) => time,
                        None => header_time(&block[136..148])?,
                    },
                    sha256,
                    md5,
                },
            )?;
        }
        record.update(sha256);
        let digest = record.finalize_reset();
        match route {
            Route::Metadata => metadata.update(digest),
            Route::Tree => tree.update(digest),
        }
        padding(reader, size)?;
        extensions = Extensions::default();
    }
    for name in names.keys() {
        for slash in name
            .iter()
            .enumerate()
            .filter_map(|(i, &b)| (b == b'/').then_some(i))
        {
            if names
                .get(&name[..slash])
                .is_some_and(|kind| *kind != Kind::Directory)
            {
                return Err(Reason::Malformed);
            }
        }
    }
    if hardlinks
        .iter()
        .any(|target| names.get(target) != Some(&Kind::File))
    {
        return Err(Reason::Malformed);
    }
    Ok(Digests {
        metadata: metadata.finalize().into(),
        tree: tree.finalize().into(),
    })
}

fn member_path(name: &[u8], kind: Kind) -> Result<&[u8]> {
    if name.len() > MAX_PATH {
        return Err(Reason::LimitPath);
    }
    if kind == Kind::Directory && matches!(name, b"." | b"./") {
        return Ok(b".");
    }
    if kind != Kind::Directory && name.ends_with(b"/") {
        return Err(Reason::Malformed);
    }
    path(name)
}

fn charge_path(total: &mut usize, len: usize) -> Result<()> {
    *total += len;
    if *total > MAX_PATH_BYTES {
        return Err(Reason::LimitPath);
    }
    Ok(())
}

fn validate_link(link: &[u8]) -> Result<()> {
    if link.len() > MAX_PATH {
        return Err(Reason::LimitPath);
    }
    // Links are never followed. Absolute and parent-relative symlinks are
    // ordinary package metadata, unlike absolute or parent-relative names.
    if link.is_empty() || link.iter().any(|b| b.is_ascii_control() || *b == b'\\') {
        return Err(Reason::Malformed);
    }
    Ok(())
}

struct Header<'a> {
    name: &'a [u8],
    prefix: &'a [u8],
    link: &'a [u8],
    size: u64,
    flag: u8,
}

impl<'a> Header<'a> {
    fn parse(block: &'a [u8; BLOCK], format: Format) -> Result<Self> {
        let sum = block[..148]
            .iter()
            .chain(&block[156..])
            .map(|&b| u64::from(b))
            .sum::<u64>()
            + 8 * 32;
        if octal(&block[148..156])? != sum {
            return Err(Reason::Malformed);
        }
        let flag = block[156];
        let apk = format != Format::Standard;
        let size = number(&block[124..136], apk, false)?;
        // abuild-tar creates an otherwise zero-filled local PAX header when
        // adding its per-entry checksum to a tar without PAX metadata.
        if format == Format::ApkData
            && flag == b'x'
            && zero(&block[..124])
            && zero(&block[136..148])
            && zero(&block[157..])
        {
            return Ok(Self {
                name: b"",
                prefix: b"",
                link: b"",
                size,
                flag,
            });
        }
        for field in [&block[100..108], &block[108..116], &block[116..124]] {
            number(field, apk, false)?;
        }
        number(&block[136..148], apk, true)?;
        let prefix = match &block[257..265] {
            b"ustar\x0000" => {
                if !zero(&block[500..]) {
                    return Err(Reason::Unsupported);
                }
                field(&block[345..500])?
            }
            b"ustar  \0" if !apk => {
                number(&block[345..357], false, true)?;
                number(&block[357..369], false, true)?;
                if !zero(&block[369..]) {
                    return Err(Reason::Unsupported);
                }
                b"".as_slice()
            }
            _ if !apk && zero(&block[257..]) => b"".as_slice(),
            _ => return Err(Reason::Unsupported),
        };
        for bytes in [&block[265..297], &block[297..329]] {
            field(bytes)?;
        }
        for bytes in [&block[329..337], &block[337..345]] {
            number(bytes, apk, false)?;
        }
        if apk
            && (size > u64::from(u32::MAX)
                || !matches!(flag, b'0' | b'1' | b'2' | b'5' | b'7' | b'x'))
        {
            return Err(Reason::Unsupported);
        }
        let name = field(&block[..100])?;
        if name.is_empty() {
            return Err(Reason::Malformed);
        }
        let link = field(&block[157..257])?;
        if matches!(flag, b'x' | b'L' | b'K') && !link.is_empty() {
            return Err(Reason::Malformed);
        }
        Ok(Self {
            name,
            prefix,
            link,
            size,
            flag,
        })
    }

    fn name<'b>(&self, joined: &'b mut [u8; 256]) -> &'b [u8]
    where
        'a: 'b,
    {
        if self.prefix.is_empty() {
            return self.name;
        }
        let n = self.prefix.len();
        joined[..n].copy_from_slice(self.prefix);
        joined[n] = b'/';
        joined[n + 1..n + 1 + self.name.len()].copy_from_slice(self.name);
        &joined[..n + 1 + self.name.len()]
    }
}

fn field(bytes: &[u8]) -> Result<&[u8]> {
    let i = bytes
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(bytes.len());
    if !zero(&bytes[i..]) {
        return Err(Reason::Malformed);
    }
    Ok(&bytes[..i])
}

fn number(bytes: &[u8], apk: bool, signed: bool) -> Result<u64> {
    if bytes[0] & 0x80 == 0 {
        if apk && bytes[0] == b' ' && bytes.iter().any(u8::is_ascii_digit) {
            return Err(Reason::Malformed);
        }
        return octal(bytes);
    }
    if apk {
        return Err(Reason::Unsupported);
    }
    if bytes[0] == 0xff && signed && bytes[..bytes.len() - 8].iter().all(|&b| b == 0xff) {
        return Ok(0); // Negative mtime is preserved in the raw header digest.
    }
    if bytes[0] != 0x80 {
        return Err(Reason::Unsupported);
    }
    bytes[1..].iter().try_fold(0_u64, |n, &b| {
        n.checked_mul(256)
            .and_then(|v| v.checked_add(u64::from(b)))
            .ok_or(Reason::Unsupported)
    })
}

fn octal(mut bytes: &[u8]) -> Result<u64> {
    while let Some(rest) = bytes.strip_prefix(b" ") {
        bytes = rest;
    }
    let digits = bytes
        .iter()
        .take_while(|&&b| (b'0'..=b'7').contains(&b))
        .count();
    if !bytes[digits..].iter().all(|&b| matches!(b, 0 | b' ')) {
        return Err(Reason::Malformed);
    }
    Ok(bytes[..digits]
        .iter()
        .fold(0_u64, |n, &b| n * 8 + u64::from(b - b'0')))
}

fn decimal(bytes: &[u8]) -> Result<u64> {
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return Err(Reason::Malformed);
    }
    bytes.iter().try_fold(0_u64, |n, &b| {
        n.checked_mul(10)
            .and_then(|v| v.checked_add(u64::from(b - b'0')))
            .ok_or(Reason::Malformed)
    })
}

const NANOS_PER_SECOND: i128 = 1_000_000_000;

fn header_time(bytes: &[u8]) -> Result<i128> {
    let seconds = if bytes[0] == 0xff && bytes[..4] == [0xff; 4] {
        let tail = bytes[4..].try_into().map_err(|_| Reason::Malformed)?;
        let seconds = i64::from_be_bytes(tail);
        if seconds >= 0 {
            return Err(Reason::Malformed);
        }
        i128::from(seconds)
    } else {
        i128::from(number(bytes, false, true)?)
    };
    Ok(seconds * NANOS_PER_SECOND)
}

fn timestamp(value: &[u8]) -> Result<i128> {
    let negative = value.starts_with(b"-");
    let value = value.strip_prefix(b"-").unwrap_or(value);
    let dot = value
        .iter()
        .position(|&byte| byte == b'.')
        .unwrap_or(value.len());
    let seconds = i128::from(decimal(&value[..dot])?);
    let nanos = if dot == value.len() {
        0
    } else {
        let fraction = &value[dot + 1..];
        if fraction.len() > 9 {
            return Err(Reason::Unsupported);
        }
        i128::from(decimal(fraction)?) * 10_i128.pow(9 - fraction.len() as u32)
    };
    let time = seconds * NANOS_PER_SECOND + nanos;
    // Negative fractional PAX times are not written consistently across
    // producers. Do not treat either interpretation as proven MTREE evidence.
    if negative && nanos != 0 {
        return Err(Reason::Unsupported);
    }
    Ok(if negative { -time } else { time })
}

#[derive(Default)]
struct Extensions {
    name: Option<Vec<u8>>,
    link: Option<Vec<u8>>,
    size: Option<u64>,
    uid: Option<u64>,
    gid: Option<u64>,
    mtime: Option<Result<i128>>,
    local: bool,
    checksum: Option<Checksum>,
}

impl Extensions {
    fn present(&self) -> bool {
        self.local || self.name.is_some() || self.link.is_some()
    }

    fn gnu(&mut self, flag: u8, mut value: Vec<u8>) -> Result<()> {
        if value.pop() != Some(0) || value.is_empty() || value.contains(&0) {
            return Err(Reason::Malformed);
        }
        let slot = if flag == b'L' {
            &mut self.name
        } else {
            &mut self.link
        };
        set(slot, value)
    }

    fn pax(&mut self, mut body: &[u8], format: Format) -> Result<()> {
        if self.local {
            return Err(Reason::DuplicateKey);
        }
        if body.is_empty() {
            return Err(Reason::Unsupported);
        }
        self.local = true;
        let mut keys = BTreeSet::new();
        while !body.is_empty() {
            let space = body
                .iter()
                .position(|&b| b == b' ')
                .ok_or(Reason::Malformed)?;
            let len = usize::try_from(decimal(&body[..space])?).map_err(|_| Reason::Malformed)?;
            if len <= space + 2 || len > body.len() || body[0] == b'0' {
                return Err(Reason::Malformed);
            }
            let record = body[space + 1..len]
                .strip_suffix(b"\n")
                .ok_or(Reason::Malformed)?;
            body = &body[len..];
            let eq = record
                .iter()
                .position(|&b| b == b'=')
                .ok_or(Reason::Malformed)?;
            let (key, value) = (&record[..eq], &record[eq + 1..]);
            if key.is_empty() || !key.iter().all(u8::is_ascii_graphic) || value.is_empty() {
                return Err(Reason::Malformed);
            }
            if !keys.insert(key) {
                return Err(Reason::DuplicateKey);
            }
            match key {
                // The APK signature and control segments use wire names.
                b"path" | b"linkpath" if format != Format::ApkSegment => {
                    if value.len() > MAX_PATH {
                        return Err(Reason::LimitPath);
                    }
                    let slot = if key == b"path" {
                        &mut self.name
                    } else {
                        &mut self.link
                    };
                    set(slot, value.to_vec())?;
                }
                b"size" if format == Format::Standard => self.size = Some(decimal(value)?),
                b"uid" => self.uid = Some(decimal(value)?),
                b"gid" => self.gid = Some(decimal(value)?),
                b"SCHILY.devmajor" | b"SCHILY.devminor" | b"SCHILY.dev" | b"SCHILY.ino"
                | b"SCHILY.nlink" => {
                    decimal(value)?;
                }
                b"mtime"
                | b"atime"
                | b"ctime"
                | b"LIBARCHIVE.creationtime"
                | b"SCHILY.birthtime" => {
                    let magnitude = value.strip_prefix(b"-").unwrap_or(value);
                    let dot = magnitude
                        .iter()
                        .position(|&b| b == b'.')
                        .unwrap_or(magnitude.len());
                    decimal(&magnitude[..dot])?;
                    if dot != magnitude.len()
                        && (dot + 1 == magnitude.len()
                            || !magnitude[dot + 1..].iter().all(u8::is_ascii_digit))
                    {
                        return Err(Reason::Malformed);
                    }
                    if key == b"mtime" {
                        self.mtime = Some(timestamp(value));
                    }
                }
                b"hdrcharset" if matches!(value, b"BINARY" | b"ISO-IR 10646 2000 UTF-8") => {}
                b"uname" | b"gname" | b"charset" | b"comment" | b"SCHILY.fflags"
                    if !value.contains(&0) => {}
                b"APK-TOOLS.checksum.SHA1" | b"APK-TOOLS.checksum.MD5"
                    if format == Format::ApkData =>
                {
                    let checksum = if key.ends_with(b"SHA1") {
                        let mut digest = [0; 20];
                        hex::decode_to_slice(value, &mut digest).map_err(|_| Reason::Malformed)?;
                        Checksum::Sha1(Sha1::new(), digest)
                    } else {
                        let mut digest = [0; 16];
                        hex::decode_to_slice(value, &mut digest).map_err(|_| Reason::Malformed)?;
                        Checksum::Md5(Md5::new(), digest)
                    };
                    set(&mut self.checksum, checksum)?;
                }
                _ if [
                    b"SCHILY.xattr.".as_slice(),
                    b"LIBARCHIVE.xattr.",
                    b"SCHILY.acl.",
                ]
                .iter()
                .any(|prefix| {
                    key.strip_prefix(*prefix)
                        .is_some_and(|suffix| !suffix.is_empty())
                }) => {}
                _ => return Err(Reason::Unsupported),
            }
        }
        Ok(())
    }
}

fn set<T>(slot: &mut Option<T>, value: T) -> Result<()> {
    if slot.replace(value).is_some() {
        return Err(Reason::DuplicateKey);
    }
    Ok(())
}

enum Checksum {
    Sha1(Sha1, [u8; 20]),
    Md5(Md5, [u8; 16]),
}

struct Body<'a, 'reader> {
    reader: std::io::Take<&'a mut (dyn Read + 'reader)>,
    sha256: Sha256,
    md5: Option<Md5>,
    expected: Option<Checksum>,
}

impl Body<'_, '_> {
    fn hash_extra(&mut self, bytes: &[u8]) {
        match &mut self.expected {
            Some(Checksum::Sha1(hash, _)) => hash.update(bytes),
            Some(Checksum::Md5(hash, _)) => hash.update(bytes),
            None => {}
        }
    }

    fn finish(self) -> Result<([u8; 32], Option<[u8; 16]>)> {
        let bound = match self.expected {
            Some(Checksum::Sha1(hash, expected)) => hash.finalize()[..] == expected,
            Some(Checksum::Md5(hash, expected)) => hash.finalize()[..] == expected,
            None => true,
        };
        if !bound {
            return Err(Reason::BindingMismatch);
        }
        Ok((
            self.sha256.finalize().into(),
            self.md5.map(|hash| hash.finalize().into()),
        ))
    }
}

impl Read for Body<'_, '_> {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        let n = self.reader.read(bytes)?;
        let read = &bytes[..n];
        self.sha256.update(read);
        if let Some(md5) = &mut self.md5 {
            md5.update(read);
        }
        self.hash_extra(read);
        Ok(n)
    }
}

fn bounded_body(reader: &mut dyn Read, size: u64, limit: u64) -> Result<Vec<u8>> {
    let size = usize::try_from(size).map_err(|_| Reason::LimitBytes)?;
    if size as u64 > limit {
        return Err(Reason::LimitBytes);
    }
    let mut body = vec![0; size];
    reader.read_exact(&mut body).map_err(io)?;
    Ok(body)
}

fn read_some(reader: &mut dyn Read, bytes: &mut [u8]) -> Result<usize> {
    loop {
        match reader.read(bytes) {
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            result => return result.map_err(io),
        }
    }
}

fn read_block(reader: &mut dyn Read, block: &mut [u8; BLOCK]) -> Result<bool> {
    let n = read_some(reader, block)?;
    if n == 0 {
        return Ok(false);
    }
    reader.read_exact(&mut block[n..]).map_err(io)?;
    Ok(true)
}

fn padding(reader: &mut dyn Read, size: u64) -> Result<()> {
    let n = (BLOCK - (size % BLOCK as u64) as usize) % BLOCK;
    let mut bytes = [0; BLOCK - 1];
    reader.read_exact(&mut bytes[..n]).map_err(io)?;
    if !zero(&bytes[..n]) {
        return Err(Reason::Malformed);
    }
    Ok(())
}

fn end(reader: &mut dyn Read, block: &mut [u8; BLOCK], buf: &mut [u8]) -> Result<()> {
    reader.read_exact(block).map_err(io)?;
    if !zero(block) {
        return Err(Reason::Malformed);
    }
    let mut remainder = 0;
    loop {
        let n = read_some(reader, buf)?;
        if n == 0 {
            return if remainder == 0 {
                Ok(())
            } else {
                Err(Reason::TrailingData)
            };
        }
        if !zero(&buf[..n]) {
            return Err(Reason::TrailingData);
        }
        remainder = (remainder + n) % BLOCK;
    }
}

fn zero(bytes: &[u8]) -> bool {
    bytes.iter().all(|&b| b == 0)
}
