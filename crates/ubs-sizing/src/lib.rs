//! Resource allocation and bounded OOM retries for UBS build attempts (RFC-0004).

mod allocation;
mod retry;

pub use allocation::{Allocation, FixedShape, allocate};
pub use retry::oom_retry;
