//! Domain: `ubs-worker`.
//!
//! Runs the daemon that accepts build jobs from the dispatcher.
//!
//! RFC-0001 §§3–4, 8–9; UBS-23.

use std::path::PathBuf;

use clap::Parser;
use ubs_builder::kvm::extract::{CHILD_ARG, child_main};

#[derive(Parser)]
#[command(about = "Run the UBS build worker", version)]
enum Cli {
    /// Start the outbound worker session.
    Run {
        #[arg(long, default_value = "/etc/ubs/worker.yaml")]
        config: PathBuf,
    },
    /// Inspect or validate worker configuration.
    #[command(subcommand)]
    Config(Config),
    /// Run one Kubernetes worker container phase.
    #[command(subcommand)]
    Pod(ubs_worker::pod::Phase),
    /// Inspect or control the shared executor rollout.
    Rollout {
        #[arg(long, default_value = "/etc/ubs/worker.yaml")]
        config: PathBuf,
        #[command(subcommand)]
        command: ubs_worker::RolloutCommand,
    },
}

#[derive(clap::Subcommand)]
enum Config {
    Schema,
    Validate {
        #[arg(long, default_value = "/etc/ubs/worker.yaml")]
        config: PathBuf,
    },
}

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|arg| arg == CHILD_ARG) {
        std::process::exit(child_main(args));
    }
    run()
}

#[tokio::main]
async fn run() -> anyhow::Result<()> {
    match Cli::parse() {
        Cli::Run { config } => ubs_worker::run(&config).await,
        Cli::Pod(phase) => ubs_worker::pod::run(phase).await,
        Cli::Rollout { config, command } => ubs_worker::control_rollout(&config, command),
        Cli::Config(Config::Validate { config }) => ubs_worker::validate(&config).await,
        Cli::Config(Config::Schema) => {
            println!("{}", serde_json::to_string_pretty(&ubs_worker::schema())?);
            Ok(())
        }
    }
}
