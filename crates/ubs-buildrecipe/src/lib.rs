//! Domain: `ubs-backend-core`.
//!
//! Owns `prjconf` and build recipe parsing, RPM macro expansion, and package
//! version comparison.
//!
//! RFC-0001 §§4, 7; UBS-13, UBS-14, and UBS-15.

pub mod deps;
pub mod expand;
pub mod expr;
pub mod findfile;
pub mod macros;
mod perl;
pub mod preprocess;
pub mod prjconf;
pub mod recipe;
pub mod spec;
pub mod version;
