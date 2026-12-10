//! Domain: `ubs-worker`.
//!
//! Runs the daemon that accepts build jobs from the dispatcher.
//!
//! RFC-0001 §§3–4, 8–9; UBS-23.

use std::process::ExitCode;

use clap::Parser;

#[derive(Parser)]
#[command(about = "Run the UBS build worker", version)]
struct Cli {}

fn main() -> ExitCode {
    Cli::parse();
    eprintln!("ubs-worker: not implemented yet");
    ExitCode::FAILURE
}
