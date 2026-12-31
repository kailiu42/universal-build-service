//! Domain: `ubs-backend-core`.
//!
//! Owns the versioned `ubs.worker.v1` and private `ubs.builder.v1` protobuf
//! contracts, generated bindings, and job capability token contract.
//!
//! RFC-0001 §§4, 8; UBS-7.

pub mod builder;
pub mod capability;
pub mod dataplane;
pub mod execution;
pub mod recipe_check;
pub mod yocto;

/// Maximum encoded size of a worker gateway message, including large buildinfo XML.
pub const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

/// Maximum worker ID byte length accepted by registration and storage.
pub const MAX_WORKER_ID_BYTES: usize = 128;

/// Maximum size of the public PEM returned by `ProjectCertificate.Get`.
pub const MAX_PROJECT_CERTIFICATE_PEM_BYTES: usize = 16 * 1024;

/// Maximum size of the armored OpenPGP key returned by `ProjectPublicKey.Get`.
pub const MAX_PROJECT_PUBLIC_KEY_ARMORED_BYTES: usize = 65_536;

/// Retired workload label, reserved against reuse as a policy label.
pub const YOCTO_CAPABILITY: &str = "yocto";

/// The only supported WorkerGateway session revision.
pub const WORKER_PROTOCOL_REVISION: u32 = 4;

/// Maximum length of resource telemetry evidence in UTF-8 bytes.
pub const MAX_EVIDENCE_BYTES: usize = 4 * 1024;

pub mod worker {
    //! Dispatcher and worker wire protocols.

    #[allow(clippy::all, clippy::pedantic, clippy::unwrap_used)]
    pub mod v1 {
        //! Generated `ubs.worker.v1` messages and gRPC bindings.

        tonic::include_proto!("ubs.worker.v1");
    }
}

mod redacted_debug;
