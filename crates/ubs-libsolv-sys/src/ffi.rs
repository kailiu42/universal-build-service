//! Private bindings to the public libsolv headers.

// Bindgen preserves C names and emits declarations not all of which are used.
#![allow(
    dead_code,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    clippy::upper_case_acronyms
)]

include!(concat!(env!("OUT_DIR"), "/bindings.rs"));
