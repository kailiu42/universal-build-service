use ubs_model::types::{FailureResolution, ResourceGrant, ResourceVector, RetryState};

const MAX_RESOURCE_RETRIES: u8 = 3;

/// Computes the next memory floor after a confirmed out-of-memory failure.
#[must_use]
pub fn oom_retry(
    previous: ResourceGrant,
    state: RetryState,
    attempt: i32,
    max_attempts: i32,
    cap_memory: Option<u64>,
) -> FailureResolution {
    let stop = |reason: &str| FailureResolution::Stop {
        reason: reason.to_owned(),
    };
    if attempt >= max_attempts {
        return stop("Out of memory: total attempt limit reached");
    }
    if state.resource_retries >= MAX_RESOURCE_RETRIES {
        return stop("Out of memory: resource retry limit reached");
    }
    let granted = previous.charged.memory_bytes;
    let Some(memory_bytes) = granted.checked_mul(2).filter(|&bytes| bytes > granted) else {
        return stop("Out of memory: memory allocation cannot be doubled");
    };
    if cap_memory.is_some_and(|cap| memory_bytes > cap) {
        return stop("Out of memory: doubling would exceed the memory cap");
    }

    FailureResolution::Retry {
        state: RetryState {
            resource_retries: state.resource_retries + 1,
        },
        floor: ResourceVector {
            memory_bytes,
            ..ResourceVector::default()
        },
        reason: "Out of memory: retrying with twice the memory allocation".into(),
    }
}
