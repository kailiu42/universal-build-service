//! Domain: `ubs-data-db`.
//!
//! Owns PostgreSQL schema, migrations, and SQL, and exposes repositories, queues,
//! leases, advisory locks, and outbox primitives.
//!
//! Build a service's [`pool::DbOptions`] from its
//! [`ubs_config::sections::DatabaseConfig`] to configure pool limits and share
//! credentials and TLS policy between pooled and dedicated connections.
//!
//! With the `redis` feature, use `redis::RedisConnection` to configure Valkey
//! credentials and TLS trust from the service's Redis configuration.
//! [`transitions::TransitionExport`] exposes the durable state machines for
//! model drift checks. The `testing` feature adds hooks for isolated databases.
//!
//! RFC-0001 §§4–5; UBS-5, UBS-9, UBS-12, UBS-73, and UBS-89.

pub mod advisory;
pub mod auth;
pub mod build;
pub mod config;
pub mod dev_diagnostics;
pub mod dispatch;
pub mod egress;
pub mod error;
pub mod events;
pub mod leader;
pub mod lease;
pub mod mcp;
pub mod migrate;
pub mod pool;
pub mod publish;
#[cfg(feature = "redis")]
pub mod redis;
pub mod search;
pub mod sign;
pub mod source;
pub mod storage;
pub mod tasks;
#[cfg(feature = "testing")]
pub mod testing;
pub mod transitions;
pub mod wakeup;
pub mod yocto;
