use std::cell::{Cell, UnsafeCell};
use std::cmp::Ordering;
use std::ffi::{CStr, CString, c_int};
use std::marker::PhantomData;
use std::num::NonZeroU64;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use crate::repository::RepositoryHandles;
use crate::{SysError, copy_string, ffi};

static NEXT_POOL_ID: AtomicU64 = AtomicU64::new(1);
const RELATION_BIT: ffi::Id = i32::MIN;
const SYSTEM_SOLVABLE: ffi::Id = ffi::SYSTEMSOLVABLE as ffi::Id;

/// The package manager rules used for a pool's lifetime.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum DistType {
    Rpm,
    Deb,
    Arch,
    Apk,
}

impl DistType {
    fn native(self) -> c_int {
        (match self {
            Self::Rpm => ffi::DISTTYPE_RPM,
            Self::Deb => ffi::DISTTYPE_DEB,
            Self::Arch => ffi::DISTTYPE_ARCH,
            Self::Apk => ffi::DISTTYPE_APK,
        }) as c_int
    }
}

/// An interned string in a particular pool.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct StringId {
    raw: ffi::Id,
    pool: u64,
}

/// An interned dependency (a name or a relation) in a particular pool.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct DepId {
    raw: ffi::Id,
    pool: u64,
}

impl From<StringId> for DepId {
    fn from(id: StringId) -> Self {
        Self {
            raw: id.raw,
            pool: id.pool,
        }
    }
}

/// A solvable in a particular pool. An ID expires when the solvable is removed.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct SolvableId {
    raw: ffi::Id,
    pool: u64,
    generation: NonZeroU64,
}

/// A libsolv relation operator.
///
/// Operators unknown to this wrapper are preserved when decoding dependencies.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct RelOp(c_int);

impl RelOp {
    pub const GT: Self = Self(ffi::REL_GT as c_int);
    pub const EQ: Self = Self(ffi::REL_EQ as c_int);
    pub const LT: Self = Self(ffi::REL_LT as c_int);
    pub const GE: Self = Self(Self::GT.0 | Self::EQ.0);
    pub const LE: Self = Self(Self::LT.0 | Self::EQ.0);
    pub const NE: Self = Self(Self::LT.0 | Self::GT.0);
    pub const ANY_VERSION: Self = Self(Self::LT.0 | Self::EQ.0 | Self::GT.0);
    pub const AND: Self = Self(ffi::REL_AND as c_int);
    pub const OR: Self = Self(ffi::REL_OR as c_int);
    pub const WITH: Self = Self(ffi::REL_WITH as c_int);
    pub const WITHOUT: Self = Self(ffi::REL_WITHOUT as c_int);
    pub const NAMESPACE: Self = Self(ffi::REL_NAMESPACE as c_int);
    pub const ARCH: Self = Self(ffi::REL_ARCH as c_int);
    pub const FILE_CONFLICT: Self = Self(ffi::REL_FILECONFLICT as c_int);
    pub const IF: Self = Self(ffi::REL_COND as c_int);
    pub const COMPAT: Self = Self(ffi::REL_COMPAT as c_int);
    pub const KIND: Self = Self(ffi::REL_KIND as c_int);
    pub const MULTIARCH: Self = Self(ffi::REL_MULTIARCH as c_int);
    pub const ELSE: Self = Self(ffi::REL_ELSE as c_int);
    pub const ERROR: Self = Self(ffi::REL_ERROR as c_int);
    pub const UNLESS: Self = Self(ffi::REL_UNLESS as c_int);
    pub const CONDA: Self = Self(ffi::REL_CONDA as c_int);
}

/// One node of a dependency expression. Resolve child IDs to traverse the expression.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Dep {
    Name(StringId),
    /// `None` denotes a native null operand, such as a wildcard name in an
    /// architecture filter.
    Rel {
        op: RelOp,
        lhs: Option<DepId>,
        rhs: Option<DepId>,
    },
}

/// The owner of a libsolv package universe.
///
/// ```compile_fail
/// fn needs_sync<T: Sync>() {}
/// needs_sync::<ubs_libsolv_sys::Pool>();
/// ```
pub struct Pool {
    raw: NonNull<ffi::Pool>,
    identity: u64,
    dist_type: DistType,
    considered: Option<Considered>,
    solvables: SolvableHandles,
    pub(crate) repository_handles: RepositoryHandles,
    not_sync: PhantomData<Cell<()>>,
}

// SAFETY: Pool uniquely owns the native allocations and has no callbacks or
// thread-local native state. Moving it transfers that ownership; it is not Sync.
unsafe impl Send for Pool {}

impl Pool {
    /// Creates a pool with fixed distribution semantics.
    pub fn new(dist_type: DistType) -> Result<Self, SysError> {
        let identity = NEXT_POOL_ID
            .try_update(AtomicOrdering::Relaxed, AtomicOrdering::Relaxed, |next| {
                next.checked_add(1)
            })
            .map_err(|_| SysError::PoolIdentityExhausted)?;
        // SAFETY: pool_create takes no inputs and returns a new owned pool.
        let raw = NonNull::new(unsafe { ffi::pool_create() }).ok_or_else(|| SysError::Native {
            operation: "create a pool",
            message: "null pool".into(),
        })?;
        let pool = Self {
            raw,
            identity,
            dist_type,
            considered: None,
            solvables: SolvableHandles::new(),
            repository_handles: RepositoryHandles::default(),
            not_sync: PhantomData,
        };
        // SAFETY: The fresh native pool is live and exclusively owned.
        let previous = unsafe { ffi::pool_setdisttype(pool.raw(), dist_type.native()) };
        if previous < 0 {
            return Err(SysError::Native {
                operation: "set distribution semantics",
                message: format!("unsupported distribution {dist_type:?}"),
            });
        }
        Ok(pool)
    }

    pub fn dist_type(&self) -> DistType {
        self.dist_type
    }

    /// Compares complete epoch-version-release strings using the pool's rules.
    pub fn evrcmp(&self, lhs: &str, rhs: &str) -> Result<Ordering, SysError> {
        let lhs = CString::new(lhs)?;
        let rhs = CString::new(rhs)?;
        // SAFETY: The pool and both C strings are live for the call.
        let result = unsafe {
            ffi::pool_evrcmp_str(
                self.raw(),
                lhs.as_ptr(),
                rhs.as_ptr(),
                ffi::EVRCMP_COMPARE as c_int,
            )
        };
        Ok(result.cmp(&0))
    }

    /// Returns the ID for a string, interning it if it is not already present.
    pub fn intern_string(&mut self, value: &str) -> Result<StringId, SysError> {
        let value = CString::new(value)?;
        // SAFETY: The native pool and NUL-terminated input are live for the call.
        let raw = unsafe { ffi::pool_str2id(self.raw(), value.as_ptr(), 1) };
        self.string_id(raw)
    }

    /// Returns the existing ID for a string without interning it.
    pub fn lookup_string(&self, value: &str) -> Result<Option<StringId>, SysError> {
        let value = CString::new(value)?;
        // SAFETY: The native pool and NUL-terminated input are live for the call.
        let raw = unsafe { ffi::pool_str2id(self.raw(), value.as_ptr(), 0) };
        (raw != 0).then(|| self.string_id(raw)).transpose()
    }

    /// Returns an owned copy of an interned string.
    pub fn string(&self, id: StringId) -> Result<String, SysError> {
        let raw = self.checked_string(id)?;
        // SAFETY: The string ID was validated against this live pool.
        let value = unsafe { ffi::pool_id2str(self.raw(), raw) };
        // SAFETY: libsolv returns a valid C string for a live string ID. No
        // intervening native call can change its storage before it is copied.
        unsafe { copy_string(value) }
    }

    /// Parses a dependency in libsolv testcase syntax.
    pub fn parse_dep(&mut self, value: &str) -> Result<DepId, SysError> {
        let input = CString::new(value)?;
        // SAFETY: The native pool and NUL-terminated input are live for the call.
        let raw = unsafe { ffi::testcase_str2dep(self.raw(), input.as_ptr()) };
        if raw == 0 {
            return Err(SysError::InvalidDependency(value.to_owned()));
        }
        self.dep_id(raw)
    }

    /// Formats an expression in libsolv testcase syntax.
    pub fn format_dep(&self, id: DepId) -> Result<String, SysError> {
        let raw = self.checked_dep(id)?;
        // SAFETY: The dependency ID was validated against this live pool.
        let value = unsafe { ffi::testcase_dep2str(self.raw(), raw) };
        // SAFETY: libsolv returns a valid C string for the ID; copy it before
        // any other native call can reuse its temporary space.
        unsafe { copy_string(value) }
    }

    /// Decodes one dependency node, without taking a reference into libsolv.
    pub fn dependency(&self, id: DepId) -> Result<Dep, SysError> {
        let raw = self.checked_dep(id)?;
        let Some(index) = relation_index(raw) else {
            return self.string_id(raw).map(Dep::Name);
        };
        // SAFETY: The pool is live and the relation table is allocated.
        let relations = unsafe { (*self.raw()).rels };
        // SAFETY: The index was validated against the table's current length.
        // Copy the record without borrowing any of its native storage.
        let ffi::Reldep { name, evr, flags } =
            unsafe { relations.wrapping_add(index as usize).read() };
        Ok(Dep::Rel {
            op: RelOp(flags),
            lhs: (name != 0).then(|| self.dep_id(name)).transpose()?,
            rhs: (evr != 0).then(|| self.dep_id(evr)).transpose()?,
        })
    }

    /// Replaces the package allowlist for the provider index. `None` removes the
    /// filter, while `Some(&[])` selects no packages. Packages added later are
    /// not selected until the allowlist is replaced.
    ///
    /// Rebuild the provider index after changing the allowlist.
    pub fn set_considered(&mut self, ids: Option<&[SolvableId]>) -> Result<(), SysError> {
        let considered = if let Some(ids) = ids {
            let mut map = Considered::new(self.solvable_count());
            for id in ids {
                let raw = self.checked_solvable(*id)?;
                map.set(raw);
            }
            Some(map)
        } else {
            None
        };
        self.before_solvable_change();
        self.considered = considered;
        Ok(())
    }

    /// Builds or rebuilds the provider index for the current pool.
    pub fn create_whatprovides(&mut self) {
        let size = self.solvable_count();
        let map = self.considered.as_mut().map_or(ptr::null_mut(), |map| {
            map.grow(size);
            map.raw()
        });
        // SAFETY: The bitmap is pinned in a live allocation owned by the pool;
        // if present it now covers the current native solvable array.
        unsafe { (*self.raw()).considered = map };
        // SAFETY: The pool and its optional considered bitmap are live.
        unsafe { ffi::pool_createwhatprovides(self.raw()) };
    }

    /// Copies the current provider list. Creating or removing packages or
    /// changing their metadata can require rebuilding the index first.
    pub fn providers(&self, dep: DepId) -> Result<Vec<SolvableId>, SysError> {
        let raw = self.checked_dep(dep)?;
        if !self.has_whatprovides() {
            return Err(SysError::UnpreparedPool);
        }

        // SAFETY: The dependency is in this pool, and its index is built.
        // This can reallocate native index storage; obtain pointers afterwards.
        let start = unsafe { ffi::pool_whatprovides(self.raw(), raw) };
        // SAFETY: The query returned with a live provider allocation.
        let data = unsafe { (*self.raw()).whatprovidesdata };
        // SAFETY: The live index records the used length of that allocation.
        let end = unsafe { (*self.raw()).whatprovidesdataoff };
        // SAFETY: This prefix of the native index allocation is initialized.
        // The local slice is used only with pure Rust registry lookups, so no
        // native call can mutate or reallocate it while it is borrowed.
        let data = unsafe { std::slice::from_raw_parts(data, end as usize) };
        let mut providers = Vec::new();
        for &provider in data.get(start as usize..).unwrap_or_default() {
            if provider == 0 {
                return Ok(providers);
            }
            providers.push(self.solvable_id(provider)?);
        }
        Err(SysError::Native {
            operation: "query providers",
            message: "invalid provider list".into(),
        })
    }

    pub(crate) fn raw(&self) -> *mut ffi::Pool {
        self.raw.as_ptr()
    }

    pub(crate) fn identity(&self) -> u64 {
        self.identity
    }

    pub(crate) fn string_id(&self, raw: ffi::Id) -> Result<StringId, SysError> {
        // SAFETY: The pool is live; just copy the current string count.
        let count = unsafe { (*self.raw()).ss.nstrings };
        if raw <= 0 || raw >= count {
            return Err(SysError::InvalidId { kind: "string" });
        }
        Ok(StringId {
            raw,
            pool: self.identity,
        })
    }

    pub(crate) fn checked_string(&self, id: StringId) -> Result<ffi::Id, SysError> {
        if id.pool != self.identity {
            return Err(SysError::InvalidId { kind: "string" });
        }
        self.string_id(id.raw).map(|id| id.raw)
    }

    pub(crate) fn dep_id(&self, raw: ffi::Id) -> Result<DepId, SysError> {
        if let Some(index) = relation_index(raw) {
            // SAFETY: The pool is live; just copy the current relation count.
            let count = unsafe { (*self.raw()).nrels };
            if index == 0 || index >= count {
                return Err(SysError::InvalidId { kind: "dependency" });
            }
        } else if self.string_id(raw).is_err() {
            return Err(SysError::InvalidId { kind: "dependency" });
        }
        Ok(DepId {
            raw,
            pool: self.identity,
        })
    }

    pub(crate) fn checked_dep(&self, id: DepId) -> Result<ffi::Id, SysError> {
        if id.pool != self.identity {
            return Err(SysError::InvalidId { kind: "dependency" });
        }
        self.dep_id(id.raw).map(|id| id.raw)
    }

    pub(crate) fn solvable_id(&self, raw: ffi::Id) -> Result<SolvableId, SysError> {
        self.solvables.id(self.identity, raw)
    }

    pub(crate) fn checked_solvable(&self, id: SolvableId) -> Result<ffi::Id, SysError> {
        self.solvables.checked(self.identity, id)
    }

    /// Call after a native package addition succeeds, before exposing its ID.
    pub(crate) fn register_solvable(&mut self, raw: ffi::Id) -> SolvableId {
        self.solvables.register(self.identity, raw)
    }

    /// Call before a native package is removed or its ID can be reused.
    pub(crate) fn unregister_solvable(&mut self, raw: ffi::Id) {
        self.solvables.unregister(raw);
        if let Some(map) = &mut self.considered {
            map.clear(raw);
        }
    }

    pub(crate) fn invalidate_whatprovides(&mut self) {
        if self.has_whatprovides() {
            // SAFETY: The pool is live and exclusively borrowed, with no
            // outstanding Rust references into the native index.
            unsafe { ffi::pool_freewhatprovides(self.raw()) };
        }
    }

    /// Call before changing native solvable slots. Keeping the old bitmap
    /// attached across growth could let libsolv read past the end of it.
    pub(crate) fn before_solvable_change(&mut self) {
        self.invalidate_whatprovides();
        // SAFETY: The pool is live and exclusively borrowed. Only the native
        // reference to our bitmap is reset; Rust keeps owning the allocation.
        unsafe { (*self.raw()).considered = ptr::null_mut() };
    }

    pub(crate) fn native_error(&self, operation: &'static str) -> SysError {
        // SAFETY: The pool is live. libsolv returns a non-null error string or
        // a static default string, both NUL-terminated.
        let message = unsafe { ffi::pool_errstr(self.raw()) };
        // SAFETY: No native call can invalidate the error text before we copy it.
        let message = unsafe { CStr::from_ptr(message) }
            .to_string_lossy()
            .into_owned();
        SysError::Native { operation, message }
    }

    fn has_whatprovides(&self) -> bool {
        // SAFETY: The pool is live; the field is null until the index is built
        // and reset to null when libsolv or this wrapper invalidates it.
        unsafe { !(*self.raw()).whatprovides.is_null() }
    }

    fn solvable_count(&self) -> c_int {
        // SAFETY: The pool is live; just copy the current solvable count.
        unsafe { (*self.raw()).nsolvables }
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        // SAFETY: Pool uniquely owns this allocation. The considered bitmap
        // remains live through pool_free and is dropped separately by Rust.
        unsafe { ffi::pool_free(self.raw()) };
    }
}

fn relation_index(raw: ffi::Id) -> Option<ffi::Id> {
    (raw & RELATION_BIT != 0).then_some(raw ^ RELATION_BIT)
}

struct SolvableHandles {
    slots: Vec<Option<NonZeroU64>>,
    last_generation: NonZeroU64,
}

impl SolvableHandles {
    fn new() -> Self {
        Self {
            slots: vec![None, Some(NonZeroU64::MIN)],
            last_generation: NonZeroU64::MIN,
        }
    }

    fn id(&self, pool: u64, raw: ffi::Id) -> Result<SolvableId, SysError> {
        let generation = self
            .slots
            .get(raw as usize)
            .copied()
            .flatten()
            .ok_or(SysError::InvalidId { kind: "solvable" })?;
        Ok(SolvableId {
            raw,
            pool,
            generation,
        })
    }

    fn checked(&self, pool: u64, id: SolvableId) -> Result<ffi::Id, SysError> {
        if id.pool != pool || self.id(pool, id.raw)? != id {
            return Err(SysError::InvalidId { kind: "solvable" });
        }
        Ok(id.raw)
    }

    fn register(&mut self, pool: u64, raw: ffi::Id) -> SolvableId {
        assert!(raw > SYSTEM_SOLVABLE, "not a package solvable");
        let index = raw as usize;
        if index >= self.slots.len() {
            self.slots.resize(index + 1, None);
        }
        assert!(self.slots[index].is_none(), "solvable already registered");
        let generation = self
            .last_generation
            .checked_add(1)
            .expect("solvable identity space exhausted");
        self.last_generation = generation;
        self.slots[index] = Some(generation);
        SolvableId {
            raw,
            pool,
            generation,
        }
    }

    fn unregister(&mut self, raw: ffi::Id) {
        assert!(raw > SYSTEM_SOLVABLE, "not a package solvable");
        if let Some(slot) = self.slots.get_mut(raw as usize) {
            *slot = None;
        }
    }
}

/// The C pool borrows the map's stable address, but does not own the map.
struct Considered(Box<UnsafeCell<ffi::Map>>);

impl Considered {
    fn new(size: c_int) -> Self {
        let map = Self(Box::new(UnsafeCell::new(ffi::Map {
            map: ptr::null_mut(),
            size: 0,
        })));
        // SAFETY: The newly allocated map is exclusively owned. libsolv
        // initializes it and allocates a bitmap for the given number of bits.
        unsafe { ffi::map_init(map.raw(), size) };
        map
    }

    fn grow(&mut self, size: c_int) {
        // SAFETY: The map is live, initialized, and not concurrently accessed.
        unsafe { ffi::map_grow(self.raw(), size) };
    }

    fn set(&mut self, id: ffi::Id) {
        // SAFETY: set_considered validates the ID as a live solvable; the map
        // was sized to the current native solvable count before any bits were set.
        unsafe { ffi::map_set(self.raw(), id) };
    }

    fn clear(&mut self, id: ffi::Id) {
        // SAFETY: The map is live and its size field is initialized.
        let size = unsafe { (*self.raw()).size };
        if id >> 3 < size {
            // SAFETY: The ID came from a native package slot and its byte
            // offset is in the map allocation.
            unsafe { ffi::map_clr(self.raw(), id) };
        }
    }

    fn raw(&self) -> *mut ffi::Map {
        self.0.get()
    }
}

impl Drop for Considered {
    fn drop(&mut self) {
        // SAFETY: The native pool no longer has access to the initialized map.
        unsafe { ffi::map_free(self.raw()) };
    }
}

#[cfg(test)]
mod tests;
