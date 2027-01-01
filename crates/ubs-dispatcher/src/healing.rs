//! Resource retries for a confirmed job OOM.

use ubs_db::build::{
    BuildError,
    jobs::{JobAttempt, RetryContext},
};
use ubs_model::types::{FailureClass, FailureResolution, ResourceTelemetry};

pub(crate) fn confirmed_oom(sample: &ResourceTelemetry) -> bool {
    sample.failure_class == Some(FailureClass::MemoryStrong)
}

pub(crate) fn resolution(
    job: JobAttempt,
    context: &RetryContext,
) -> Result<FailureResolution, BuildError> {
    let attempt = i32::try_from(job.attempt.get()).map_err(|_| BuildError::InvalidInput)?;
    Ok(ubs_sizing::oom_retry(
        context.grant.actual,
        context.state,
        attempt,
        context.max_attempts,
        context.policy.cap_memory,
    ))
}
