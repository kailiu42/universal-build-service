//! Stateless MCP transport for the UBS instance tools.

mod audit;
mod catalog;
mod config;
mod diag;
mod limits;
mod protocol;
mod transport;
mod upstream;

pub use config::Config;
pub use transport::router;
