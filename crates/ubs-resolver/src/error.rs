//! Errors returned by resolver operations.

use std::io;
use std::path::PathBuf;

use thiserror::Error;
use ubs_libsolv_sys::SysError;

/// A repository cache could not be loaded or written.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum CacheError {
    #[error("incompatible cache for repository {repository:?}")]
    Incompatible { repository: String },
    #[error("malformed cache for repository {repository:?}: {source}")]
    Malformed {
        repository: String,
        #[source]
        source: SysError,
    },
    #[error("cache I/O for repository {repository:?}: {source}")]
    Io {
        repository: String,
        #[source]
        source: io::Error,
    },
}

/// A repository could not be imported from package records.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum RecordError {
    #[error("invalid repository {repository:?}: {source}")]
    InvalidRepository {
        repository: String,
        #[source]
        source: SysError,
    },
    #[error("invalid record at index {index} in repository {repository:?}: {source}")]
    InvalidRecord {
        repository: String,
        /// Zero-based index in the input records.
        index: usize,
        #[source]
        source: SysError,
    },
}

/// A repository could not be imported or refreshed from package artifacts.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ArtifactError {
    #[error("invalid artifact path {path:?}")]
    InvalidPath { path: PathBuf },
    #[error("unsupported artifact link at {path:?}")]
    UnsupportedLink { path: PathBuf },
    #[error("cannot read artifact at {path:?}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: SysError,
    },
}

/// A package could not be attributed to its producer.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ProducerError {
    #[error("package does not belong to repository {repository:?}")]
    ForeignPackage { repository: String },
    #[error("invalid producer {producer:?} for repository {repository:?}: {source}")]
    InvalidProducer {
        repository: String,
        producer: String,
        #[source]
        source: SysError,
    },
}

/// A dependency query could not be evaluated.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum DepError {
    #[error("invalid dependency {dependency:?}: {source}")]
    InvalidDependency {
        dependency: String,
        #[source]
        source: SysError,
    },
}

/// Metadata lines could not be processed.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum MetaError {
    #[error("invalid metadata line at index {index}")]
    InvalidLine {
        /// Zero-based index in the input lines.
        index: usize,
    },
}
