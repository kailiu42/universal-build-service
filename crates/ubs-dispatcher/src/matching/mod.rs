//! Admits jobs based on their effective control-plane resource policy.

mod policy;
mod profile;
#[cfg(test)]
mod tests;
#[cfg(kani)]
mod verification;

pub(crate) use policy::{
    JobLane, PackageRoute, RouteError, admit_preparation, admit_yocto, admit_yocto_spec,
    has_retry_capacity, registered_policy_prefilter, retry_floor, supports_package_candidate,
    wait_reason, yocto_wait_reason,
};
pub(crate) use profile::{SessionProfile, session_profile};
