//! Domain: `ubs-backend-core`.
//!
//! Owns source revisions, `srcmd5`, source expansion and diffs, source-service
//! output persistence, and the `srcstore` service.
//!
//! RFC-0001 §§4, 6; UBS-10 and UBS-17.

pub mod placement;
pub mod srcstore;
