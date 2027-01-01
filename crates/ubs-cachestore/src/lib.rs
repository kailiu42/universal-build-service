//! Domain: `ubs-backend-core`.
//!
//! Immutable Yocto cache objects and lease-fenced cache state.

mod footer;
pub mod gc;
mod routes;
mod staged;
mod store;

pub use routes::router;
pub use store::{CacheCandidate, CacheObject, CacheStore, CacheUsage};

/// Exercises the production parser on arbitrary on-disk footer bytes.
#[doc(hidden)]
pub use footer::fuzz_footer;
