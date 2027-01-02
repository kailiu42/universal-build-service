use std::collections::HashMap;
use std::ffi::{c_char, c_int};
use std::io;
use std::ptr::{self, NonNull};

use crate::{Pool, SysError, ffi};

const PREFIX_POOL: u32 = 4;
const SIZE_BYTES: u32 = 8;
const USERDATA: u32 = 16;
const IDARRAY_BLOCK: u32 = 32;
const MAX_INDEX: usize = 0x2000_0000;
const PAGE_SIZE: usize = 32 * 1024;

fn malformed(reason: &'static str) -> SysError {
    SysError::InvalidSolv { reason }
}

struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8], SysError> {
        let (head, tail) = self
            .0
            .split_at_checked(len)
            .ok_or_else(|| malformed("truncated input"))?;
        self.0 = tail;
        Ok(head)
    }

    fn byte(&mut self) -> Result<u8, SysError> {
        Ok(self.take(1)?[0])
    }

    fn word(&mut self) -> Result<u32, SysError> {
        let bytes = self
            .0
            .first_chunk::<4>()
            .ok_or_else(|| malformed("truncated header"))?;
        self.0 = &self.0[4..];
        Ok(u32::from_be_bytes(*bytes))
    }

    fn string(&mut self) -> Result<&'a [u8], SysError> {
        let end = self
            .0
            .iter()
            .position(|byte| *byte == 0)
            .ok_or_else(|| malformed("unterminated string"))?;
        Ok(&self.take(end + 1)?[..end])
    }

    // In an array, the last byte carries six value bits and a continuation flag.
    fn variable(&mut self, array: bool) -> Result<(usize, bool), SysError> {
        let mut value = 0u64;
        for _ in 0..5 {
            let byte = self.byte()?;
            if byte < 128 {
                let bits = if array { 6 } else { 7 };
                value = (value << bits) | u64::from(byte & ((1 << bits) - 1));
                return Ok((
                    u32::try_from(value).map_err(|_| malformed("integer overflow"))? as usize,
                    array && byte & 64 != 0,
                ));
            }
            value = (value << 7) | u64::from(byte & 127);
        }
        Err(malformed("oversized variable-length integer"))
    }

    fn id(&mut self) -> Result<usize, SysError> {
        Ok(self.variable(false)?.0)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum KeyType {
    Empty,
    ConstantId,
    Id,
    Num,
    Dir,
    Str,
    Binary,
    IdArray,
    RelIdArray,
    DirStrArray,
    DirNumNumArray,
    Digest(usize),
    FixArray,
    FlexArray,
}

impl KeyType {
    fn from_suffix(suffix: &[u8]) -> Option<Self> {
        Some(match suffix {
            b"void" | b"constant" | b"deleted" => Self::Empty,
            b"constantid" => Self::ConstantId,
            b"id" => Self::Id,
            b"num" => Self::Num,
            b"dir" => Self::Dir,
            b"str" => Self::Str,
            b"binary" => Self::Binary,
            b"idarray" => Self::IdArray,
            b"relidarray" => Self::RelIdArray,
            b"dirstrarray" => Self::DirStrArray,
            b"dirnumnumarray" => Self::DirNumNumArray,
            b"md5" => Self::Digest(16),
            b"sha1" => Self::Digest(20),
            b"sha224" => Self::Digest(28),
            b"sha256" => Self::Digest(32),
            b"sha384" => Self::Digest(48),
            b"sha512" => Self::Digest(64),
            b"fixarray" => Self::FixArray,
            b"flexarray" => Self::FlexArray,
            _ => return None,
        })
    }
}

#[derive(Default)]
struct FormatStrings {
    key_types: HashMap<usize, KeyType>,
    solvables: Option<usize>,
    dependencies: Vec<usize>,
}

fn strings(cursor: &mut Cursor<'_>, count: usize, prefix: bool) -> Result<FormatStrings, SysError> {
    let expanded = cursor.word()? as usize;
    if expanded >= 0xf000_0000 {
        return Err(malformed("oversized string pool"));
    }
    let disk_size = if prefix {
        cursor.word()? as usize
    } else {
        expanded
    };
    let mut strings = Cursor(cursor.take(disk_size)?);
    let mut known = FormatStrings::default();
    let mut total = 0;
    let mut previous = 0;
    // Retain only the prefix needed to recognize the format's fixed strings.
    let mut leading = [0; 32];
    for id in 1..count {
        let shared = if prefix {
            usize::from(strings.byte()?)
        } else {
            0
        };
        if shared > previous {
            return Err(malformed("invalid string prefix"));
        }
        let suffix = strings.string()?;
        let len = shared + suffix.len();
        if id == 1 && len != 0 {
            return Err(malformed("missing empty string ID"));
        }
        total += len + 1;
        if total > expanded {
            return Err(malformed("string pool size mismatch"));
        }
        previous = len;
        if shared < leading.len() {
            let copy = suffix.len().min(leading.len() - shared);
            leading[shared..shared + copy].copy_from_slice(&suffix[..copy]);
        }
        if let Some(text) = leading.get(..len) {
            if let Some(kind) = text
                .strip_prefix(b"repokey:type:")
                .and_then(KeyType::from_suffix)
            {
                if known.key_types.len() >= 21 {
                    return Err(malformed("too many key type strings"));
                }
                known.key_types.insert(id, kind);
            } else if text == b"repository:solvables" {
                if known.solvables.replace(id).is_some() {
                    return Err(malformed("duplicate solvable array name"));
                }
            } else if matches!(
                text,
                b"solvable:provides"
                    | b"solvable:requires"
                    | b"solvable:obsoletes"
                    | b"solvable:conflicts"
                    | b"solvable:recommends"
                    | b"solvable:suggests"
                    | b"solvable:supplements"
                    | b"solvable:enhances"
            ) {
                if known.dependencies.len() >= 8 {
                    return Err(malformed("too many dependency key names"));
                }
                known.dependencies.push(id);
            }
        }
    }
    if total != expanded || !strings.0.is_empty() {
        return Err(malformed("string pool size mismatch"));
    }
    Ok(known)
}

#[derive(Clone, Copy)]
struct Key {
    kind: KeyType,
    storage: usize,
    size: usize,
    vertical_base: usize,
    packages: bool,
}

/// Validate lengths and offsets that libsolv uses for allocation before reading
/// or decompressing the corresponding sections. Payload semantics remain with libsolv.
pub(crate) fn preflight(bytes: &[u8]) -> Result<usize, SysError> {
    let mut cursor = Cursor(bytes);
    if cursor.take(4)? != b"SOLV" {
        return Err(malformed("invalid magic"));
    }
    let version = cursor.word()?;
    if !matches!(version, 8 | 9) {
        return Err(SysError::UnsupportedSolvVersion(version));
    }
    let ids = cursor.word()? as usize;
    let rels = cursor.word()? as usize;
    let dirs = cursor.word()? as usize;
    let packages = cursor.word()? as usize;
    let keys = cursor.word()? as usize;
    let schemas = cursor.word()? as usize;
    let flags = cursor.word()?;
    if flags & !(PREFIX_POOL | SIZE_BYTES | USERDATA | IDARRAY_BLOCK) != 0
        || (version == 8 && flags & (USERDATA | IDARRAY_BLOCK) != 0)
    {
        return Err(malformed("unknown format flags"));
    }
    if ids == 0 || keys == 0 || schemas == 0 || dirs == 1 {
        return Err(malformed("invalid reserved ID count"));
    }
    if [ids, rels, dirs, packages, keys, schemas]
        .into_iter()
        .any(|count| count >= MAX_INDEX)
    {
        return Err(malformed("count exceeds libsolv ID range"));
    }
    if flags & USERDATA != 0 {
        let len = cursor.word()? as usize;
        if len >= 65_536 {
            return Err(malformed("oversized userdata"));
        }
        cursor.take(len)?;
    }
    let remaining = cursor.0.len();
    let prefix = flags & PREFIX_POOL != 0;
    let minimum = (ids - 1) as u64 * if prefix { 2 } else { 1 }
        + rels as u64 * 3
        + dirs.saturating_sub(2) as u64
        + (keys - 1) as u64 * 4
        + (schemas - 1) as u64;
    if minimum > remaining as u64 || packages > remaining {
        return Err(malformed("counts exceed input length"));
    }
    let known = strings(&mut cursor, ids, prefix)?;
    for current in ids..ids + rels {
        if cursor.id()? >= current || cursor.id()? >= current {
            return Err(malformed("relation references an unknown or later ID"));
        }
        cursor.byte()?; // relation operator
    }
    let mut directory = 2;
    while directory < dirs {
        let mut component = cursor.id()?;
        if component >= ids {
            let parent = component - ids;
            directory += 1;
            if parent == 0 || parent >= directory - 1 || directory >= dirs {
                return Err(malformed("invalid directory parent"));
            }
            component = cursor.id()?;
        }
        if component == 0 || component >= ids {
            return Err(malformed("invalid directory component"));
        }
        directory += 1;
    }
    let mut vertical = 0;
    let mut dep_ids = 0;
    let mut key_table = Vec::with_capacity(keys);
    key_table.push(Key {
        kind: KeyType::Empty,
        storage: 0,
        size: 0,
        vertical_base: 0,
        packages: false,
    });
    for _ in 1..keys {
        let name = cursor.id()?;
        let kind_id = cursor.id()?;
        let size = cursor.id()?;
        let storage = cursor.id()?;
        let kind = *known
            .key_types
            .get(&kind_id)
            .ok_or_else(|| malformed("invalid key type"))?;
        if name == 0
            || name >= ids
            || !matches!(storage, 1..=4)
            || (storage == 4 && kind != KeyType::IdArray)
            || (storage == 3
                && matches!(kind, KeyType::Id | KeyType::IdArray | KeyType::RelIdArray))
            || (storage != 2 && matches!(kind, KeyType::FixArray | KeyType::FlexArray))
            || (kind == KeyType::ConstantId && size >= ids + rels)
        {
            return Err(malformed("invalid key"));
        }
        let packages = known.solvables == Some(name);
        if packages && kind != KeyType::FlexArray {
            return Err(malformed("invalid package array"));
        }
        let vertical_base = if storage == 3 {
            usize::try_from(vertical).map_err(|_| malformed("invalid vertical storage size"))?
        } else {
            0
        };
        key_table.push(Key {
            kind,
            storage,
            size,
            vertical_base,
            packages,
        });
        if storage == 3 {
            vertical += size as u64;
        } else if storage != 4
            && matches!(kind, KeyType::IdArray | KeyType::RelIdArray)
            && known.dependencies.contains(&name)
        {
            dep_ids += size as u64;
        }
    }
    let schema_size = cursor.id()?;
    let schema_start = cursor.0.len();
    let mut schema_keys = Vec::new();
    let mut schema_offsets = Vec::with_capacity(schemas);
    schema_offsets.push(0);
    for _ in 1..schemas {
        loop {
            let (key, more) = cursor.variable(true)?;
            if key >= keys || (key == 0 && more) {
                return Err(malformed("invalid schema key"));
            }
            if key != 0 {
                schema_keys.push(key);
            }
            if !more {
                break;
            }
        }
        schema_offsets.push(schema_keys.len());
    }
    let schema_bytes = schema_start - cursor.0.len();
    let schema_words = schema_keys.len() + schemas - 1;
    if schema_size < schema_words
        || schema_size > schema_bytes.saturating_mul(2).saturating_add(1)
        || schema_size >= MAX_INDEX
    {
        return Err(malformed("schema allocation exceeds encoded data"));
    }
    let has_block = flags & IDARRAY_BLOCK != 0;
    if has_block {
        idarray_block(&mut cursor)?;
    }
    let largest = cursor.id()?;
    let incore = cursor.id()?;
    if incore == 0
        || incore >= MAX_INDEX
        || largest >= MAX_INDEX
        || largest > incore
        || packages > incore
        || dep_ids > (incore as u64) * 2
        || dep_ids + incore as u64 + 1 >= MAX_INDEX as u64
    {
        return Err(malformed("invalid in-core sizes"));
    }
    let mut body = Cursor(cursor.take(incore)?);
    let schema = body.id()?;
    let mut layout = Layout {
        keys: &key_table,
        schema_keys: &schema_keys,
        schema_offsets: &schema_offsets,
        largest: largest + 5,
        deps: ids + rels,
        dirs,
        packages,
        has_block,
        package_array: false,
        budget: (incore as u64 + schema_words as u64) * 64,
        vertical_refs: Vec::new(),
    };
    layout.record(&mut body, schema, 0)?;
    if !body.0.is_empty() || (packages != 0 && !layout.package_array) {
        return Err(malformed("invalid in-core layout"));
    }
    if vertical > 0 {
        let vdata = vertical_pages(&mut cursor, vertical, !layout.vertical_refs.is_empty())?;
        if let Some(vdata) = vdata {
            for &(start, len, kind) in &layout.vertical_refs {
                let slice = vdata
                    .get(start..start.saturating_add(len))
                    .ok_or_else(|| malformed("vertical value is out of bounds"))?;
                let mut vcursor = Cursor(slice);
                layout.value(&mut vcursor, kind)?;
                if !vcursor.0.is_empty() {
                    return Err(malformed("trailing bytes in vertical value"));
                }
            }
        }
    }
    if !cursor.0.is_empty() {
        return Err(malformed("unexpected trailing data"));
    }
    Ok(packages)
}

struct Layout<'a> {
    keys: &'a [Key],
    schema_keys: &'a [usize],
    schema_offsets: &'a [usize],
    largest: usize,
    deps: usize,
    dirs: usize,
    packages: usize,
    has_block: bool,
    package_array: bool,
    budget: u64,
    vertical_refs: Vec<(usize, usize, KeyType)>,
}

impl Layout<'_> {
    fn record(
        &mut self,
        data: &mut Cursor<'_>,
        schema: usize,
        depth: usize,
    ) -> Result<(), SysError> {
        let end = *self
            .schema_offsets
            .get(schema)
            .ok_or_else(|| malformed("unknown schema"))?;
        let start = self.schema_offsets[schema.saturating_sub(1)];
        self.budget = self
            .budget
            .checked_sub((end - start) as u64)
            .ok_or_else(|| malformed("excessive schema expansion"))?;
        for &index in &self.schema_keys[start..end] {
            let key = self.keys[index];
            let start = data.0.len();
            if key.storage == 3 {
                let offset = data.id()?;
                let len = data.id()?;
                if len == 0 || offset > key.size || len > key.size - offset {
                    return Err(malformed("vertical value is out of bounds"));
                }
                let start = key
                    .vertical_base
                    .checked_add(offset)
                    .ok_or_else(|| malformed("vertical value is out of bounds"))?;
                self.vertical_refs.push((start, len, key.kind));
            } else if key.storage == 4 {
                if !self.has_block {
                    return Err(malformed("missing ID-array block"));
                }
            } else if matches!(key.kind, KeyType::FixArray | KeyType::FlexArray) {
                self.array(data, key, depth)?;
                continue;
            } else {
                self.value(data, key.kind)?;
            }
            if depth == 0 && start - data.0.len() > self.largest {
                return Err(malformed("in-core value exceeds chunk size"));
            }
        }
        Ok(())
    }

    fn array(&mut self, data: &mut Cursor<'_>, key: Key, depth: usize) -> Result<(), SysError> {
        if depth >= 5 || (key.packages && depth != 0) {
            return Err(malformed("invalid array nesting"));
        }
        let count = data.id()?;
        if key.packages && (self.package_array || count != self.packages) {
            return Err(malformed("invalid package array count"));
        }
        self.package_array |= key.packages;
        if count == 0 {
            return Ok(());
        }
        self.budget = self
            .budget
            .checked_sub(count as u64)
            .ok_or_else(|| malformed("excessive array expansion"))?;
        let fixed = if key.kind == KeyType::FixArray {
            let schema = data.id()?;
            if schema == 0 {
                return Err(malformed("empty fixed-array schema"));
            }
            Some(schema)
        } else {
            None
        };
        for _ in 0..count {
            let start = data.0.len();
            let schema = match fixed {
                Some(schema) => schema,
                None => data.id()?,
            };
            self.record(data, schema, depth + 1)?;
            if depth == 0 && start - data.0.len() > self.largest {
                return Err(malformed("in-core array entry exceeds chunk size"));
            }
        }
        Ok(())
    }

    fn value(&self, data: &mut Cursor<'_>, kind: KeyType) -> Result<(), SysError> {
        match kind {
            KeyType::Empty | KeyType::ConstantId => {}
            KeyType::Id => {
                if data.id()? >= self.deps {
                    return Err(malformed("invalid in-core ID"));
                }
            }
            KeyType::Num => {
                for _ in 0..10 {
                    if data.byte()? < 128 {
                        return Ok(());
                    }
                }
                return Err(malformed("oversized number"));
            }
            KeyType::Dir => {
                if data.id()? >= self.dirs {
                    return Err(malformed("invalid directory ID"));
                }
            }
            KeyType::Str => {
                data.string()?;
            }
            KeyType::Binary => {
                let len = data.id()?;
                data.take(len)?;
            }
            KeyType::Digest(len) => {
                data.take(len)?;
            }
            KeyType::IdArray | KeyType::RelIdArray => {
                let mut prior = 0usize;
                loop {
                    let (value, more) = data.variable(true)?;
                    let id = if kind == KeyType::RelIdArray && value != 0 {
                        prior
                            .checked_add(value - 1)
                            .ok_or_else(|| malformed("dependency ID overflow"))?
                    } else {
                        value
                    };
                    if id >= self.deps {
                        return Err(malformed("invalid in-core dependency ID"));
                    }
                    if !more {
                        break;
                    }
                    prior = id;
                }
            }
            KeyType::DirStrArray | KeyType::DirNumNumArray => loop {
                let (dir, more) = if kind == KeyType::DirStrArray {
                    let (dir, more) = data.variable(true)?;
                    data.string()?;
                    (dir, more)
                } else {
                    let dir = data.id()?;
                    data.id()?;
                    (dir, data.variable(true)?.1)
                };
                if dir >= self.dirs {
                    return Err(malformed("invalid directory array ID"));
                }
                if !more {
                    break;
                }
            },
            KeyType::FixArray | KeyType::FlexArray => {
                unreachable!("array handled by schema walker")
            }
        }
        Ok(())
    }
}

fn idarray_block(cursor: &mut Cursor<'_>) -> Result<(), SysError> {
    let count = cursor.id()?;
    if count == 0 {
        return Ok(());
    }
    let mut expanded = 0u64;
    loop {
        let flags = cursor.byte()?;
        let len = usize::from(cursor.byte()?) * 256 + usize::from(cursor.byte()?);
        let len = if len == 0 { 65_536 } else { len };
        let page = cursor.take(len)?;
        let len = if flags & 0x40 != 0 {
            decompress_page(page, 65_536, None)?
        } else {
            len
        };
        expanded += len as u64;
        if flags & 0x80 != 0 {
            break;
        }
    }
    if count >= 0x3000_0000 || count as u64 > expanded * 2 {
        return Err(malformed("ID-array allocation exceeds encoded data"));
    }
    Ok(())
}

fn vertical_pages(
    cursor: &mut Cursor<'_>,
    total: u64,
    materialize: bool,
) -> Result<Option<Vec<u8>>, SysError> {
    if total >= MAX_INDEX as u64 || cursor.word()? as usize != PAGE_SIZE {
        return Err(malformed("invalid vertical storage size"));
    }
    let mut remaining = total as usize;
    let mut output = materialize.then(|| Vec::with_capacity(remaining));
    while remaining > 0 {
        let expected = remaining.min(PAGE_SIZE);
        let encoded = cursor.word()?;
        let size = (encoded >> 1) as usize;
        if size == 0 || size > PAGE_SIZE {
            return Err(malformed("invalid vertical page size"));
        }
        let page = cursor.take(size)?;
        let expanded = if encoded & 1 != 0 {
            decompress_page(page, PAGE_SIZE, output.as_mut())?
        } else {
            if let Some(buf) = output.as_mut() {
                buf.extend_from_slice(page);
            }
            size
        };
        if expanded != expected {
            return Err(malformed("vertical page size mismatch"));
        }
        remaining -= expected;
    }
    Ok(output)
}

// libsolv's page format uses literals and backreferences within each page.
// Validates token bounds and optionally materializes the decoded page.
fn decompress_page(
    bytes: &[u8],
    limit: usize,
    mut output: Option<&mut Vec<u8>>,
) -> Result<usize, SysError> {
    let mut cursor = Cursor(bytes);
    let mut expanded = 0;
    while !cursor.0.is_empty() {
        let token = usize::from(cursor.byte()?);
        let (len, back) = match token >> 4 {
            0..=7 => {
                if let Some(buf) = output.as_deref_mut() {
                    buf.push(token as u8);
                }
                (1, None)
            }
            8..=9 => {
                let len = (token & 31) + 1;
                let lit = cursor.take(len)?;
                if let Some(buf) = output.as_deref_mut() {
                    buf.extend_from_slice(lit);
                }
                (len, None)
            }
            10..=11 => {
                let offset = ((token & 24) << 5) | usize::from(cursor.byte()?);
                ((token & 7) + 2, Some(offset))
            }
            12..=13 => ((token & 31) + 10, Some(usize::from(cursor.byte()?))),
            14 => {
                let offset = usize::from(cursor.byte()?) | (usize::from(cursor.byte()?) << 8);
                ((token & 15) + 3, Some(offset))
            }
            _ => {
                let len = ((token & 7) << 8) | usize::from(cursor.byte()?);
                let offset = usize::from(cursor.byte()?) | (usize::from(cursor.byte()?) << 8);
                if token & 8 == 0 {
                    (len + 19, Some(offset))
                } else {
                    (len + 5, Some(offset | (usize::from(cursor.byte()?) << 16)))
                }
            }
        };
        if back.is_some_and(|offset| offset >= expanded) || len > limit - expanded {
            return Err(malformed("invalid compressed page"));
        }
        if let (Some(offset), Some(buf)) = (back, output.as_deref_mut()) {
            for _ in 0..len {
                let byte = buf[buf.len() - 1 - offset];
                buf.push(byte);
            }
        }
        expanded += len;
    }
    Ok(expanded)
}

pub(crate) fn read(pool: &Pool, repo: NonNull<ffi::Repo>, bytes: &[u8]) -> Result<(), SysError> {
    let mut buf = bytes.as_ptr().cast::<c_char>().cast_mut();
    let mut len = bytes.len();
    // SAFETY: read mode only copies input bytes; buf and len are live until fclose.
    let file = unsafe { ffi::solv_xfopen_buf(ptr::null(), &mut buf, &mut len, c"r".as_ptr()) };
    let file = File::new(file)?;
    // SAFETY: this repository and read stream are live. Do not create external load stubs.
    let result = unsafe {
        ffi::repo_add_solv(
            repo.as_ptr(),
            file.as_ptr(),
            ffi::SOLV_ADD_NO_STUBS as c_int,
        )
    };
    if result != 0 {
        return Err(pool.native_error("read .solv"));
    }
    file.close()?;
    Ok(())
}

pub(crate) fn write(pool: &Pool, repo: NonNull<ffi::Repo>) -> Result<Vec<u8>, SysError> {
    let mut buf = OutputBuffer(ptr::null_mut());
    let mut len = 0;
    // SAFETY: libc writes the malloc-owned address and length to these live out parameters
    // when the stream closes. OutputBuffer frees the resulting buffer after use.
    let file = unsafe { ffi::open_memstream(&mut buf.0, &mut len) };
    let file = File::new(file)?;
    // SAFETY: the validated repo and output stream are live and no other thread uses the pool.
    let result = unsafe { ffi::repo_write(repo.as_ptr(), file.as_ptr()) };
    if result != 0 {
        return Err(pool.native_error("write .solv"));
    }
    // SAFETY: file is a live output stream, and fclose alone does not report historical errors.
    if unsafe { ffi::ferror(file.as_ptr()) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    file.close()?;
    if len == 0 {
        return Ok(Vec::new());
    }
    // SAFETY: after successful fclose, libc guarantees len initialized output bytes.
    Ok(unsafe { std::slice::from_raw_parts(buf.0.cast::<u8>(), len) }.to_vec())
}

struct File(Option<NonNull<ffi::FILE>>);

impl File {
    fn new(raw: *mut ffi::FILE) -> Result<Self, io::Error> {
        NonNull::new(raw)
            .map(|ptr| Self(Some(ptr)))
            .ok_or_else(io::Error::last_os_error)
    }

    fn as_ptr(&self) -> *mut ffi::FILE {
        self.0.expect("file stream is open").as_ptr()
    }

    fn close(mut self) -> Result<(), io::Error> {
        let ptr = self.0.take().expect("file stream is open");
        // SAFETY: take removed the sole owner, so the stream is live and will not close twice.
        if unsafe { ffi::fclose(ptr.as_ptr()) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

impl Drop for File {
    fn drop(&mut self) {
        if let Some(file) = self.0.take() {
            // SAFETY: this File still owns the live stream.
            unsafe { ffi::fclose(file.as_ptr()) };
        }
    }
}

struct OutputBuffer(*mut c_char);

impl Drop for OutputBuffer {
    fn drop(&mut self) {
        // SAFETY: open_memstream either leaves this pointer null or gives us malloc ownership.
        unsafe { ffi::free(self.0.cast()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_repo() -> Vec<u8> {
        let mut bytes = b"SOLV".to_vec();
        for value in [8u32, 2, 0, 0, 0, 1, 1, 0, 1] {
            bytes.extend_from_slice(&value.to_be_bytes());
        }
        bytes.extend_from_slice(&[0, 1, 1, 1, 0]);
        bytes
    }

    #[test]
    fn preflight_rejects_truncation_and_unbounded_header_sizes() {
        let valid = empty_repo();
        assert_eq!(preflight(&valid).unwrap(), 0);
        for len in 0..valid.len() {
            assert!(
                preflight(&valid[..len]).is_err(),
                "accepted truncation at {len}"
            );
        }
        for field in [2, 3, 4, 5, 6, 7, 9] {
            let mut invalid = valid.clone();
            invalid[field * 4..][..4].copy_from_slice(&0x1000_0000_u32.to_be_bytes());
            assert!(matches!(
                preflight(&invalid),
                Err(SysError::InvalidSolv { .. })
            ));
        }
        for field in [2, 6, 7] {
            let mut invalid = valid.clone();
            invalid[field * 4..][..4].fill(0);
            assert!(matches!(
                preflight(&invalid),
                Err(SysError::InvalidSolv { .. })
            ));
        }
        let mut invalid = valid;
        invalid[7] = 7;
        assert!(matches!(
            preflight(&invalid),
            Err(SysError::UnsupportedSolvVersion(7))
        ));
    }

    #[test]
    fn preflight_rejects_string_prefix_that_points_before_the_table() {
        let mut bytes = empty_repo();
        bytes[35] = PREFIX_POOL as u8;
        bytes.splice(40..41, [0, 0, 0, 2, 1, 0]);
        assert!(matches!(
            preflight(&bytes),
            Err(SysError::InvalidSolv {
                reason: "invalid string prefix"
            })
        ));
    }

    #[test]
    #[cfg_attr(miri, ignore)]
    fn native_failure_discards_new_repo_and_keeps_existing_repos() {
        let mut pool = Pool::new(crate::DistType::Rpm).unwrap();
        let existing = pool.read_solv("existing", &empty_repo()).unwrap();
        let mut corrupt = empty_repo();
        corrupt[7] = 9;
        corrupt[35] = IDARRAY_BLOCK as u8;
        // The framed block contains one ID, but its decoded count omits the terminator.
        corrupt.splice(42..42, [1, 0x80, 0, 1, 0]);
        assert!(matches!(
            pool.read_solv("corrupt", &corrupt),
            Err(SysError::Native { .. })
        ));
        let recovered = pool.read_solv("recovered", &empty_repo()).unwrap();
        assert_eq!(pool.repo_solvable_count(recovered).unwrap(), 0);
        assert_eq!(pool.repo_solvable_count(existing).unwrap(), 0);
    }
}
