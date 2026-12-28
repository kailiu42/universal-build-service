//! Domain: `ubs-backend-core`.
//!
//! Owns scheduling by project, repository, and architecture, including leader
//! election, rebuild decisions, build information, and build job creation.
//!
//! RFC-0001 §§4, 7; UBS-19.

mod aggregate;
pub mod buildinfo;
mod buildtime;
pub mod checker;
pub mod conflict;
pub mod core;
mod events;
pub mod expand;
mod jobs;
mod leader;
pub mod meta;
mod multibuild;
mod ondemand;
mod policy;
mod runtime;
mod score;
pub mod solv;
pub mod sources;
mod state;
pub mod status;
mod yocto;

pub use aggregate::check_aggregate_conditions;
pub use ondemand::BuildInfoServer;
pub use runtime::Scheduler;
pub use ubs_yocto::wave::PreciseLimits;
pub use yocto::{ExecutorImage, ExecutorImages, YoctoOptions};

async fn clock(conn: &mut sqlx::PgConnection) -> anyhow::Result<time::OffsetDateTime> {
    Ok(ubs_db::build::scheduling::database_time(conn).await?)
}
