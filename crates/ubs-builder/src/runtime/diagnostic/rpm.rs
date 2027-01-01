// SPDX-License-Identifier: Apache-2.0

//! Read-only RPM header and newc/crc payload evidence.

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::ops::Bound::{Included, Unbounded};

use md5::Md5;
use sha1::Sha1;
use sha2::{Digest, Sha224, Sha256, Sha384, Sha512};

use super::stream::{Codec, decode};
use super::{Budget, Identity, Reason, Result, View, framed, io, path};

const LEAD_SIZE: u64 = 96;
const HEADER_MAGIC: [u8; 8] = [0x8e, 0xad, 0xe8, 1, 0, 0, 0, 0];
const MAX_TAGS: usize = 65_535;
const MAX_HEADER_DATA: usize = 16 * 1024 * 1024;
const MAX_ARRAY_COUNT: usize = 0x000f_ffff;
const MAX_CPIO_NAME: usize = 4096;

const INT16: u32 = 3;
const INT32: u32 = 4;
const INT64: u32 = 5;
const STRING: u32 = 6;
const BIN: u32 = 7;
const STRING_ARRAY: u32 = 8;
const I18N_STRING: u32 = 9;

const SIG_REGION: u32 = 62;
const MAIN_REGION: u32 = 63;
const SIG_SHA1: u32 = 269;
const SIG_LONG_SIZE: u32 = 270;
const SIG_LONG_ARCHIVE_SIZE: u32 = 271;
const SIG_SHA256: u32 = 273;
const SIG_SIZE: u32 = 1000;
const SIG_MD5: u32 = 1004;
const SIG_ARCHIVE_SIZE: u32 = 1007;

const NAME: u32 = 1000;
const VERSION: u32 = 1001;
const RELEASE: u32 = 1002;
const EPOCH: u32 = 1003;
const ARCH: u32 = 1022;
const OLD_FILENAMES: u32 = 1027;
const FILE_DIGESTS: u32 = 1035;
const FILE_FLAGS: u32 = 1037;
const SOURCE_RPM: u32 = 1044;
const ARCHIVE_SIZE: u32 = 1046;
const SOURCE_PACKAGE: u32 = 1106;
const DIR_INDEXES: u32 = 1116;
const BASE_NAMES: u32 = 1117;
const DIR_NAMES: u32 = 1118;
const PAYLOAD_FORMAT: u32 = 1124;
const PAYLOAD_COMPRESSOR: u32 = 1125;
const FILE_DIGEST_ALGO: u32 = 5011;
const PAYLOAD_SHA256: u32 = 5092;
const PAYLOAD_SHA256_ALGO: u32 = 5093;
const PAYLOAD_SHA256_ALT: u32 = 5097;
const PAYLOAD_SIZE: u32 = 5112;
const PAYLOAD_SIZE_ALT: u32 = 5113;
const RPM_FORMAT: u32 = 5114;
const PAYLOAD_SHA512: u32 = 5121;
const PAYLOAD_SHA512_ALT: u32 = 5122;

const GHOST: u32 = 1 << 6;
const FILE_TYPE: u32 = 0o170_000;
const DIRECTORY: u32 = 0o040_000;
const REGULAR: u32 = 0o100_000;
const SYMLINK: u32 = 0o120_000;

pub(super) fn parse(file: &mut File, size: u64, budget: &mut Budget<'_>) -> Result<View> {
    file.seek(SeekFrom::Start(0)).map_err(io)?;
    let mut lead = [0; LEAD_SIZE as usize];
    read_section(file, size, 0, &mut lead, budget)?;
    let source = parse_lead(&lead)?;

    let sig = Header::read(file, size, LEAD_SIZE, SIG_REGION, budget)?;
    let mut sig_pad = [0; 7];
    let pad = &mut sig_pad[..((8 - sig.end % 8) % 8) as usize];
    let main_start = read_section(file, size, sig.end, pad, budget)?;
    require_zeros(pad)?;
    let main = Header::read(file, size, main_start, MAIN_REGION, budget)?;
    if main
        .integer(RPM_FORMAT, INT32)?
        .is_some_and(|format| format != 4)
    {
        return Err(Reason::Unsupported);
    }
    let identity = identity(&main, source)?;
    check_metadata_types(&main)?;
    let codec = payload_codec(&main)?;
    let mut manifest = Manifest::read(&main, budget)?;
    let signed = check_signature_tags(&sig)?;
    let bindings = Bindings::read(&sig, &main)?;

    let payload_start = main.end;
    if payload_start == size {
        return Err(Reason::Truncated);
    }
    check_size(sig.integer(SIG_SIZE, INT32)?, size - main_start)?;
    check_size(sig.integer(SIG_LONG_SIZE, INT64)?, size - main_start)?;
    check_size(main.integer(PAYLOAD_SIZE, INT64)?, size - payload_start)?;
    bindings.check_encoded(file, &main, budget, size)?;

    let (payload, end) = decode(
        file,
        payload_start,
        size,
        codec,
        budget,
        |reader, budget| {
            let mut reader = Payload::new(reader, bindings.decoded512.is_some());
            read_cpio(&mut reader, budget, &mut manifest)?;
            Ok(reader.finish())
        },
    )?;
    if end != size {
        return Err(Reason::TrailingData);
    }
    check_size(sig.integer(SIG_ARCHIVE_SIZE, INT32)?, payload.size)?;
    check_size(sig.integer(SIG_LONG_ARCHIVE_SIZE, INT64)?, payload.size)?;
    check_size(main.integer(ARCHIVE_SIZE, INT32)?, payload.size)?;
    check_size(main.integer(PAYLOAD_SIZE_ALT, INT64)?, payload.size)?;
    bindings.check_decoded(&payload)?;

    let mut gzip_mtimes = Vec::new();
    if matches!(codec, Codec::Gzip)
        && !signed
        && !bindings.covers_encoded_payload()
        && main.tags.keys().copied().all(known_unbound_main_tag)
    {
        file.seek(SeekFrom::Start(payload_start)).map_err(io)?;
        let mut gzip_prefix = [0; 4];
        read_section(file, size, payload_start, &mut gzip_prefix, budget)?;
        // FHCRC is a checksum over the gzip header, including MTIME.
        if gzip_prefix[3] & 0x02 == 0 {
            gzip_mtimes.push(payload_start + 4);
        }
    }

    let mut signature = Sha256::new();
    sig.update(&mut signature);
    signature.update(pad);
    let mut metadata = Sha256::new();
    framed(&mut metadata, &lead);
    main.update(&mut metadata);
    Ok(View {
        identity,
        metadata: metadata.finalize().into(),
        tree: payload.sha256,
        signature: Some(signature.finalize().into()),
        gzip_mtimes,
    })
}

fn parse_lead(lead: &[u8; LEAD_SIZE as usize]) -> Result<bool> {
    if lead[..4] != [0xed, 0xab, 0xee, 0xdb] {
        return Err(Reason::Malformed);
    }
    if !matches!(lead[4], 3 | 4) || lead[5] != 0 || lead[78..80] != [0, 5] {
        return Err(Reason::Unsupported);
    }
    require_zeros(&lead[80..])?;
    if !lead[10..76].contains(&0) {
        return Err(Reason::Malformed);
    }
    match &lead[6..8] {
        [0, 0] => Ok(false),
        [0, 1] => Ok(true),
        _ => Err(Reason::InvalidIdentity),
    }
}

fn identity(main: &Header, source: bool) -> Result<Identity> {
    let nonempty_id = |tag| {
        main.string(tag)?
            .filter(|value| {
                !value.is_empty()
                    && value.iter().all(|byte| {
                        !byte.is_ascii_control()
                            && !byte.is_ascii_whitespace()
                            && !matches!(byte, b'/' | b'\\' | b':')
                    })
            })
            .ok_or(Reason::InvalidIdentity)
    };
    let name = nonempty_id(NAME)?;
    let version = nonempty_id(VERSION)?;
    let release = nonempty_id(RELEASE)?;
    let arch = nonempty_id(ARCH)?;
    // '-' delimits VERSION and RELEASE in the comparison key.
    if version.contains(&b'-')
        || release.contains(&b'-')
        || (!source && matches!(arch, b"src" | b"nosrc"))
    {
        return Err(Reason::InvalidIdentity);
    }
    if let Some(flag) = main.integer(SOURCE_PACKAGE, INT32)?
        && (flag != 1 || !source)
    {
        return Err(Reason::InvalidIdentity);
    }
    if let Some(srpm) = main.string(SOURCE_RPM)?
        && (srpm.is_empty() || source)
    {
        return Err(Reason::InvalidIdentity);
    }
    let epoch = main.integer(EPOCH, INT32)?.unwrap_or(0).to_string();
    let mut evr = Vec::with_capacity(epoch.len() + version.len() + release.len() + 2);
    evr.extend_from_slice(epoch.as_bytes());
    evr.push(b':');
    evr.extend_from_slice(version);
    evr.push(b'-');
    evr.extend_from_slice(release);
    Ok(Identity {
        name: name.to_vec(),
        version: evr,
        arch: arch.to_vec(),
        source,
    })
}

fn payload_codec(main: &Header) -> Result<Codec> {
    if main.string(PAYLOAD_FORMAT)? != Some(b"cpio") {
        return Err(Reason::Unsupported);
    }
    match main.string(PAYLOAD_COMPRESSOR)? {
        Some(b"gzip") => Ok(Codec::Gzip),
        Some(b"xz") => Ok(Codec::Xz),
        Some(b"zstd") => Ok(Codec::Zstd),
        Some(b"bzip2") => Ok(Codec::Bzip2),
        Some(b"lzma") => Ok(Codec::Lzma),
        Some(b"none") | None => Ok(Codec::Raw),
        _ => Err(Reason::Unsupported),
    }
}

struct Tag {
    kind: u32,
    count: usize,
    start: usize,
    end: usize,
}

struct Header {
    preamble: [u8; 16],
    body: Vec<u8>,
    tags: BTreeMap<u32, Tag>,
    end: u64,
}

impl Header {
    fn read(
        file: &mut File,
        size: u64,
        start: u64,
        region: u32,
        budget: &mut Budget<'_>,
    ) -> Result<Self> {
        let mut preamble = [0; 16];
        let body_start = read_section(file, size, start, &mut preamble, budget)?;
        if preamble[..8] != HEADER_MAGIC {
            return Err(Reason::Malformed);
        }
        let count = be32(&preamble[8..12]) as usize;
        let data_len = be32(&preamble[12..16]) as usize;
        if count > MAX_TAGS {
            return Err(Reason::LimitEntries);
        }
        if data_len > MAX_HEADER_DATA {
            return Err(Reason::LimitBytes);
        }
        let index_len = count * 16;
        let body_len = index_len + data_len;
        let end = checked_end(size, body_start, body_len as u64)?;
        budget.bytes(body_len as u64)?;
        let mut body = vec![0; body_len];
        file.read_exact(&mut body).map_err(io)?;
        let (indexes, data) = body.split_at(index_len);
        let mut tags = BTreeMap::new();
        let mut available = data_len;
        let mut last = 0;
        for (i, index) in indexes.as_chunks::<16>().0.iter().enumerate() {
            budget.entry()?;
            let id = be32(&index[..4]);
            let kind = be32(&index[4..8]);
            let offset = be32(&index[8..12]) as usize;
            let elements = be32(&index[12..]) as usize;
            if i == 0 && id == region {
                validate_region(region, kind, elements, index_len, offset, data)?;
                available = offset;
                continue;
            }
            if id < 100 || offset < last || elements == 0 {
                return Err(Reason::Malformed);
            }
            if kind != BIN && elements > MAX_ARRAY_COUNT {
                return Err(Reason::LimitEntries);
            }
            let raw = data.get(offset..available).ok_or(Reason::Malformed)?;
            let len = tag_len(kind, elements, offset, raw)?;
            if len > raw.len() {
                return Err(Reason::Malformed);
            }
            last = offset + len;
            let tag = Tag {
                kind,
                count: elements,
                start: index_len + offset,
                end: index_len + last,
            };
            if tags.insert(id, tag).is_some() {
                return Err(Reason::DuplicateKey);
            }
        }
        if count == 0 && data_len != 0 {
            return Err(Reason::Malformed);
        }
        Ok(Self {
            preamble,
            body,
            tags,
            end,
        })
    }

    fn update<D: Digest>(&self, digest: &mut D) {
        digest.update(self.preamble);
        digest.update(&self.body);
    }

    fn get(&self, id: u32) -> Option<(&Tag, &[u8])> {
        self.tags
            .get(&id)
            .map(|tag| (tag, &self.body[tag.start..tag.end]))
    }

    fn string(&self, id: u32) -> Result<Option<&[u8]>> {
        self.one_string(id, STRING)
    }

    fn one_string(&self, id: u32, kind: u32) -> Result<Option<&[u8]>> {
        self.get(id)
            .map(|(tag, bytes)| {
                if tag.kind != kind || tag.count != 1 {
                    return Err(Reason::Malformed);
                }
                bytes.strip_suffix(&[0]).ok_or(Reason::Malformed)
            })
            .transpose()
    }

    fn integer(&self, id: u32, kind: u32) -> Result<Option<u64>> {
        self.get(id)
            .map(|(tag, bytes)| {
                if tag.kind != kind || tag.count != 1 {
                    return Err(Reason::Malformed);
                }
                match kind {
                    INT32 => Ok(u64::from(be32(bytes))),
                    INT64 => Ok(u64::from_be_bytes(
                        bytes.try_into().map_err(|_| Reason::Malformed)?,
                    )),
                    _ => Err(Reason::Malformed),
                }
            })
            .transpose()
    }

    fn array(&self, id: u32, kind: u32) -> Result<Option<(&Tag, &[u8])>> {
        self.get(id)
            .map(|(tag, bytes)| {
                if tag.kind != kind {
                    return Err(Reason::Malformed);
                }
                Ok((tag, bytes))
            })
            .transpose()
    }
}

fn validate_region(
    region: u32,
    kind: u32,
    count: usize,
    index_len: usize,
    offset: usize,
    data: &[u8],
) -> Result<()> {
    let trailer = data.get(offset..).ok_or(Reason::Malformed)?;
    if kind != BIN || count != 16 || trailer.len() < 16 {
        return Err(Reason::Malformed);
    }
    let trailer_id = be32(&trailer[..4]);
    let span = be32(&trailer[8..12]) as i32;
    if (trailer_id != region && !(region == SIG_REGION && trailer_id == 61))
        || be32(&trailer[4..8]) != BIN
        || be32(&trailer[12..16]) != 16
        || span >= 0
        || span % 16 != 0
        || span.unsigned_abs() as usize > index_len
    {
        return Err(Reason::Malformed);
    }
    if trailer.len() != 16 || span.unsigned_abs() as usize != index_len {
        // Do not guess which duplicate, post-region or mutable fields are bound.
        return Err(Reason::Unsupported);
    }
    Ok(())
}

fn tag_len(kind: u32, count: usize, offset: usize, bytes: &[u8]) -> Result<usize> {
    let unit = match kind {
        1 | 2 | BIN => 1,
        INT16 => 2,
        INT32 => 4,
        INT64 => 8,
        STRING | STRING_ARRAY | I18N_STRING => {
            if (kind == STRING && count != 1) || count > bytes.len() {
                return Err(Reason::Malformed);
            }
            return bytes
                .iter()
                .enumerate()
                .filter(|(_, byte)| **byte == 0)
                .nth(count - 1)
                .map(|(i, _)| i + 1)
                .ok_or(Reason::Malformed);
        }
        _ => return Err(Reason::Unsupported),
    };
    if !offset.is_multiple_of(unit) {
        return Err(Reason::Malformed);
    }
    count.checked_mul(unit).ok_or(Reason::LimitBytes)
}

fn check_metadata_types(main: &Header) -> Result<()> {
    // Dependency triples have matching cardinalities when present. Keep every
    // tag, including script bodies, interpreters, triggers and extensions, in
    // the metadata digest without reordering or interpreting their contents.
    for (names, versions, flags) in [
        (1047, 1113, 1112),
        (1049, 1050, 1048),
        (1054, 1055, 1053),
        (1090, 1115, 1114),
        (5046, 5047, 5048),
        (5049, 5050, 5051),
        (5052, 5053, 5054),
        (5055, 5056, 5057),
    ] {
        let mut counts = [
            main.array(names, STRING_ARRAY)?,
            main.array(versions, STRING_ARRAY)?,
            main.array(flags, INT32)?,
        ]
        .into_iter()
        .flatten()
        .map(|(tag, _)| tag.count);
        if let Some(count) = counts.next()
            && counts.any(|other| other != count)
        {
            return Err(Reason::Malformed);
        }
    }
    for id in [1023, 1024, 1025, 1026, 1079, 1151, 1152, 5103, 5104] {
        main.string(id)?;
    }
    for id in [1085, 1086, 1087, 1088, 1091, 1153, 1154, 5105, 5106] {
        if let Some((tag, _)) = main.get(id)
            && !matches!(tag.kind, STRING | STRING_ARRAY)
        {
            return Err(Reason::Malformed);
        }
    }
    Ok(())
}

fn check_signature_tags(sig: &Header) -> Result<bool> {
    let mut signed = false;
    for (&id, tag) in &sig.tags {
        match id {
            SIG_SHA1
            | SIG_SHA256
            | SIG_MD5
            | SIG_SIZE
            | SIG_ARCHIVE_SIZE
            | SIG_LONG_SIZE
            | SIG_LONG_ARCHIVE_SIZE => {}
            999 | 1008 => {
                if tag.kind != BIN {
                    return Err(Reason::Malformed);
                }
            }
            // The raw view is evidence of the signature bytes, not authenticity
            // or authorization. Header or payload digest evidence is still required.
            267 | 268 | 1002 | 1005 => {
                if tag.kind != BIN {
                    return Err(Reason::Malformed);
                }
                signed = true;
            }
            274 | 276 | 278 => {
                if tag.kind != STRING_ARRAY {
                    return Err(Reason::Malformed);
                }
                signed = true;
            }
            275 | 277 => {
                sig.integer(id, INT32)?;
                signed = true;
            }
            _ => return Err(Reason::Unsupported),
        }
    }
    Ok(signed)
}

// For masking only: an unrecognized main-header extension could introduce
// another compressed-byte binding. It is retained in metadata but not ignored
// when deciding whether MTIME is provably unbound.
fn known_unbound_main_tag(id: u32) -> bool {
    matches!(id, 100 | 1000..=1194 | 5008..=5012 | 5029..=5091 | 5093
        | 5096..=5117 | 5120 | PAYLOAD_SHA512_ALT)
}

struct Bindings<'a> {
    header1: Option<&'a [u8]>,
    header256: Option<&'a [u8]>,
    combined_md5: Option<&'a [u8]>,
    encoded256: Option<&'a [u8]>,
    decoded256: Option<&'a [u8]>,
    encoded512: Option<&'a [u8]>,
    decoded512: Option<&'a [u8]>,
}

impl<'a> Bindings<'a> {
    fn read(sig: &'a Header, main: &'a Header) -> Result<Self> {
        // SHA3 bindings, package-wide digest arrays and copied signature tags
        // are outside the supported evidence set.
        if main
            .tags
            .keys()
            .any(|id| matches!(id, 256..=999 | 5118 | 5119 | 5123 | 5124))
        {
            return Err(Reason::Unsupported);
        }
        let combined_md5 = sig.array(SIG_MD5, BIN)?.map(|(_, bytes)| bytes);
        if combined_md5.is_some_and(|bytes| bytes.len() != 16) {
            return Err(Reason::Malformed);
        }
        let encoded256 = main.one_string(PAYLOAD_SHA256, STRING_ARRAY)?;
        let decoded256 = main.one_string(PAYLOAD_SHA256_ALT, STRING_ARRAY)?;
        if let Some(algo) = main.integer(PAYLOAD_SHA256_ALGO, INT32)? {
            if algo != 8 {
                return Err(Reason::Unsupported);
            }
            if encoded256.is_none() && decoded256.is_none() {
                return Err(Reason::Malformed);
            }
        }
        let bindings = Self {
            header1: sig.string(SIG_SHA1)?,
            header256: sig.string(SIG_SHA256)?,
            combined_md5,
            encoded256,
            decoded256,
            encoded512: main.string(PAYLOAD_SHA512)?,
            decoded512: main.string(PAYLOAD_SHA512_ALT)?,
        };
        if bindings.header1.is_none() && bindings.header256.is_none() && combined_md5.is_none() {
            return Err(Reason::Unsupported);
        }
        if !bindings.covers_encoded_payload()
            && decoded256.is_none()
            && bindings.decoded512.is_none()
        {
            return Err(Reason::Unsupported);
        }
        Ok(bindings)
    }

    fn covers_encoded_payload(&self) -> bool {
        self.combined_md5.is_some() || self.encoded256.is_some() || self.encoded512.is_some()
    }

    fn check_encoded(
        &self,
        file: &mut File,
        main: &Header,
        budget: &Budget<'_>,
        end: u64,
    ) -> Result<()> {
        if let Some(expected) = self.header1 {
            let mut hash = Sha1::new();
            main.update(&mut hash);
            check_hex(expected, &<[u8; 20]>::from(hash.finalize()))?;
        }
        if let Some(expected) = self.header256 {
            let mut hash = Sha256::new();
            main.update(&mut hash);
            check_hex(expected, &<[u8; 32]>::from(hash.finalize()))?;
        }
        if !self.covers_encoded_payload() {
            return Ok(());
        }
        let mut md5 = self.combined_md5.map(|_| Md5::new());
        let mut sha256 = self.encoded256.map(|_| Sha256::new());
        let mut sha512 = self.encoded512.map(|_| Sha512::new());
        if let Some(hash) = &mut md5 {
            main.update(hash);
        }
        file.seek(SeekFrom::Start(main.end)).map_err(io)?;
        let mut offset = main.end;
        let mut buf = [0; 8192];
        while offset < end {
            let count = (end - offset).min(buf.len() as u64) as usize;
            let bytes = &mut buf[..count];
            offset = read_section(file, end, offset, bytes, budget)?;
            if let Some(hash) = &mut md5 {
                hash.update(&*bytes);
            }
            if let Some(hash) = &mut sha256 {
                hash.update(&*bytes);
            }
            if let Some(hash) = &mut sha512 {
                hash.update(&*bytes);
            }
        }
        if let Some((expected, hash)) = self.combined_md5.zip(md5)
            && hash.finalize().as_slice() != expected
        {
            return Err(Reason::BindingMismatch);
        }
        if let Some((expected, hash)) = self.encoded256.zip(sha256) {
            check_hex(expected, &<[u8; 32]>::from(hash.finalize()))?;
        }
        if let Some((expected, hash)) = self.encoded512.zip(sha512) {
            check_hex(expected, &<[u8; 64]>::from(hash.finalize()))?;
        }
        Ok(())
    }

    fn check_decoded(&self, payload: &PayloadEvidence) -> Result<()> {
        if let Some(expected) = self.decoded256 {
            check_hex(expected, &payload.sha256)?;
        }
        if let Some((expected, actual)) = self.decoded512.zip(payload.sha512.as_ref()) {
            check_hex(expected, actual)?;
        }
        Ok(())
    }
}

fn check_hex<const N: usize>(expected: &[u8], actual: &[u8; N]) -> Result<()> {
    let mut decoded = [0; N];
    hex::decode_to_slice(expected, &mut decoded).map_err(|_| Reason::Malformed)?;
    if &decoded != actual {
        return Err(Reason::BindingMismatch);
    }
    Ok(())
}

fn check_size(expected: Option<u64>, actual: u64) -> Result<()> {
    if expected.is_some_and(|expected| expected != actual) {
        return Err(Reason::BindingMismatch);
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum FileDigest {
    Md5,
    Sha1,
    Sha224,
    Sha256,
    Sha384,
    Sha512,
}

impl FileDigest {
    fn from_id(id: u64) -> Result<Self> {
        match id {
            1 => Ok(Self::Md5),
            2 => Ok(Self::Sha1),
            8 => Ok(Self::Sha256),
            9 => Ok(Self::Sha384),
            10 => Ok(Self::Sha512),
            11 => Ok(Self::Sha224),
            _ => Err(Reason::Unsupported),
        }
    }

    fn hasher(self) -> FileHasher {
        match self {
            Self::Md5 => FileHasher::Md5(Md5::new()),
            Self::Sha1 => FileHasher::Sha1(Sha1::new()),
            Self::Sha224 => FileHasher::Sha224(Sha224::new()),
            Self::Sha256 => FileHasher::Sha256(Sha256::new()),
            Self::Sha384 => FileHasher::Sha384(Sha384::new()),
            Self::Sha512 => FileHasher::Sha512(Sha512::new()),
        }
    }
}

enum FileHasher {
    Md5(Md5),
    Sha1(Sha1),
    Sha224(Sha224),
    Sha256(Sha256),
    Sha384(Sha384),
    Sha512(Sha512),
}

impl FileHasher {
    fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::Md5(hash) => hash.update(bytes),
            Self::Sha1(hash) => hash.update(bytes),
            Self::Sha224(hash) => hash.update(bytes),
            Self::Sha256(hash) => hash.update(bytes),
            Self::Sha384(hash) => hash.update(bytes),
            Self::Sha512(hash) => hash.update(bytes),
        }
    }

    fn check(self, expected: &[u8]) -> Result<()> {
        match self {
            Self::Md5(hash) => check_hex(expected, &<[u8; 16]>::from(hash.finalize())),
            Self::Sha1(hash) => check_hex(expected, &<[u8; 20]>::from(hash.finalize())),
            Self::Sha224(hash) => check_hex(expected, &<[u8; 28]>::from(hash.finalize())),
            Self::Sha256(hash) => check_hex(expected, &<[u8; 32]>::from(hash.finalize())),
            Self::Sha384(hash) => check_hex(expected, &<[u8; 48]>::from(hash.finalize())),
            Self::Sha512(hash) => check_hex(expected, &<[u8; 64]>::from(hash.finalize())),
        }
        .map_err(|_| Reason::BindingMismatch)
    }
}

struct Manifest<'a> {
    entries: BTreeMap<Vec<u8>, ManifestEntry<'a>>,
    algorithm: Option<FileDigest>,
    payload_only: bool,
}

struct ManifestEntry<'a> {
    ghost: bool,
    kind: Option<u32>,
    digest: Option<&'a [u8]>,
}

impl<'a> Manifest<'a> {
    fn read(header: &'a Header, budget: &mut Budget<'_>) -> Result<Self> {
        let old = header.array(OLD_FILENAMES, STRING_ARRAY)?;
        let bases = header.array(BASE_NAMES, STRING_ARRAY)?;
        let dirs = header.array(DIR_NAMES, STRING_ARRAY)?;
        let indexes = header.array(DIR_INDEXES, INT32)?;
        let flags = header.array(FILE_FLAGS, INT32)?;
        let digests = header.array(FILE_DIGESTS, STRING_ARRAY)?;
        let algorithm_id = header.integer(FILE_DIGEST_ALGO, INT32)?;
        let algorithm = (digests.is_some() || algorithm_id.is_some())
            .then(|| FileDigest::from_id(algorithm_id.unwrap_or(1)))
            .transpose()?;
        let mut entries = BTreeMap::new();
        match (old, bases, dirs, indexes) {
            (None, None, None, None) if flags.is_none() => {
                if digests.is_some() {
                    return Err(Reason::BindingMismatch);
                }
                // rpmbuild can emit the algorithm alone for a package with
                // no files. That declares an empty manifest, not a fallback.
                return Ok(Self {
                    entries,
                    algorithm,
                    payload_only: algorithm.is_none(),
                });
            }
            (Some((tag, names)), None, None, None) => {
                check_manifest_flags(flags, tag.count)?;
                let mut hashes = manifest_digests(digests, algorithm, tag.count)?;
                for (i, name) in strings(names).enumerate() {
                    budget.entry()?;
                    let name = manifest_path(name)?;
                    insert_manifest(&mut entries, name.to_vec(), flags, i, hashes.next())?;
                }
            }
            (None, Some((tag, bases)), Some((_, dirs)), Some((index_tag, indexes))) => {
                if tag.count != index_tag.count {
                    return Err(Reason::Malformed);
                }
                check_manifest_flags(flags, tag.count)?;
                let mut hashes = manifest_digests(digests, algorithm, tag.count)?;
                let dirs: Vec<_> = strings(dirs).collect();
                let mut full = Vec::new();
                for (i, (base, index)) in strings(bases).zip(indexes.as_chunks::<4>().0).enumerate()
                {
                    budget.entry()?;
                    if base.is_empty() || base.contains(&b'/') {
                        return Err(Reason::Malformed);
                    }
                    let dir = dirs.get(be32(index) as usize).ok_or(Reason::Malformed)?;
                    if !dir.is_empty() && !dir.ends_with(b"/") {
                        return Err(Reason::Malformed);
                    }
                    if dir.len() + base.len() >= MAX_CPIO_NAME {
                        return Err(Reason::LimitPath);
                    }
                    // A long shared directory can expand many short index
                    // entries into a large retained path table.
                    budget.bytes((dir.len() + base.len()) as u64)?;
                    full.clear();
                    full.extend_from_slice(dir);
                    full.extend_from_slice(base);
                    let name = manifest_path(&full)?;
                    insert_manifest(&mut entries, name.to_vec(), flags, i, hashes.next())?;
                }
            }
            _ => return Err(Reason::Malformed),
        }
        Ok(Self {
            entries,
            algorithm,
            payload_only: false,
        })
    }

    fn visit(&mut self, name: &[u8], kind: u32) -> Result<Option<&'a [u8]>> {
        if self.payload_only {
            let entry = ManifestEntry {
                ghost: false,
                kind: Some(kind),
                digest: None,
            };
            if self.entries.insert(name.to_vec(), entry).is_some() {
                return Err(Reason::DuplicateKey);
            }
            return Ok(None);
        }
        let entry = self.entries.get_mut(name).ok_or(Reason::BindingMismatch)?;
        if entry.ghost {
            return Err(Reason::BindingMismatch);
        }
        if entry.kind.replace(kind).is_some() {
            return Err(Reason::DuplicateKey);
        }
        if self.algorithm.is_some() && entry.digest.is_some() != (kind == REGULAR) {
            return Err(Reason::BindingMismatch);
        }
        Ok(entry.digest)
    }

    fn finish(&self) -> Result<()> {
        if self
            .entries
            .values()
            .any(|entry| !entry.ghost && entry.kind.is_none())
        {
            return Err(Reason::BindingMismatch);
        }
        let mut prefix = Vec::new();
        for (name, entry) in &self.entries {
            if entry.kind.is_none() || entry.kind == Some(DIRECTORY) {
                continue;
            }
            prefix.clear();
            prefix.extend_from_slice(name);
            prefix.push(b'/');
            if self
                .entries
                .range::<[u8], _>((Included(prefix.as_slice()), Unbounded))
                .take_while(|(child, _)| child.starts_with(&prefix))
                .any(|(_, child)| child.kind.is_some())
            {
                return Err(Reason::Malformed);
            }
        }
        Ok(())
    }
}

fn strings(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes[..bytes.len() - 1].split(|&byte| byte == 0)
}

fn check_manifest_flags(flags: Option<(&Tag, &[u8])>, count: usize) -> Result<()> {
    if flags.is_some_and(|(tag, _)| tag.count != count) {
        return Err(Reason::Malformed);
    }
    Ok(())
}

fn manifest_digests<'a>(
    digests: Option<(&Tag, &'a [u8])>,
    algorithm: Option<FileDigest>,
    count: usize,
) -> Result<impl Iterator<Item = &'a [u8]>> {
    if digests.map(|(tag, _)| tag.count) != algorithm.map(|_| count) {
        return Err(Reason::BindingMismatch);
    }
    Ok(digests.into_iter().flat_map(|(_, bytes)| strings(bytes)))
}

fn insert_manifest<'a>(
    entries: &mut BTreeMap<Vec<u8>, ManifestEntry<'a>>,
    name: Vec<u8>,
    flags: Option<(&Tag, &[u8])>,
    i: usize,
    digest: Option<&'a [u8]>,
) -> Result<()> {
    let ghost = flags.is_some_and(|(_, flags)| be32(&flags[i * 4..][..4]) & GHOST != 0);
    let digest = digest.filter(|digest| !digest.is_empty());
    if ghost && digest.is_some() {
        return Err(Reason::BindingMismatch);
    }
    let entry = ManifestEntry {
        ghost,
        kind: None,
        digest,
    };
    if entries.insert(name, entry).is_some() {
        return Err(Reason::DuplicateKey);
    }
    Ok(())
}

fn manifest_path(name: &[u8]) -> Result<&[u8]> {
    if name.len() >= MAX_CPIO_NAME {
        return Err(Reason::LimitPath);
    }
    // RPM's header stores installation paths rooted at '/', whereas normal
    // newc payload paths use './'. Neither representation gets extracted.
    path(name.strip_prefix(b"/").unwrap_or(name))
}

struct Payload<'a> {
    reader: &'a mut dyn Read,
    sha256: Sha256,
    sha512: Option<Sha512>,
    size: u64,
}

struct PayloadEvidence {
    sha256: [u8; 32],
    sha512: Option<[u8; 64]>,
    size: u64,
}

impl<'a> Payload<'a> {
    fn new(reader: &'a mut dyn Read, sha512: bool) -> Self {
        Self {
            reader,
            sha256: Sha256::new(),
            sha512: sha512.then(Sha512::new),
            size: 0,
        }
    }

    fn finish(self) -> PayloadEvidence {
        PayloadEvidence {
            sha256: self.sha256.finalize().into(),
            sha512: self.sha512.map(|hash| hash.finalize().into()),
            size: self.size,
        }
    }
}

impl Read for Payload<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let count = self.reader.read(buf)?;
        let bytes = &buf[..count];
        self.size += count as u64;
        self.sha256.update(bytes);
        if let Some(hash) = &mut self.sha512 {
            hash.update(bytes);
        }
        Ok(count)
    }
}

struct LinkGroup<'a> {
    metadata: [u32; 5],
    remaining: u32,
    has_data: bool,
    digest: Option<&'a [u8]>,
}

fn read_cpio(
    input: &mut Payload<'_>,
    budget: &mut Budget<'_>,
    manifest: &mut Manifest<'_>,
) -> Result<()> {
    let mut header = [0; 110];
    let mut name = [0; MAX_CPIO_NAME];
    let mut data = [0; 8192];
    let mut links: HashMap<(u32, u32, u32), LinkGroup<'_>> = HashMap::new();
    loop {
        input.read_exact(&mut header[..6]).map_err(io)?;
        let has_crc = match &header[..6] {
            b"070701" => false,
            b"070702" => true,
            b"07070X" => return Err(Reason::Unsupported), // RPM indexed large-file payload
            _ => return Err(Reason::Malformed),
        };
        input.read_exact(&mut header[6..]).map_err(io)?;
        let mut fields = [0; 13];
        for (dst, src) in fields.iter_mut().zip(header[6..].as_chunks::<8>().0) {
            *dst = cpio_number(src)?;
        }
        let [
            ino,
            mode,
            uid,
            gid,
            nlink,
            mtime,
            len,
            major,
            minor,
            rmajor,
            rminor,
            namesize,
            checksum,
        ] = fields;
        if namesize < 2 {
            return Err(Reason::Malformed);
        }
        let name = name.get_mut(..namesize as usize).ok_or(Reason::LimitPath)?;
        input.read_exact(name).map_err(io)?;
        read_zero_pad(input)?;
        let name = name.strip_suffix(&[0]).ok_or(Reason::Malformed)?;
        if name.contains(&0) {
            return Err(Reason::Malformed);
        }
        if name == b"TRAILER!!!" {
            if fields != [0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 11, 0]
                || links.values().any(|group| group.remaining != 0)
            {
                return Err(Reason::Malformed);
            }
            manifest.finish()?;
            return read_cpio_end(input);
        }
        budget.entry()?;
        let kind = mode & FILE_TYPE;
        if nlink == 0 || mode > 0xffff || (!has_crc && checksum != 0) {
            return Err(Reason::Malformed);
        }
        let expected = manifest.visit(path(name)?, kind)?;
        let mut verify_contents = true;
        match kind {
            REGULAR => {
                let key = (major, minor, ino);
                if nlink > 1 {
                    let metadata = [mode, uid, gid, nlink, mtime];
                    let group = links.entry(key).or_insert(LinkGroup {
                        metadata,
                        remaining: nlink,
                        has_data: false,
                        digest: expected,
                    });
                    if group.metadata != metadata
                        || group.remaining == 0
                        || (group.has_data && len != 0)
                    {
                        return Err(Reason::Malformed);
                    }
                    if group
                        .digest
                        .zip(expected)
                        .is_some_and(|(first, next)| !first.eq_ignore_ascii_case(next))
                    {
                        return Err(Reason::BindingMismatch);
                    }
                    group.remaining -= 1;
                    // Hash the data carrier, or the empty contents once all
                    // the links have arrived without a carrier.
                    verify_contents = len != 0 || (group.remaining == 0 && !group.has_data);
                    group.has_data |= len != 0;
                }
            }
            SYMLINK => {
                if len == 0 || nlink != 1 {
                    return Err(Reason::Malformed);
                }
                if len as usize >= MAX_CPIO_NAME {
                    return Err(Reason::LimitPath);
                }
            }
            0o010_000 | 0o020_000 | DIRECTORY | 0o060_000 | 0o140_000 if len == 0 => {}
            _ => return Err(Reason::Malformed),
        }
        if !matches!(kind, 0o020_000 | 0o060_000) && (rmajor != 0 || rminor != 0) {
            return Err(Reason::Malformed);
        }
        let mut binding = expected
            .filter(|_| verify_contents)
            .zip(manifest.algorithm)
            .map(|(digest, algorithm)| (digest, algorithm.hasher()));
        let mut remaining = len as usize;
        let mut sum = 0_u32;
        while remaining != 0 {
            let count = remaining.min(data.len());
            let bytes = &mut data[..count];
            input.read_exact(bytes).map_err(io)?;
            if kind == SYMLINK && bytes.contains(&0) {
                return Err(Reason::Malformed);
            }
            if let Some((_, hash)) = &mut binding {
                hash.update(bytes);
            }
            if has_crc {
                sum = bytes
                    .iter()
                    .fold(sum, |sum, &byte| sum.wrapping_add(u32::from(byte)));
            }
            remaining -= count;
        }
        if has_crc && sum != checksum {
            return Err(Reason::BindingMismatch);
        }
        if let Some((digest, hash)) = binding {
            hash.check(digest)?;
        }
        read_zero_pad(input)?;
    }
}

fn read_zero_pad(input: &mut Payload<'_>) -> Result<()> {
    let mut buf = [0; 3];
    let bytes = &mut buf[..((4 - input.size % 4) % 4) as usize];
    input.read_exact(bytes).map_err(io)?;
    require_zeros(bytes)
}

fn read_cpio_end(input: &mut Payload<'_>) -> Result<()> {
    // RPM emits no additional padding; cpio writers can pad to the next block.
    let block_pad = (512 - input.size % 512) % 512;
    let mut padding = [0; 512];
    let limit = (block_pad + 1) as usize;
    let mut total = 0;
    while total < limit {
        let count = input.read(&mut padding[total..limit]).map_err(io)?;
        if count == 0 {
            break;
        }
        total += count;
    }
    if total != 0 && total as u64 != block_pad {
        return Err(Reason::TrailingData);
    }
    require_zeros(&padding[..total])
}

fn cpio_number(bytes: &[u8]) -> Result<u32> {
    bytes.iter().try_fold(0, |value, &byte| {
        let digit = match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            b'A'..=b'F' => byte - b'A' + 10,
            _ => return Err(Reason::Malformed),
        };
        Ok(value << 4 | u32::from(digit))
    })
}

fn require_zeros(bytes: &[u8]) -> Result<()> {
    if bytes.iter().any(|&byte| byte != 0) {
        return Err(Reason::Malformed);
    }
    Ok(())
}

fn read_section(
    file: &mut File,
    size: u64,
    offset: u64,
    bytes: &mut [u8],
    budget: &Budget<'_>,
) -> Result<u64> {
    let len = bytes.len() as u64;
    let end = checked_end(size, offset, len)?;
    budget.bytes(len)?;
    file.read_exact(bytes).map_err(io)?;
    Ok(end)
}

fn checked_end(size: u64, offset: u64, len: u64) -> Result<u64> {
    offset
        .checked_add(len)
        .filter(|&end| end <= size)
        .ok_or(Reason::Truncated)
}

fn be32(bytes: &[u8]) -> u32 {
    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}
