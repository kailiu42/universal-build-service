//! Domain: `ubs-worker`.
//!
//! Runs `obs-service-*` tasks in a sandbox, replacing `bs_service` and
//! `bs_servicedispatch`.
//!
//! RFC-0001 §§4, 6, 9, 21 (P2); UBS-2.

use std::process::ExitCode;

use clap::Parser;

#[derive(Parser)]
#[command(about = "Run UBS source services", version)]
struct Cli {}

fn main() -> ExitCode {
    Cli::parse();
    eprintln!("ubs-service-runner: not implemented yet");
    ExitCode::FAILURE
}
