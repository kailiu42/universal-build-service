//! Worker protocol support for frozen recipe check policies.

use thiserror::Error;
use ubs_model::xml::{self, BuildInfo};

use crate::execution::{self, AssignmentPayload as Payload};
use crate::worker::v1::{AssignJob, YoctoPrepareTask, YoctoTask};

/// Check-policy input read from the single payload of an assignment.
#[derive(Debug, PartialEq)]
pub enum AssignmentPayload<'a> {
    /// Ordinary buildinfo. Only an absent check value defaults to enabled.
    Ordinary {
        /// Value frozen in the buildinfo XML.
        check: Option<bool>,
    },
    /// Typed Yocto payload, not yet validated for execution.
    Yocto(&'a YoctoTask),
    /// A preparation has no recipe check policy.
    YoctoPrepare(&'a YoctoPrepareTask),
}

/// An assignment lacks a valid policy payload. No raw payload is retained.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
#[non_exhaustive]
pub enum AssignmentPayloadError {
    /// Neither ordinary nor Yocto payload was present.
    #[error("missing worker assignment payload")]
    Missing,
    /// Both ordinary and Yocto payloads were present.
    #[error("conflicting worker assignment payloads")]
    Conflicting,
    /// The buildinfo could not be decoded.
    #[error("invalid worker assignment buildinfo")]
    InvalidBuildInfo,
}

/// Reads the frozen policy input without rewriting the assignment's XML.
///
/// For a Yocto payload, also call [`crate::yocto::validate_task_payload`] and
/// verify that it matches the selected execution offer.
///
/// # Errors
///
/// Rejects absent or conflicting payloads and invalid ordinary buildinfo.
pub fn assignment_payload(
    assignment: &AssignJob,
) -> Result<AssignmentPayload<'_>, AssignmentPayloadError> {
    use AssignmentPayloadError as E;

    match execution::assignment_payload(assignment)? {
        Payload::Yocto(task) => Ok(AssignmentPayload::Yocto(task)),
        Payload::YoctoPrepare(task) => Ok(AssignmentPayload::YoctoPrepare(task)),
        Payload::Package(buildinfo) => {
            let xml = str::from_utf8(buildinfo).map_err(|_| E::InvalidBuildInfo)?;
            let info: BuildInfo = xml::from_str(xml).map_err(|_| E::InvalidBuildInfo)?;
            Ok(AssignmentPayload::Ordinary { check: info.check })
        }
    }
}
