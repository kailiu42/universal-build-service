//! Safe, low-level access to the vendored libsolv.
//!
//! A [`Pool`] owns its native state and can be moved between threads, but cannot
//! be shared between them. Even shared queries can update libsolv's lazy caches.
//! Nothing borrows from memory owned by libsolv: strings, metadata and provider
//! lists are copied before the next native call can move or reuse that storage.
//! Handles are pool-specific, and handles for removed objects cannot refer to
//! replacements even when libsolv reuses their numeric IDs.

mod ffi;
mod pool;
mod repository;
mod solv;

use std::ffi::{CStr, NulError, c_char};
use std::str::Utf8Error;

use thiserror::Error;

pub use pool::{Dep, DepId, DistType, Pool, RelOp, SolvableId, StringId};
pub use repository::{
    Checksum, DependencyKind, MetadataEntry, MetadataKey, MetadataValue, PackageChecksumKind,
    PackageHeaderOptions, RepoId, RepodataId, SolvableFields,
};

/// An error at the safe libsolv boundary.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum SysError {
    #[error("input contains a NUL byte: {0}")]
    InteriorNul(#[from] NulError),
    #[error("libsolv returned non-UTF-8 text: {0}")]
    InvalidUtf8(#[from] Utf8Error),
    #[error("invalid, foreign, or expired {kind} ID")]
    InvalidId { kind: &'static str },
    #[error("invalid libsolv testcase dependency: {0:?}")]
    InvalidDependency(String),
    #[error("the provider index has not been built or is out of date")]
    UnpreparedPool,
    #[error("libsolv pool identities are exhausted")]
    PoolIdentityExhausted,
    #[error("libsolv could not {operation}: {message}")]
    Native {
        operation: &'static str,
        message: String,
    },
    #[error("metadata keys must have a nonempty name after the `ubs:` prefix")]
    InvalidMetadataKey,
    #[error("metadata value has an unexpected type")]
    InvalidMetadataType,
    #[error("invalid .solv data: {reason}")]
    InvalidSolv { reason: &'static str },
    #[error("unsupported .solv format version {0}")]
    UnsupportedSolvVersion(u32),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("package header option {option} is not supported for {dist_type:?}")]
    UnsupportedHeaderOption {
        option: &'static str,
        dist_type: DistType,
    },
}

/// # Safety
///
/// `ptr` must point to a readable, non-null NUL-terminated string that will
/// remain live and unchanged until the copy finishes.
pub(crate) unsafe fn copy_string(ptr: *const c_char) -> Result<String, SysError> {
    // SAFETY: The caller guarantees the validity and lifetime of the C string.
    Ok(unsafe { CStr::from_ptr(ptr) }.to_str()?.to_owned())
}
