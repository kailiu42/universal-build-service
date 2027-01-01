// SPDX-License-Identifier: Apache-2.0

//! Read-only Linux package diagnostics. No result authorizes reuse or changes a build outcome.
//!
//! Run `ubs-package-diff --left left.json --right right.json` as an unprivileged
//! user with only stdio inherited; the supervisor rejects extra inheritable
//! descriptors. Each manifest is outside its dedicated artifact directory, whose flat
//! inventory must match the manifest exactly. Supply the full result on each
//! side and keep both directories stable while the diagnostic reads them.
//! For example:
//!
//! ```json
//! {
//!   "schema": "ubs.package.diff.input/v1",
//!   "format": "arch",
//!   "stage": "build",
//!   "profile": "archlinux-v1",
//!   "arch": "x86_64",
//!   "root": "left-products",
//!   "files": [{
//!     "role": "main_package",
//!     "name_hex": "706b672e706b672e7461722e677a",
//!     "size": 1234,
//!     "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
//!   }]
//! }
//! ```
//!
//! Substitute real sizes and SHA-256 values. Use format `rpm`, `deb`, `arch`
//! or `apk`, stage `build` or `signed`, and a matching profile and target
//! architecture on both sides. Additional native outputs use `package`
//! (including split/debug outputs) or `source_package`. Detached `signature`
//! and distributed `auxiliary` files use `owner_hex` to tie them to a native
//! package or its source part. Debian declarations bind their own references;
//! `.changes` and `.buildinfo` need no explicit owner. Signature bytes are
//! evidence of change, not a trust or authenticity decision. Optional `limits`
//! (`expanded_bytes`, `entries`) can only lower the shared pair budgets.
//! `--timeout-ms N` can lower the 30-second wall deadline. The child also has
//! a 256 MiB address-space ceiling, which bounds its RSS.
//! Unrecognized variants (for example, APK v3, legacy Debian source diffs,
//! or RPM indexed large-file payloads) are reported as `Unknown`.
//!
//! The process emits one JSON object and exits 0, including for `Unknown`:
//!
//! ```json
//! {"schema":"ubs.package.diff/v1","format":null,"profile":null,
//!  "class":"Unknown","reason":"binding_mismatch","left":null,"right":null}
//! ```
//!
//! Fully validated reports carry the format, SHA-256 profile ID and each
//! side's aggregate `original`, `container`, `metadata` and `tree` digests
//! (lowercase hexadecimal). `container` accounts for the entire original
//! after projecting only independently verified, unbound gzip MTIME bytes.
//! `Exact` has reason `exact`; `ContainerOnly` has
//! `gzip_mtime`. `Changed` uses `set_changed`, `identity_changed`,
//! `signature_changed`, `side_file_changed`, `tree_changed`, `metadata_changed`,
//! or `container_changed`. The first applicable category wins, independently
//! of manifest order. Evidence failures have priority: `invalid_manifest`,
//! `incomparable`, `inventory_mismatch`, `invalid_identity`, `duplicate_key`,
//! `binding_mismatch`, `input_drift`, `unsupported`, `malformed`, `truncated`,
//! `trailing_data`, `limit_bytes`, `limit_entries`, `limit_path`, `isolation`,
//! `timeout`, `cancelled`, or `worker_failed`. Invalid invocation and inability
//! to write a report exit nonzero. No filenames, key material, or diagnostics
//! from the inputs are emitted.

mod apk;
mod arch;
mod deb;
mod input;
mod rpm;
mod sandbox;
mod stream;
mod tar;

use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{self as std_io, Read, Seek},
    os::unix::fs::FileExt,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use self::input::{Artifact, Side};

type Result<T> = std::result::Result<T, Reason>;
type Hash = [u8; 32];

const MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_ENTRIES: u64 = 200_000;
const MAX_PATH: usize = 4096;

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Format {
    Rpm,
    Deb,
    Arch,
    Apk,
}

impl Format {
    const fn code(self) -> &'static [u8] {
        match self {
            Self::Rpm => b"rpm",
            Self::Deb => b"deb",
            Self::Arch => b"arch",
            Self::Apk => b"apk",
        }
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
enum Class {
    Exact,
    ContainerOnly,
    Changed,
    Unknown,
}

/// Stable v1 reason codes. No untrusted strings are returned.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Exact,
    GzipMtime,
    SetChanged,
    IdentityChanged,
    MetadataChanged,
    TreeChanged,
    SignatureChanged,
    SideFileChanged,
    ContainerChanged,
    InvalidManifest,
    Incomparable,
    InventoryMismatch,
    InvalidIdentity,
    DuplicateKey,
    BindingMismatch,
    InputDrift,
    Unsupported,
    Malformed,
    Truncated,
    TrailingData,
    LimitBytes,
    LimitEntries,
    LimitPath,
    Isolation,
    Timeout,
    Cancelled,
    WorkerFailed,
}

/// Bounded result of one v1 diagnostic.
#[derive(Deserialize, Serialize)]
pub struct Report {
    schema: String,
    format: Option<Format>,
    profile: Option<String>,
    class: Class,
    reason: Reason,
    left: Option<Digests>,
    right: Option<Digests>,
}

#[derive(Deserialize, Serialize)]
struct Digests {
    original: String,
    container: String,
    metadata: String,
    tree: String,
}

impl Report {
    /// Return a sanitized failure without partial evidence.
    #[must_use]
    pub fn unknown(reason: Reason) -> Self {
        Self {
            schema: "ubs.package.diff/v1".into(),
            format: None,
            profile: None,
            class: Class::Unknown,
            reason,
            left: None,
            right: None,
        }
    }
}

struct Budget<'a> {
    remaining: &'a Cell<u64>,
    entries: u64,
    raw_remaining: u64,
}

impl Budget<'_> {
    fn bytes(&self, count: u64) -> Result<()> {
        charge(self.remaining, count)
    }

    fn entry(&mut self) -> Result<()> {
        self.entries = self.entries.checked_sub(1).ok_or(Reason::LimitEntries)?;
        Ok(())
    }
}

fn charge(remaining: &Cell<u64>, count: u64) -> Result<()> {
    remaining.set(
        remaining
            .get()
            .checked_sub(count)
            .ok_or(Reason::LimitBytes)?,
    );
    Ok(())
}

#[derive(Eq, Ord, PartialEq, PartialOrd)]
struct Identity {
    name: Vec<u8>,
    version: Vec<u8>,
    arch: Vec<u8>,
    source: bool,
}

struct View {
    identity: Identity,
    metadata: Hash,
    tree: Hash,
    signature: Option<Hash>,
    gzip_mtimes: Vec<u64>,
}

fn io(error: std_io::Error) -> Reason {
    match error.kind() {
        std_io::ErrorKind::UnexpectedEof => Reason::Truncated,
        _ => Reason::Malformed,
    }
}

// Archive paths are byte strings; normalize only spellings that have a single
// interpretation across installers. Callers still record the original bytes.
fn path(name: &[u8]) -> Result<&[u8]> {
    if name.len() > MAX_PATH {
        return Err(Reason::LimitPath);
    }
    let normalized = name.strip_prefix(b"./").unwrap_or(name);
    let normalized = normalized.strip_suffix(b"/").unwrap_or(normalized);
    if name
        .iter()
        .any(|byte| byte.is_ascii_control() || *byte == b'\\')
        || normalized
            .split(|byte| *byte == b'/')
            .any(|piece| matches!(piece, b"" | b"." | b".."))
    {
        return Err(Reason::Malformed);
    }
    Ok(normalized)
}

fn framed(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_be_bytes());
    hash.update(bytes);
}

/// Pin both inventories and apply the restricted FD-only parser sandbox.
///
/// This intentionally makes process-wide restrictions and is only for the
/// disposable `ubs-package-diff` child; never call it in a worker daemon.
#[must_use]
pub fn run(left: &std::path::Path, right: &std::path::Path) -> Report {
    compare(left, right).unwrap_or_else(Report::unknown)
}

fn compare(left: &std::path::Path, right: &std::path::Path) -> Result<Report> {
    sandbox::prepare()?;
    let descriptor_dir = input::descriptor_directory()?;
    let left = input::manifest(left, &descriptor_dir)?;
    let right = input::manifest(right, &descriptor_dir)?;
    if !left.comparable(&right) {
        return Err(Reason::Incomparable);
    }
    let mut budget = Budget {
        remaining: &Cell::new(left.expanded_bytes().min(right.expanded_bytes())),
        entries: left.entries().min(right.entries()),
        raw_remaining: MAX_BYTES,
    };
    let mut left = left.pin(&descriptor_dir, &mut budget)?;
    let mut right = right.pin(&descriptor_dir, &mut budget)?;
    drop(descriptor_dir);
    if left.same_directory(&right) {
        return Err(Reason::Incomparable);
    }
    sandbox::restrict()?;
    let l = inspect(&mut left, &mut budget)?;
    let r = inspect(&mut right, &mut budget)?;
    left.verify_pins()?;
    right.verify_pins()?;
    let (class, reason) = classify(&left, &right, &l, &r)?;
    Ok(Report {
        schema: "ubs.package.diff/v1".into(),
        format: Some(left.format),
        profile: Some(hex::encode(Sha256::digest(&left.profile))),
        class,
        reason,
        left: Some(aggregate(&left, &l)),
        right: Some(aggregate(&right, &r)),
    })
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Role {
    MainPackage,
    Package,
    SourcePackage,
    Signature,
    Auxiliary,
}

impl Role {
    const fn code(self) -> &'static [u8] {
        match self {
            Self::MainPackage => b"main_package",
            Self::Package => b"package",
            Self::SourcePackage => b"source_package",
            Self::Signature => b"signature",
            Self::Auxiliary => b"auxiliary",
        }
    }
}

struct Evidence {
    original: Hash,
    container: Hash,
    view: Option<View>,
    source_tree: Option<Hash>,
}

fn inspect(side: &mut Side, budget: &mut Budget<'_>) -> Result<BTreeMap<Vec<u8>, Evidence>> {
    let mut results = BTreeMap::new();
    let mut bound = BTreeSet::new();
    let mut names = Vec::new();
    for (name, artifact) in &side.files {
        let original = scan_raw(artifact, &[])?.0;
        if original != artifact.sha256 {
            return Err(Reason::BindingMismatch);
        }
        if side.format == Format::Deb && input::declaration(name) {
            names.push(name.as_slice());
        }
        if let Some(owner) = artifact.owner.as_deref() {
            bound.insert(owner.to_vec());
        }
    }
    // Declaration bindings cover exact distributed bytes. A build manifest
    // hash is verified above but is not itself an embedded package binding.
    let mut declarations = if side.format == Format::Deb {
        input::verify_declarations(&side.files, names, budget)?
    } else {
        input::Declarations::default()
    };
    bound.append(&mut declarations.bound);
    for (name, artifact) in &mut side.files {
        let mut view = if let Some(parser) = native_parser(side.format, name, artifact.role)? {
            Some(parser(&mut artifact.file, artifact.size, budget)?)
        } else {
            declarations.source_view(name, artifact)
        };
        if let Some(view) = &mut view {
            if view.identity.name.is_empty()
                || view.identity.version.is_empty()
                || view.identity.source != (artifact.role == Role::SourcePackage)
                || !view.identity.source
                    && !arch_matches(side.format, &side.arch, &view.identity.arch)
            {
                return Err(Reason::InvalidIdentity);
            }
            let source_name = match side.format {
                Format::Rpm => name.ends_with(b".src.rpm") || name.ends_with(b".nosrc.rpm"),
                Format::Arch => [
                    b".src.tar".as_slice(),
                    b".src.tar.gz",
                    b".src.tar.bz2",
                    b".src.tar.xz",
                    b".src.tar.zst",
                ]
                .iter()
                .any(|suffix| name.ends_with(suffix)),
                Format::Deb | Format::Apk => view.identity.source,
            };
            if source_name != view.identity.source {
                return Err(Reason::InvalidIdentity);
            }
            if bound.contains(name) {
                view.gzip_mtimes.clear();
            } else {
                eligible_mtimes(&artifact.file, artifact.size, &mut view.gzip_mtimes)?;
            }
        }
        let source_tree =
            if side.format == Format::Deb && artifact.role == Role::SourcePackage && view.is_none()
            {
                Some(deb::parse_source(
                    &mut artifact.file,
                    artifact.size,
                    budget,
                    name,
                )?)
            } else {
                None
            };
        let offsets = view
            .as_ref()
            .map_or(&[][..], |view| view.gzip_mtimes.as_slice());
        let container = if offsets.is_empty() {
            artifact.sha256
        } else {
            let (raw, container) = scan_raw(artifact, offsets)?;
            if raw != artifact.sha256 {
                return Err(Reason::InputDrift);
            }
            container
        };
        results.insert(
            name.clone(),
            Evidence {
                original: artifact.sha256,
                container,
                view,
                source_tree,
            },
        );
    }
    let mut identities = BTreeSet::new();
    for evidence in results.values() {
        if let Some(view) = &evidence.view
            && !identities.insert(&view.identity)
        {
            return Err(Reason::DuplicateKey);
        }
    }
    Ok(results)
}

type Parser = fn(&mut File, u64, &mut Budget<'_>) -> Result<View>;

fn native_parser(format: Format, name: &[u8], role: Role) -> Result<Option<Parser>> {
    let ends = |suffixes: &[&[u8]]| suffixes.iter().any(|ext| name.ends_with(ext));
    let package: Option<Parser> = match format {
        Format::Rpm if ends(&[b".rpm"]) => Some(rpm::parse),
        Format::Deb if ends(&[b".deb", b".udeb", b".ddeb"]) => Some(deb::parse),
        Format::Arch if arch::archive_name(name) => Some(arch::parse),
        Format::Apk if ends(&[b".apk"]) => Some(apk::parse),
        _ => None,
    };
    match (role, package) {
        (Role::MainPackage | Role::Package | Role::SourcePackage, Some(parser)) => Ok(Some(parser)),
        (Role::SourcePackage, None) if format == Format::Deb => Ok(None),
        (Role::Signature | Role::Auxiliary, None) => Ok(None),
        (Role::Signature | Role::Auxiliary, Some(_)) => Err(Reason::InvalidIdentity),
        _ => Err(Reason::Unsupported),
    }
}

fn arch_matches(format: Format, target: &[u8], package: &[u8]) -> bool {
    let (target, independent): (&[u8], &[u8]) = match format {
        Format::Rpm => (target, b"noarch"),
        Format::Deb => (
            std::str::from_utf8(target)
                .map_or(target, |arch| crate::core::debian_arch(arch).as_bytes()),
            b"all",
        ),
        Format::Arch => (target, b"any"),
        Format::Apk => (target, b"noarch"),
    };
    target == package || independent == package
}

fn scan_raw(artifact: &Artifact, offsets: &[u64]) -> Result<(Hash, Hash)> {
    let mut file = &artifact.file;
    file.rewind().map_err(io)?;
    let mut raw = Sha256::new();
    let mut projected = (!offsets.is_empty()).then(Sha256::new);
    let mut buffer = [0; 32 * 1024];
    let mut cursor = 0;
    let mut offsets = offsets.iter().copied().peekable();
    let mut active = None;
    while cursor < artifact.size {
        let count = (artifact.size - cursor).min(buffer.len() as u64) as usize;
        let bytes = &mut buffer[..count];
        file.read_exact(bytes).map_err(io)?;
        raw.update(&*bytes);
        if active.is_some() || offsets.peek().is_some() {
            let end = cursor + count as u64;
            while let Some(offset) = active.or_else(|| offsets.peek().copied()) {
                if offset >= end {
                    break;
                }
                if active.is_none() {
                    offsets.next();
                }
                let stop = offset.checked_add(4).ok_or(Reason::Malformed)?;
                if stop > artifact.size {
                    return Err(Reason::Malformed);
                }
                bytes[(offset.max(cursor) - cursor) as usize..(stop.min(end) - cursor) as usize]
                    .fill(0);
                active = (stop > end).then_some(offset);
                if active.is_some() {
                    break;
                }
            }
        }
        if let Some(projected) = &mut projected {
            projected.update(&*bytes);
        }
        cursor += count as u64;
    }
    let original = raw.finalize().into();
    Ok((
        original,
        projected.map_or(original, |hash| hash.finalize().into()),
    ))
}

fn eligible_mtimes(file: &File, size: u64, offsets: &mut Vec<u64>) -> Result<()> {
    offsets.sort_unstable();
    let mut last = 0;
    let mut keep = 0;
    for i in 0..offsets.len() {
        let offset = offsets[i];
        let start = offset.checked_sub(4).ok_or(Reason::Malformed)?;
        let end = offset.checked_add(4).ok_or(Reason::Malformed)?;
        if start < last || end > size {
            return Err(Reason::Malformed);
        }
        last = end;
        let mut header = [0; 4];
        file.read_exact_at(&mut header, start).map_err(io)?;
        if header[..3] != [0x1f, 0x8b, 8] {
            return Err(Reason::Malformed);
        }
        // FHCRC authenticates the MTIME within the gzip header itself.
        if header[3] & 2 == 0 {
            offsets[keep] = offset;
            keep += 1;
        }
    }
    offsets.truncate(keep);
    Ok(())
}

fn classify(
    left: &Side,
    right: &Side,
    l: &BTreeMap<Vec<u8>, Evidence>,
    r: &BTreeMap<Vec<u8>, Evidence>,
) -> Result<(Class, Reason)> {
    for (name, file) in &left.files {
        if file.role == Role::Signature
            && let Some(owner) = &file.owner
            && let Some(other) = right.files.get(name)
            && other.role == Role::Signature
            && other.owner == file.owner
            && l[name].original == r[name].original
            && l[owner].original != r[owner].original
        {
            return Err(Reason::BindingMismatch);
        }
    }
    if l.keys().ne(r.keys())
        || left
            .files
            .iter()
            .zip(&right.files)
            .any(|((_, a), (_, b))| a.role != b.role || a.owner != b.owner)
    {
        return Ok((Class::Changed, Reason::SetChanged));
    }
    if l.iter()
        .zip(r)
        .all(|((_, a), (_, b))| a.original == b.original)
    {
        return Ok((Class::Exact, Reason::Exact));
    }
    let mut facts = [false; 7];
    for ((name, a), (_, b)) in l.iter().zip(r) {
        let file = &left.files[name];
        facts[0] |= a.view.as_ref().map(|v| &v.identity) != b.view.as_ref().map(|v| &v.identity);
        facts[1] |= file.role == Role::Signature && a.original != b.original;
        facts[2] |= matches!(file.role, Role::Auxiliary | Role::SourcePackage)
            && a.view.is_none()
            && a.source_tree == b.source_tree
            && a.original != b.original;
        facts[3] |= a.source_tree != b.source_tree;
        if let (Some(a), Some(b)) = (&a.view, &b.view) {
            facts[3] |= a.tree != b.tree;
            facts[4] |= a.metadata != b.metadata;
            facts[5] |= a.signature != b.signature;
            facts[6] |= a.gzip_mtimes != b.gzip_mtimes;
        }
        facts[6] |= a.container != b.container;
    }
    let reasons = [
        Reason::IdentityChanged,
        Reason::SignatureChanged,
        Reason::SideFileChanged,
        Reason::TreeChanged,
        Reason::MetadataChanged,
        Reason::SignatureChanged,
        Reason::ContainerChanged,
    ];
    Ok(facts
        .into_iter()
        .zip(reasons)
        .find_map(|(yes, reason)| yes.then_some(reason))
        .map_or((Class::ContainerOnly, Reason::GzipMtime), |reason| {
            (Class::Changed, reason)
        }))
}

fn aggregate(side: &Side, evidence: &BTreeMap<Vec<u8>, Evidence>) -> Digests {
    let mut hashes = [b"original".as_slice(), b"container", b"metadata", b"tree"].map(|label| {
        let mut digest = Sha256::new();
        for value in [
            b"ubs.package.view/v1".as_slice(),
            side.format.code(),
            &side.profile,
            label,
        ] {
            framed(&mut digest, value);
        }
        digest
    });
    for (name, entry) in evidence {
        let artifact = &side.files[name];
        let view = entry.view.as_ref();
        for hash in &mut hashes {
            framed(hash, artifact.role.code());
            framed(hash, name);
            framed(hash, artifact.owner.as_deref().unwrap_or_default());
            if let Some(v) = view {
                hash.update([1, u8::from(v.identity.source)]);
                for id in [&v.identity.name, &v.identity.version, &v.identity.arch] {
                    framed(hash, id);
                }
            } else {
                hash.update([0]);
            }
        }
        framed(&mut hashes[0], &entry.original);
        framed(&mut hashes[1], &entry.container);
        framed(
            &mut hashes[2],
            view.map_or(&entry.original, |v| &v.metadata),
        );
        let tree = view.map(|v| &v.tree).or(entry.source_tree.as_ref());
        framed(&mut hashes[3], tree.map_or(&[][..], |hash| hash.as_slice()));
    }
    let [original, container, metadata, tree] = hashes.map(|hash| hex::encode(hash.finalize()));
    Digests {
        original,
        container,
        metadata,
        tree,
    }
}
