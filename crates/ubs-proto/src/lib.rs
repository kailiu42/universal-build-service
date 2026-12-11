//! Domain: `ubs-backend-core`.
//!
//! Owns the versioned `ubs.worker.v1` protobuf contract, generated Rust bindings,
//! and job capability token contract shared by the backend and worker.
//!
//! RFC-0001 §§4, 8; UBS-7.

pub mod capability;
pub mod dataplane;

pub mod worker {
    //! Dispatcher and worker wire protocols.

    #[allow(clippy::all, clippy::pedantic, clippy::unwrap_used)]
    pub mod v1 {
        //! Generated `ubs.worker.v1` messages and gRPC bindings.

        tonic::include_proto!("ubs.worker.v1");
    }
}

mod redacted_debug;
