//! Admits jobs based on their effective control-plane resource policy.

mod policy;
mod profile;
#[cfg(test)]
mod tests;
#[cfg(kani)]
mod verification;

pub(crate) use policy::{
    JobLane, PackageRoute, RouteError, WorkerSnapshot, admit_preparation, admit_yocto,
    quote_package, quote_yocto, wait_reason, yocto_wait_reason,
};
pub(crate) use profile::{SessionProfile, session_profile};
