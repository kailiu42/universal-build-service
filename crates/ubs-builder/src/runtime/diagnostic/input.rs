// SPDX-License-Identifier: Apache-2.0

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{Read, Seek},
    os::fd::AsRawFd,
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
};

use md5::Md5;
use rustix::fs::{CWD, Dir, FileType, Mode, OFlags, Stat, fstat, openat};
use serde::Deserialize;
use sha1::Sha1;
use sha2::{Digest, Sha256};

use super::{
    Budget, Format, Hash, Identity, MAX_BYTES, MAX_ENTRIES, MAX_PATH, Reason, Result, Role, View,
    io, path,
};

const MANIFEST_BYTES: u64 = 2 * 1024 * 1024;
const DECLARATION_BYTES: u64 = 1024 * 1024;
const DIR: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Stage {
    Build,
    Signed,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Limits {
    expanded_bytes: Option<u64>,
    entries: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: String,
    stage: Stage,
    format: String,
    profile: String,
    arch: String,
    root: PathBuf,
    #[serde(default)]
    limits: Limits,
    files: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    role: Role,
    name_hex: String,
    owner_hex: Option<String>,
    size: u64,
    sha256: String,
}

pub(super) struct Input {
    manifest: Manifest,
    format: Format,
    dir: File,
}

pub(super) struct Artifact {
    pub(super) role: Role,
    pub(super) size: u64,
    pub(super) sha256: Hash,
    pub(super) owner: Option<Vec<u8>>,
    pub(super) file: File,
    stat: Stat,
}

pub(super) struct Side {
    root: File,
    stat: Stat,
    pub(super) format: Format,
    pub(super) profile: Vec<u8>,
    pub(super) arch: Vec<u8>,
    pub(super) files: BTreeMap<Vec<u8>, Artifact>,
}

pub(super) fn descriptor_directory() -> Result<File> {
    openat(CWD, "/proc/self/fd", DIR, Mode::empty())
        .map(File::from)
        .map_err(|_| Reason::Isolation)
}

pub(super) fn manifest(path: &Path, descriptors: &File) -> Result<Input> {
    let name = path.file_name().ok_or(Reason::InvalidManifest)?;
    let base = directory(path.parent().ok_or(Reason::InvalidManifest)?, None)?;
    let file = regular(&base, name.as_bytes(), descriptors)?;
    let stat = fstat(&file).map_err(errno)?;
    let mut bytes = Vec::new();
    (&file)
        .take(MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(io)?;
    if bytes.len() as u64 > MANIFEST_BYTES {
        return Err(Reason::LimitBytes);
    }
    if !unchanged(&file, &stat) {
        return Err(Reason::InputDrift);
    }
    let manifest: Manifest = serde_json::from_slice(&bytes).map_err(|_| Reason::InvalidManifest)?;
    if manifest.schema != "ubs.package.diff.input/v1" {
        return Err(Reason::Unsupported);
    }
    let format = match manifest.format.as_str() {
        "rpm" => Format::Rpm,
        "deb" => Format::Deb,
        "arch" => Format::Arch,
        "apk" => Format::Apk,
        _ => return Err(Reason::Unsupported),
    };
    if !token(manifest.profile.as_bytes(), 128)
        || !token(manifest.arch.as_bytes(), 64)
        || manifest.files.is_empty()
    {
        return Err(Reason::InvalidManifest);
    }
    let dir = directory(&manifest.root, Some(base))?;
    Ok(Input {
        manifest,
        format,
        dir,
    })
}

impl Input {
    pub(super) fn comparable(&self, other: &Self) -> bool {
        self.format == other.format
            && self.manifest.stage == other.manifest.stage
            && self.manifest.profile == other.manifest.profile
            && self.manifest.arch == other.manifest.arch
    }

    pub(super) fn expanded_bytes(&self) -> u64 {
        self.manifest
            .limits
            .expanded_bytes
            .unwrap_or(MAX_BYTES)
            .min(MAX_BYTES)
    }

    pub(super) fn entries(&self) -> u64 {
        self.manifest
            .limits
            .entries
            .unwrap_or(MAX_ENTRIES)
            .min(MAX_ENTRIES)
    }

    pub(super) fn pin(self, descriptors: &File, budget: &mut Budget<'_>) -> Result<Side> {
        let mut files = BTreeMap::new();
        let stat = fstat(&self.dir).map_err(errno)?;
        let mut main = 0;
        for entry in self.manifest.files {
            budget.entry()?;
            budget.raw_remaining = budget
                .raw_remaining
                .checked_sub(entry.size)
                .ok_or(Reason::LimitBytes)?;
            let name = decode_name(&entry.name_hex)?;
            let owner = entry.owner_hex.as_deref().map(decode_name).transpose()?;
            if files.contains_key(&name) {
                return Err(Reason::DuplicateKey);
            }
            let file = regular(&self.dir, &name, descriptors)?;
            let stat = fstat(&file).map_err(errno)?;
            if u64::try_from(stat.st_size).ok() != Some(entry.size) {
                return Err(Reason::BindingMismatch);
            }
            let mut sha256 = [0; 32];
            hex::decode_to_slice(entry.sha256, &mut sha256).map_err(|_| Reason::InvalidManifest)?;
            main += u32::from(entry.role == Role::MainPackage);
            files.insert(
                name,
                Artifact {
                    role: entry.role,
                    size: entry.size,
                    sha256,
                    owner,
                    file,
                    stat,
                },
            );
        }
        if main > 1 || (main == 0 && self.format != Format::Rpm) {
            return Err(Reason::InvalidManifest);
        }
        let mut inventory = Dir::read_from(&self.dir).map_err(errno)?;
        let mut count = 0;
        for item in &mut inventory {
            let item = item.map_err(errno)?;
            let name = item.file_name().to_bytes();
            if matches!(name, b"." | b"..") {
                continue;
            }
            if !files.contains_key(name) {
                return Err(Reason::InventoryMismatch);
            }
            count += 1;
        }
        if count != files.len() {
            return Err(Reason::InventoryMismatch);
        }
        for (name, artifact) in &files {
            validate_owner(self.format, name, artifact, &files)?;
        }
        Ok(Side {
            root: self.dir,
            stat,
            format: self.format,
            profile: self.manifest.profile.into_bytes(),
            arch: self.manifest.arch.into_bytes(),
            files,
        })
    }
}

impl Side {
    pub(super) fn same_directory(&self, other: &Self) -> bool {
        same_inode(&self.stat, &other.stat)
    }

    pub(super) fn verify_pins(&self) -> Result<()> {
        if !unchanged(&self.root, &self.stat)
            || self
                .files
                .values()
                .any(|entry| !unchanged(&entry.file, &entry.stat))
        {
            return Err(Reason::InputDrift);
        }
        Ok(())
    }
}

fn same_inode(a: &Stat, b: &Stat) -> bool {
    a.st_dev == b.st_dev && a.st_ino == b.st_ino
}

fn unchanged(file: &File, snapshot: &Stat) -> bool {
    fstat(file).is_ok_and(|state| {
        same_inode(snapshot, &state)
            && state.st_size == snapshot.st_size
            && state.st_mode == snapshot.st_mode
            && state.st_ctime == snapshot.st_ctime
            && state.st_ctime_nsec == snapshot.st_ctime_nsec
            && state.st_mtime == snapshot.st_mtime
            && state.st_mtime_nsec == snapshot.st_mtime_nsec
    })
}

fn validate_owner(
    format: Format,
    name: &[u8],
    artifact: &Artifact,
    files: &BTreeMap<Vec<u8>, Artifact>,
) -> Result<()> {
    let owner = artifact.owner.as_deref();
    let owner_role = owner
        .and_then(|owner| files.get(owner))
        .map(|owner| owner.role);
    let signature_target = name
        .strip_suffix(b".sig")
        .or_else(|| name.strip_suffix(b".asc"));
    if signature_target.is_some() && artifact.role != Role::Signature {
        return Err(Reason::BindingMismatch);
    }
    let has_native_owner = matches!(
        owner_role,
        Some(Role::MainPackage | Role::Package | Role::SourcePackage)
    );
    match artifact.role {
        Role::Signature => {
            if !has_native_owner || owner != signature_target || artifact.size == 0 {
                return Err(Reason::BindingMismatch);
            }
        }
        Role::Auxiliary => {
            if format == Format::Deb && deb_build_declaration(name) {
                if owner.is_some() && !has_native_owner {
                    return Err(Reason::BindingMismatch);
                }
            } else if !has_native_owner {
                return Err(Reason::BindingMismatch);
            }
        }
        Role::SourcePackage if format == Format::Deb && !name.ends_with(b".dsc") => {
            if owner_role != Some(Role::SourcePackage)
                || !owner.is_some_and(|n| n.ends_with(b".dsc"))
            {
                return Err(Reason::BindingMismatch);
            }
        }
        _ if owner.is_some() => return Err(Reason::InvalidManifest),
        _ => {}
    }
    Ok(())
}

fn decode_name(hex: &str) -> Result<Vec<u8>> {
    if hex.len() > MAX_PATH * 2 {
        return Err(Reason::LimitPath);
    }
    let bytes = hex::decode(hex).map_err(|_| Reason::InvalidManifest)?;
    if bytes.len() > 255 || path(&bytes)? != bytes || bytes.contains(&b'/') {
        return Err(Reason::InvalidManifest);
    }
    Ok(bytes)
}

fn token(value: &[u8], max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || b".-_:".contains(c))
}

fn directory(path: &Path, base: Option<File>) -> Result<File> {
    if path.as_os_str().as_bytes().len() > MAX_PATH {
        return Err(Reason::LimitPath);
    }
    let mut fd = match (path.is_absolute(), base) {
        (true, _) => File::from(openat(CWD, "/", DIR, Mode::empty()).map_err(errno)?),
        (false, Some(base)) => base,
        (false, None) => File::from(openat(CWD, ".", DIR, Mode::empty()).map_err(errno)?),
    };
    for component in path.components() {
        match component {
            Component::Normal(name) => {
                fd = File::from(openat(&fd, name, DIR, Mode::empty()).map_err(errno)?);
            }
            Component::RootDir | Component::CurDir => {}
            _ => return Err(Reason::InvalidManifest),
        }
    }
    Ok(fd)
}

fn regular(dir: &File, name: &[u8], descriptors: &File) -> Result<File> {
    // O_PATH does not activate a device or open a FIFO for I/O. Only reopen
    // the program's own pinned inode, never the supplied path a second time.
    let pinned = openat(
        dir,
        name,
        OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(errno)?;
    let stat = fstat(&pinned).map_err(errno)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Err(Reason::InventoryMismatch);
    }
    let file = File::from(
        openat(
            descriptors,
            pinned.as_raw_fd().to_string(),
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(errno)?,
    );
    if !same_inode(&stat, &fstat(&file).map_err(errno)?) {
        return Err(Reason::InputDrift);
    }
    Ok(file)
}

fn errno(error: rustix::io::Errno) -> Reason {
    match error {
        rustix::io::Errno::MFILE | rustix::io::Errno::NFILE => Reason::LimitEntries,
        rustix::io::Errno::NAMETOOLONG => Reason::LimitPath,
        _ => Reason::InventoryMismatch,
    }
}

fn deb_build_declaration(name: &[u8]) -> bool {
    name.ends_with(b".changes") || name.ends_with(b".buildinfo")
}

pub(super) fn declaration(name: &[u8]) -> bool {
    deb_build_declaration(name) || name.ends_with(b".dsc")
}

type Checksums = [Option<Hash>; 3];

#[derive(Default)]
pub(super) struct Declarations {
    pub(super) bound: BTreeSet<Vec<u8>>,
    sources: BTreeMap<Vec<u8>, Identity>,
}

impl Declarations {
    pub(super) fn source_view(&mut self, name: &[u8], artifact: &Artifact) -> Option<View> {
        Some(View {
            identity: self.sources.remove(name)?,
            metadata: artifact.sha256,
            tree: Sha256::digest([]).into(),
            signature: None,
            gzip_mtimes: Vec::new(),
        })
    }
}

pub(super) fn verify_declarations(
    files: &BTreeMap<Vec<u8>, Artifact>,
    declarations: Vec<&[u8]>,
    budget: &mut Budget<'_>,
) -> Result<Declarations> {
    let mut result = Declarations::default();
    if declarations.is_empty() {
        return Ok(result);
    }
    let mut checksums = BTreeMap::<Vec<u8>, Checksums>::new();
    let mut kinds = BTreeSet::new();
    let mut dsc_members = BTreeSet::new();
    let mut changes_members = BTreeSet::new();
    let mut source_name = None;
    let mut contents = Vec::new();
    for name in declarations {
        let artifact = &files[name];
        let extension =
            std::str::from_utf8(name.rsplit(|byte| *byte == b'.').next().unwrap_or_default())
                .map_err(|_| Reason::Malformed)?;
        if !kinds.insert(extension) {
            return Err(Reason::DuplicateKey);
        }
        let is_dsc = extension == "dsc";
        if (is_dsc && artifact.role != Role::SourcePackage)
            || (!is_dsc && artifact.role != Role::Auxiliary)
        {
            return Err(Reason::InvalidIdentity);
        }
        if artifact.size > DECLARATION_BYTES {
            return Err(Reason::LimitBytes);
        }
        budget.bytes(artifact.size)?;
        contents.resize(artifact.size as usize, 0);
        let mut handle = &artifact.file;
        handle.rewind().map_err(io)?;
        handle.read_exact(&mut contents).map_err(io)?;
        let mut reason = Reason::Malformed;
        let (source, version) = crate::core::debian::inspect_declaration(
            extension,
            &contents,
            |referenced, size, digests| {
                budget.entry().map_err(|error| {
                    reason = error;
                    anyhow::anyhow!("declaration entry budget")
                })?;
                let referenced = referenced.as_bytes();
                let validate = || {
                    let target = files.get(referenced)?;
                    if referenced == name
                        || target.size != size
                        || digests[2] != Some(target.sha256)
                        || is_dsc
                            && target.role == Role::SourcePackage
                            && target.owner.as_deref() != Some(name)
                        || is_dsc && !matches!(target.role, Role::SourcePackage | Role::Signature)
                    {
                        return None;
                    }
                    Some(())
                };
                let sums = checksums.entry(referenced.to_vec()).or_default();
                if validate().is_none()
                    || sums
                        .iter()
                        .zip(&digests)
                        .any(|(a, b)| a.is_some() && b.is_some() && a != b)
                {
                    reason = Reason::BindingMismatch;
                    anyhow::bail!("declaration binding");
                }
                for (stored, value) in sums.iter_mut().zip(digests) {
                    *stored = stored.or(value);
                }
                if is_dsc {
                    dsc_members.insert(referenced.to_vec());
                }
                if extension == "changes" {
                    changes_members.insert(referenced.to_vec());
                }
                Ok(())
            },
        )
        .map_err(|_| reason)?;
        if !token(source.as_bytes(), 255)
            || version.is_empty()
            || version.len() > 4096
            || !version
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".+~:-".contains(&byte))
            || source_name.as_deref().is_some_and(|prior| prior != source)
        {
            return Err(Reason::InvalidIdentity);
        }
        source_name.get_or_insert_with(|| source.to_owned());
        if is_dsc {
            result.sources.insert(
                name.to_vec(),
                Identity {
                    name: source.as_bytes().to_vec(),
                    version: version.as_bytes().to_vec(),
                    arch: b"src".to_vec(),
                    source: true,
                },
            );
        }
    }
    for (name, file) in files {
        if kinds.contains("changes")
            && !name.ends_with(b".changes")
            && !changes_members.contains(name)
            && (file.owner.is_none()
                || file.role == Role::SourcePackage
                || dsc_members.contains(name))
            || file.role == Role::SourcePackage
                && !name.ends_with(b".dsc")
                && !dsc_members.contains(name)
            || file.role == Role::Signature
                && name.ends_with(b".asc")
                && !dsc_members.contains(name)
        {
            return Err(Reason::BindingMismatch);
        }
    }
    for (name, expected) in checksums {
        let artifact = &files[&name];
        verify_declaration_hashes(artifact, expected)?;
        result.bound.insert(name);
    }
    Ok(result)
}

fn verify_declaration_hashes(artifact: &Artifact, expected: Checksums) -> Result<()> {
    let mut file = (&artifact.file).take(artifact.size);
    file.get_mut().rewind().map_err(io)?;
    let mut md5 = Md5::new();
    let mut sha1 = Sha1::new();
    let mut buffer = [0; 32 * 1024];
    loop {
        let len = file.read(&mut buffer).map_err(io)?;
        if len == 0 {
            break;
        }
        md5.update(&buffer[..len]);
        sha1.update(&buffer[..len]);
    }
    let mut actual = [0; 32];
    actual[..16].copy_from_slice(&md5.finalize());
    if expected[0] != Some(actual) {
        return Err(Reason::BindingMismatch);
    }
    actual[..20].copy_from_slice(&sha1.finalize());
    if expected[1] != Some(actual) || file.limit() != 0 {
        return Err(Reason::BindingMismatch);
    }
    Ok(())
}
