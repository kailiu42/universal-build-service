//! The source shard's service and worker endpoints for `ubs.storage.v1`.

mod routes;
mod state;

pub use routes::router;
pub use state::{InvalidSourceShard, SrcstoreState};
