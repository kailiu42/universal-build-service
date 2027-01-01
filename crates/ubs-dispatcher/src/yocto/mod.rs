//! Assembly of worker assignments from pinned Yocto job data.

mod prepare;
mod task;

pub(crate) use prepare::preparation;
pub(crate) use task::assemble;
