use std::collections::HashMap;
use std::ffi::CString;
use std::path::Path;
use std::ptr::{self, NonNull};

use crate::{DepId, DistType, Pool, SolvableId, StringId, SysError, copy_string, ffi, solv};

/// A repository owned by one pool. Removing it invalidates this handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RepoId {
    pool: u64,
    raw: ffi::Id,
    generation: u64,
}

/// A writable metadata store within a repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RepodataId {
    repo: RepoId,
    generation: u64,
}

#[derive(Default)]
pub(crate) struct RepositoryHandles {
    generation: u64,
    repos: HashMap<ffi::Id, u64>,
    repodata: HashMap<RepoId, HashMap<u64, ffi::Id>>,
}

impl RepositoryHandles {
    fn next(&mut self) -> u64 {
        self.generation = self
            .generation
            .checked_add(1)
            .expect("repository handle generation exhausted");
        self.generation
    }
}

/// The target of a metadata operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetadataEntry {
    Repository,
    Package(SolvableId),
}

/// A custom metadata key in the `ubs:` namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MetadataKey<'a>(&'a str);

impl<'a> MetadataKey<'a> {
    pub fn new(name: &'a str) -> Result<Self, SysError> {
        if !name
            .strip_prefix("ubs:")
            .is_some_and(|suffix| !suffix.is_empty())
        {
            return Err(SysError::InvalidMetadataKey);
        }
        if name.contains('\0') {
            // CString supplies the common error type, without allocating on the valid path.
            CString::new(name)?;
        }
        Ok(Self(name))
    }
}

/// Owned repository metadata. ID values still belong to their original pool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetadataValue {
    Str(String),
    Num(u64),
    Id(StringId),
    Checksum(Checksum),
}

/// Digest algorithm and exact-length bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Checksum {
    Md5([u8; 16]),
    Sha1([u8; 20]),
    Sha224([u8; 28]),
    Sha256([u8; 32]),
    Sha384([u8; 48]),
    Sha512([u8; 64]),
}

macro_rules! checksum_types {
    ($($variant:ident => $key:ident, $size:literal);+ $(;)?) => {
        impl Checksum {
            fn as_raw(&self) -> (ffi::Id, &[u8]) {
                match self {
                    $(Self::$variant(bytes) => (ffi::$key as ffi::Id, bytes),)+
                }
            }

            fn is_checksum(kind: ffi::Id) -> bool {
                matches!(kind as u32, $(ffi::$key)|+)
            }

            /// # Safety
            /// For recognized kinds, ptr must point to a digest of that kind.
            unsafe fn copy_from_raw(kind: ffi::Id, ptr: NonNull<u8>) -> Result<Self, SysError> {
                match kind as u32 {
                    $(
                        // SAFETY: libsolv returns exactly the digest length for this key type.
                        ffi::$key => Ok(Self::$variant(unsafe { ptr.cast::<[u8; $size]>().as_ptr().read() })),
                    )+
                    _ => Err(SysError::InvalidMetadataType),
                }
            }
        }
    };
}

checksum_types! {
    Md5 => REPOKEY_TYPE_MD5, 16;
    Sha1 => REPOKEY_TYPE_SHA1, 20;
    Sha224 => REPOKEY_TYPE_SHA224, 28;
    Sha256 => REPOKEY_TYPE_SHA256, 32;
    Sha384 => REPOKEY_TYPE_SHA384, 48;
    Sha512 => REPOKEY_TYPE_SHA512, 64;
}

/// Native package checksum fields, as populated by the importer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageChecksumKind {
    Checksum,
    PackageId,
    HeaderId,
}

/// The identifying strings of a package.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SolvableFields {
    pub name: StringId,
    pub arch: StringId,
    pub evr: StringId,
    pub vendor: Option<StringId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DependencyKind {
    Provides,
    Requires,
    Conflicts,
    Obsoletes,
    Recommends,
    Suggests,
    Supplements,
    Enhances,
}

impl DependencyKind {
    fn key(self) -> ffi::Id {
        (match self {
            Self::Provides => ffi::SOLVABLE_PROVIDES,
            Self::Requires => ffi::SOLVABLE_REQUIRES,
            Self::Conflicts => ffi::SOLVABLE_CONFLICTS,
            Self::Obsoletes => ffi::SOLVABLE_OBSOLETES,
            Self::Recommends => ffi::SOLVABLE_RECOMMENDS,
            Self::Suggests => ffi::SOLVABLE_SUGGESTS,
            Self::Supplements => ffi::SOLVABLE_SUPPLEMENTS,
            Self::Enhances => ffi::SOLVABLE_ENHANCES,
        }) as ffi::Id
    }
}

/// Requested package-header options. Non-RPM importers already omit file lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PackageHeaderOptions {
    pub pkgid: bool,
    pub hdrid: bool,
    pub no_filelist: bool,
    pub no_rpmlib_reqs: bool,
}

impl PackageHeaderOptions {
    fn flags(self, dist_type: DistType) -> Result<i32, SysError> {
        let mut flags = 0;
        if self.pkgid {
            flags |= match dist_type {
                DistType::Rpm => ffi::RPM_ADD_WITH_PKGID,
                DistType::Deb => ffi::DEBS_ADD_WITH_PKGID,
                DistType::Arch => ffi::ARCH_ADD_WITH_PKGID,
                DistType::Apk => ffi::APK_ADD_WITH_PKGID,
            };
        }
        if self.hdrid {
            flags |= match dist_type {
                DistType::Rpm => ffi::RPM_ADD_WITH_HDRID,
                DistType::Apk => ffi::APK_ADD_WITH_HDRID,
                _ => {
                    return Err(SysError::UnsupportedHeaderOption {
                        option: "hdrid",
                        dist_type,
                    });
                }
            };
        }
        if self.no_filelist && dist_type == DistType::Rpm {
            flags |= ffi::RPM_ADD_NO_FILELIST;
        }
        if self.no_rpmlib_reqs {
            if dist_type != DistType::Rpm {
                return Err(SysError::UnsupportedHeaderOption {
                    option: "no_rpmlib_reqs",
                    dist_type,
                });
            }
            flags |= ffi::RPM_ADD_NO_RPMLIBREQS;
        }
        Ok(flags as i32)
    }
}

impl Pool {
    pub fn add_repo(&mut self, name: &str) -> Result<RepoId, SysError> {
        let name = CString::new(name)?;
        self.invalidate_whatprovides();
        // SAFETY: the pool is live and libsolv copies the NUL-terminated name.
        let raw = unsafe { ffi::repo_create(self.raw(), name.as_ptr()) };
        let repo = NonNull::new(raw).ok_or_else(|| self.native_error("create repository"))?;
        // SAFETY: libsolv returned a live repository.
        let raw = unsafe { (*repo.as_ptr()).repoid };
        let generation = self.repository_handles.next();
        self.repository_handles.repos.insert(raw, generation);
        Ok(RepoId {
            pool: self.identity(),
            raw,
            generation,
        })
    }

    pub fn remove_repo(&mut self, id: RepoId) -> Result<(), SysError> {
        let repo = self.checked_repo(id)?;
        self.before_solvable_change();
        for package in Self::repo_range(repo) {
            if self.package_belongs_to(package, repo) {
                self.unregister_solvable(package);
            }
        }
        self.repository_handles.repodata.remove(&id);
        self.repository_handles.repos.remove(&id.raw);
        // SAFETY: this is a live repository from this pool; all Rust handles are now invalid.
        unsafe { ffi::repo_free(repo.as_ptr(), 1) };
        Ok(())
    }

    pub fn add_repodata(&mut self, id: RepoId) -> Result<RepodataId, SysError> {
        let repo = self.checked_repo(id)?;
        // SAFETY: the checked repository is live; flags 0 create a dedicated store.
        let data = unsafe { ffi::repo_add_repodata(repo.as_ptr(), 0) };
        let data = NonNull::new(data).ok_or_else(|| self.native_error("create repodata"))?;
        // SAFETY: the returned repodata belongs to the validated repository.
        let raw = unsafe { (*data.as_ptr()).repodataid };
        let generation = self.repository_handles.next();
        self.repository_handles
            .repodata
            .entry(id)
            .or_default()
            .insert(generation, raw);
        Ok(RepodataId {
            repo: id,
            generation,
        })
    }

    pub fn remove_repodata(&mut self, id: RepodataId) -> Result<(), SysError> {
        let data = self.checked_repodata(id)?;
        // SAFETY: this store is live and was checked by identity.
        let raw = unsafe { (*data.as_ptr()).repodataid };
        let entries = self
            .repository_handles
            .repodata
            .get_mut(&id.repo)
            .ok_or(SysError::InvalidId { kind: "repodata" })?;
        entries.remove(&id.generation);
        for entry in entries.values_mut().filter(|entry| **entry > raw) {
            *entry -= 1;
        }
        // SAFETY: this store is live and now no registered handle uses the removed index.
        unsafe { ffi::repodata_free(data.as_ptr()) };
        Ok(())
    }

    pub fn internalize_repo(&mut self, id: RepoId) -> Result<(), SysError> {
        let repo = self.checked_repo(id)?;
        // SAFETY: this repository is live and exclusively accessed.
        unsafe { ffi::repo_internalize(repo.as_ptr()) };
        Ok(())
    }

    pub fn internalize_repodata(&mut self, id: RepodataId) -> Result<(), SysError> {
        let data = self.checked_repodata(id)?;
        // SAFETY: this store is live and exclusively accessed.
        unsafe { ffi::repodata_internalize(data.as_ptr()) };
        Ok(())
    }

    pub fn repo_solvable_count(&self, id: RepoId) -> Result<usize, SysError> {
        let repo = self.checked_repo(id)?;
        // SAFETY: the validated repository has a nonnegative package count.
        Ok(unsafe { (*repo.as_ptr()).nsolvables } as usize)
    }

    pub fn repo_solvables(&self, id: RepoId) -> Result<Vec<SolvableId>, SysError> {
        let repo = self.checked_repo(id)?;
        Self::repo_range(repo)
            .filter(|&raw| self.package_belongs_to(raw, repo))
            .map(|raw| self.solvable_id(raw))
            .collect()
    }

    pub fn solvable_repo(&self, id: SolvableId) -> Result<RepoId, SysError> {
        let (_, _, repo) = self.checked_package(id)?;
        // SAFETY: the validated package's owning repo is live.
        let raw = unsafe { (*repo.as_ptr()).repoid };
        let generation = *self
            .repository_handles
            .repos
            .get(&raw)
            .ok_or(SysError::InvalidId { kind: "repository" })?;
        Ok(RepoId {
            pool: self.identity(),
            raw,
            generation,
        })
    }

    pub fn add_solvable(
        &mut self,
        id: RepoId,
        fields: SolvableFields,
    ) -> Result<SolvableId, SysError> {
        let repo = self.checked_repo(id)?;
        let name = self.checked_string(fields.name)?;
        let arch = self.checked_string(fields.arch)?;
        let evr = self.checked_string(fields.evr)?;
        let vendor = fields
            .vendor
            .map(|id| self.checked_string(id))
            .transpose()?
            .unwrap_or(0);
        self.before_solvable_change();
        // SAFETY: the validated repository is exclusively accessed.
        let raw = unsafe { ffi::repo_add_solvable(repo.as_ptr()) };
        // SAFETY: the returned ID is a newly allocated slot in this pool.
        let package = unsafe { ffi::pool_id2solvable(self.raw(), raw) };
        // SAFETY: the slot is live and all fields are validated IDs from this pool.
        unsafe {
            let package = &mut *package;
            package.name = name;
            package.arch = arch;
            package.evr = evr;
            package.vendor = vendor;
        }
        Ok(self.register_solvable(raw))
    }

    pub fn solvable_fields(&self, id: SolvableId) -> Result<SolvableFields, SysError> {
        let (_, package, _) = self.checked_package(id)?;
        // SAFETY: this is a live slot; copy only scalar IDs before the next pool access.
        let (name, arch, evr, vendor) = unsafe {
            let s = package.as_ref();
            (s.name, s.arch, s.evr, s.vendor)
        };
        Ok(SolvableFields {
            name: self.string_id(name)?,
            arch: self.string_id(arch)?,
            evr: self.string_id(evr)?,
            vendor: (vendor != 0).then(|| self.string_id(vendor)).transpose()?,
        })
    }

    pub fn add_dependency(
        &mut self,
        id: SolvableId,
        kind: DependencyKind,
        dep: DepId,
    ) -> Result<(), SysError> {
        let (_, package, _) = self.checked_package(id)?;
        let dep = self.checked_dep(dep)?;
        if Self::is_dep_marker(dep) {
            return Err(SysError::InvalidId { kind: "dependency" });
        }
        self.invalidate_whatprovides();
        // SAFETY: the solvable is live; the dependency and key are valid for this pool.
        unsafe { ffi::solvable_add_deparray(package.as_ptr(), kind.key(), dep, 0) };
        Ok(())
    }

    pub fn dependencies(
        &self,
        id: SolvableId,
        kind: DependencyKind,
    ) -> Result<Vec<DepId>, SysError> {
        let (_, package, _) = self.checked_package(id)?;
        let mut queue = DepQueue::new();
        // SAFETY: both the validated solvable and the initialized output queue are live.
        unsafe { ffi::solvable_lookup_deparray(package.as_ptr(), kind.key(), &mut queue.0, 0) };
        if queue.0.count == 0 {
            return Ok(Vec::new());
        }
        // SAFETY: the queue owns count initialized IDs and cannot be mutated during iteration.
        let values =
            unsafe { std::slice::from_raw_parts(queue.0.elements, queue.0.count as usize) };
        values
            .iter()
            .copied()
            .filter(|value| !Self::is_dep_marker(*value))
            .map(|raw| self.dep_id(raw))
            .collect()
    }

    pub fn set_metadata(
        &mut self,
        id: RepodataId,
        entry: MetadataEntry,
        key: MetadataKey<'_>,
        value: &MetadataValue,
    ) -> Result<(), SysError> {
        let data = self.checked_repodata(id)?;
        let repo = self.checked_repo(id.repo)?;
        let entry = self.metadata_entry(repo, entry)?;
        let key = CString::new(key.0)?;
        let key_id = |pool: &Self| {
            // SAFETY: key is NUL-terminated and libsolv copies it to its live string table.
            unsafe { ffi::pool_str2id(pool.raw(), key.as_ptr(), 1) }
        };
        match value {
            MetadataValue::Str(value) => {
                let value = CString::new(value.as_str())?;
                let key = key_id(self);
                // SAFETY: this store owns the entry and the string is copied by libsolv.
                unsafe { ffi::repodata_set_str(data.as_ptr(), entry, key, value.as_ptr()) };
            }
            MetadataValue::Num(value) => {
                let key = key_id(self);
                // SAFETY: the store, entry and key have all been validated.
                unsafe { ffi::repodata_set_num(data.as_ptr(), entry, key, *value) };
            }
            MetadataValue::Id(value) => {
                let value = self.checked_string(*value)?;
                let key = key_id(self);
                // SAFETY: value and key belong to this pool and the entry belongs to this store.
                unsafe { ffi::repodata_set_id(data.as_ptr(), entry, key, value) };
            }
            MetadataValue::Checksum(value) => {
                let key = key_id(self);
                let (kind, bytes) = value.as_raw();
                // SAFETY: the store owns the entry and bytes has the exact length for kind.
                unsafe {
                    ffi::repodata_set_bin_checksum(data.as_ptr(), entry, key, kind, bytes.as_ptr())
                };
            }
        }
        Ok(())
    }

    pub fn metadata(
        &self,
        id: RepoId,
        entry: MetadataEntry,
        key: MetadataKey<'_>,
    ) -> Result<Option<MetadataValue>, SysError> {
        let repo = self.checked_repo(id)?;
        let entry = self.metadata_entry(repo, entry)?;
        let key = CString::new(key.0)?;
        if !Self::has_repodata(repo) {
            return Ok(None);
        }
        // SAFETY: the NUL-terminated key and the pool are live; do not intern missing keys.
        let key = unsafe { ffi::pool_str2id(self.raw(), key.as_ptr(), 0) };
        if key == 0 {
            return Ok(None);
        }
        // SAFETY: the validated entry and key belong to this repository's pool.
        let kind = unsafe { ffi::repo_lookup_type(repo.as_ptr(), entry, key) };
        let value = match kind as u32 {
            0 | ffi::REPOKEY_TYPE_DELETED => return Ok(None),
            ffi::REPOKEY_TYPE_STR => {
                // SAFETY: the entry has this string-valued key.
                let value = unsafe { ffi::repo_lookup_str(repo.as_ptr(), entry, key) };
                if value.is_null() {
                    return Err(SysError::InvalidMetadataType);
                }
                // SAFETY: libsolv returned a live NUL-terminated string; copy it immediately.
                MetadataValue::Str(unsafe { copy_string(value) }?)
            }
            ffi::REPOKEY_TYPE_NUM | ffi::REPOKEY_TYPE_CONSTANT => {
                // SAFETY: the entry has a numeric value; do not reserve any numeric sentinel.
                MetadataValue::Num(unsafe { ffi::repo_lookup_num(repo.as_ptr(), entry, key, 0) })
            }
            ffi::REPOKEY_TYPE_ID | ffi::REPOKEY_TYPE_CONSTANTID => {
                // SAFETY: the entry has an ID value, which is additionally checked on conversion.
                let value = unsafe { ffi::repo_lookup_id(repo.as_ptr(), entry, key) };
                MetadataValue::Id(self.string_id(value)?)
            }
            _ if Checksum::is_checksum(kind) => MetadataValue::Checksum(
                Self::lookup_checksum(repo, entry, key)?.ok_or(SysError::InvalidMetadataType)?,
            ),
            _ => return Err(SysError::InvalidMetadataType),
        };
        Ok(Some(value))
    }

    pub fn package_checksum(
        &self,
        id: SolvableId,
        kind: PackageChecksumKind,
    ) -> Result<Option<Checksum>, SysError> {
        let (raw, _, repo) = self.checked_package(id)?;
        let key = match kind {
            PackageChecksumKind::Checksum => ffi::SOLVABLE_CHECKSUM,
            PackageChecksumKind::PackageId => ffi::SOLVABLE_PKGID,
            PackageChecksumKind::HeaderId => ffi::SOLVABLE_HDRID,
        };
        Self::lookup_checksum(repo, raw, key as ffi::Id)
    }

    pub fn package_location(&self, id: SolvableId) -> Result<Option<String>, SysError> {
        let (_, package, repo) = self.checked_package(id)?;
        if !Self::has_repodata(repo) {
            return Ok(None);
        }
        // SAFETY: the package is live; a null media-number output is supported.
        let value = unsafe { ffi::solvable_lookup_location(package.as_ptr(), ptr::null_mut()) };
        if value.is_null() {
            return Ok(None);
        }
        // SAFETY: libsolv returned a live NUL-terminated string; copy before any other native call.
        Ok(Some(unsafe { copy_string(value) }?))
    }

    pub fn package_source_name(&self, id: SolvableId) -> Result<Option<String>, SysError> {
        let (raw, package, repo) = self.checked_package(id)?;
        if !Self::has_repodata(repo) {
            return Ok(None);
        }
        let key = ffi::SOLVABLE_SOURCENAME as ffi::Id;
        // SAFETY: the package is live and this key is a predefined string-table ID.
        let kind = unsafe { ffi::repo_lookup_type(repo.as_ptr(), raw, key) };
        match kind as u32 {
            ffi::REPOKEY_TYPE_VOID => {
                // SAFETY: void source-name metadata denotes the package's own name.
                let name = unsafe { package.as_ref().name };
                self.string(self.string_id(name)?).map(Some)
            }
            ffi::REPOKEY_TYPE_ID | ffi::REPOKEY_TYPE_CONSTANTID => {
                // SAFETY: both the package entry and repository are live.
                let name = unsafe { ffi::repo_lookup_id(repo.as_ptr(), raw, key) };
                self.string(self.string_id(name)?).map(Some)
            }
            _ => Ok(None),
        }
    }

    /// Load a fresh repository. Neither malformed input nor a native read failure
    /// leaves a partially loaded repository accessible.
    pub fn read_solv(&mut self, name: &str, bytes: &[u8]) -> Result<RepoId, SysError> {
        let expected = solv::preflight(bytes)?;
        let id = self.add_repo(name)?;
        let repo = self.checked_repo(id)?;
        self.before_solvable_change();
        if let Err(error) = solv::read(self, repo, bytes) {
            self.remove_repo(id)?;
            return Err(error);
        }
        let packages = Self::repo_range(repo);
        if self.repo_solvable_count(id)? != expected
            || packages.len() != expected
            || !packages
                .clone()
                .all(|raw| self.package_has_identity(raw, repo))
        {
            self.remove_repo(id)?;
            return Err(SysError::InvalidSolv {
                reason: "missing package identity or count mismatch",
            });
        }
        for raw in packages {
            self.register_solvable(raw);
        }
        Ok(id)
    }

    /// Serialize the internalized data in a repository.
    pub fn write_solv(&self, id: RepoId) -> Result<Vec<u8>, SysError> {
        solv::write(self, self.checked_repo(id)?)
    }

    /// Import one package according to the pool's fixed distribution type.
    pub fn read_package_header(
        &mut self,
        id: RepoId,
        path: &Path,
        options: PackageHeaderOptions,
    ) -> Result<SolvableId, SysError> {
        let repo = self.checked_repo(id)?;
        let path_c = CString::new(path.as_os_str().as_encoded_bytes())?;
        let format = self.dist_type();
        let flags = options.flags(format)?;
        // The native path readers can block on a FIFO or parse a device. Require a regular file;
        // callers must keep the path stable for the duration of the native open and read.
        if !std::fs::metadata(path)?.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "package header path is not a regular file",
            )
            .into());
        }
        // SAFETY: this is a live repository; the count marks existing stores for rollback.
        let previous_stores = unsafe { repo.as_ref().nrepodata };
        self.before_solvable_change();
        let importer = match format {
            DistType::Rpm => ffi::repo_add_rpm,
            DistType::Deb => ffi::repo_add_deb,
            DistType::Arch => ffi::repo_add_arch_pkg,
            DistType::Apk => ffi::repo_add_apk_pkg,
        };
        // SAFETY: the repository is exclusively accessed; path_c is a live C string for the call.
        let raw = unsafe { importer(repo.as_ptr(), path_c.as_ptr(), flags) };
        if raw > 0 {
            if self.package_has_identity(raw, repo) {
                return Ok(self.register_solvable(raw));
            }
            // SAFETY: this slot belongs to the checked repo and has not been exposed to Rust.
            unsafe { ffi::repo_free_solvable(repo.as_ptr(), raw, 1) };
        }
        // SAFETY: the checked repository is live and native importers only append stores.
        let stores = unsafe { repo.as_ref().nrepodata };
        for index in (previous_stores.max(1)..stores).rev() {
            // SAFETY: index names a store just appended by the failed native import.
            let data = unsafe { ffi::repo_id2repodata(repo.as_ptr(), index) };
            // SAFETY: append-only stores are live and no Rust handle refers to them.
            unsafe { ffi::repodata_free(data) };
        }
        if raw > 0 {
            return Err(SysError::Native {
                operation: "read package header",
                message: format!("{}: missing package identity", path.display()),
            });
        }
        Err(self.native_error("read package header"))
    }

    fn checked_repo(&self, id: RepoId) -> Result<NonNull<ffi::Repo>, SysError> {
        let invalid = SysError::InvalidId { kind: "repository" };
        if id.pool != self.identity()
            || self.repository_handles.repos.get(&id.raw) != Some(&id.generation)
        {
            return Err(invalid);
        }
        // SAFETY: registration proves id.raw is a positive repository index in this pool.
        NonNull::new(unsafe { ffi::pool_id2repo(self.raw(), id.raw) }).ok_or(invalid)
    }

    fn checked_repodata(&self, id: RepodataId) -> Result<NonNull<ffi::Repodata>, SysError> {
        let repo = self.checked_repo(id.repo)?;
        let invalid = SysError::InvalidId { kind: "repodata" };
        let raw = self
            .repository_handles
            .repodata
            .get(&id.repo)
            .and_then(|entries| entries.get(&id.generation))
            .copied()
            .ok_or(invalid)?;
        // SAFETY: registration proves the index points at a live store in this repository.
        NonNull::new(unsafe { ffi::repo_id2repodata(repo.as_ptr(), raw) })
            .ok_or(SysError::InvalidId { kind: "repodata" })
    }

    fn checked_package(
        &self,
        id: SolvableId,
    ) -> Result<(ffi::Id, NonNull<ffi::Solvable>, NonNull<ffi::Repo>), SysError> {
        let raw = self.checked_solvable(id)?;
        // SAFETY: the checked ID is in bounds for this pool's solvable array.
        let package = unsafe { ffi::pool_id2solvable(self.raw(), raw) };
        // SAFETY: package is a live slot; the system solvable has a null repo.
        let repo = unsafe { (*package).repo };
        let repo = NonNull::new(repo).ok_or(SysError::InvalidId { kind: "package" })?;
        // SAFETY: pool_id2solvable returned a pointer to the live slot.
        Ok((raw, unsafe { NonNull::new_unchecked(package) }, repo))
    }

    fn repo_range(repo: NonNull<ffi::Repo>) -> std::ops::Range<ffi::Id> {
        // SAFETY: repo is a live repository held by this pool.
        let repo = unsafe { repo.as_ref() };
        repo.start..repo.end
    }

    fn package_belongs_to(&self, raw: ffi::Id, repo: NonNull<ffi::Repo>) -> bool {
        // SAFETY: callers iterate native repo bounds, which lie inside the pool's solvable array.
        let package = unsafe { ffi::pool_id2solvable(self.raw(), raw) };
        // SAFETY: the slot is live, but may belong to another repo or be vacant.
        unsafe { (*package).repo == repo.as_ptr() }
    }

    fn package_has_identity(&self, raw: ffi::Id, repo: NonNull<ffi::Repo>) -> bool {
        // SAFETY: raw was just returned or populated by a successful native import.
        let package = unsafe { ffi::pool_id2solvable(self.raw(), raw) };
        // SAFETY: even a vacant initialized slot may be read, but is not a valid package.
        let package = unsafe { &*package };
        package.repo == repo.as_ptr()
            && [package.name, package.arch, package.evr]
                .into_iter()
                .all(|id| self.string_id(id).is_ok())
    }

    fn metadata_entry(
        &self,
        repo: NonNull<ffi::Repo>,
        entry: MetadataEntry,
    ) -> Result<ffi::Id, SysError> {
        match entry {
            MetadataEntry::Repository => Ok(ffi::SOLVID_META),
            MetadataEntry::Package(id) => {
                let (raw, _, owner) = self.checked_package(id)?;
                if repo != owner {
                    return Err(SysError::InvalidId {
                        kind: "package in repository",
                    });
                }
                Ok(raw)
            }
        }
    }

    fn is_dep_marker(raw: ffi::Id) -> bool {
        matches!(
            raw as u32,
            ffi::SOLVABLE_PREREQMARKER | ffi::SOLVABLE_FILEMARKER
        )
    }

    fn has_repodata(repo: NonNull<ffi::Repo>) -> bool {
        // SAFETY: repo is a live repository owned by this pool. Real repodata
        // slots start at index 1; avoiding lookup when nrepodata == 0 also avoids
        // libsolv's `repo->repodata + (-1)` null pointer offset under UBSan.
        unsafe { repo.as_ref().nrepodata > 1 }
    }

    fn lookup_checksum(
        repo: NonNull<ffi::Repo>,
        entry: ffi::Id,
        key: ffi::Id,
    ) -> Result<Option<Checksum>, SysError> {
        if !Self::has_repodata(repo) {
            return Ok(None);
        }
        let mut kind = 0;
        // SAFETY: caller supplies a live repository and a validated entry/key.
        let ptr = unsafe { ffi::repo_lookup_bin_checksum(repo.as_ptr(), entry, key, &mut kind) };
        let Some(ptr) = NonNull::new(ptr.cast_mut()) else {
            return Ok(None);
        };
        // SAFETY: libsolv returns a live byte buffer of the size indicated by kind.
        Ok(Some(unsafe { Checksum::copy_from_raw(kind, ptr) }?))
    }
}

struct DepQueue(ffi::Queue);

impl DepQueue {
    fn new() -> Self {
        let mut queue = std::mem::MaybeUninit::uninit();
        // SAFETY: queue_init initializes the Queue at the provided writable address.
        unsafe { ffi::queue_init(queue.as_mut_ptr()) };
        // SAFETY: libsolv has initialized the queue.
        Self(unsafe { queue.assume_init() })
    }
}

impl Drop for DepQueue {
    fn drop(&mut self) {
        // SAFETY: the queue is initialized and has not already been freed.
        unsafe { ffi::queue_free(&mut self.0) };
    }
}
