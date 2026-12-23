//! Domain: `ubs-worker`.
//!
//! Runs the daemon that accepts build jobs from the dispatcher.
//!
//! RFC-0001 §§3–4, 8–9; UBS-23.

use std::path::PathBuf;

use clap::Parser;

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
}

#[derive(clap::Subcommand)]
enum Config {
    Schema,
    Validate {
        #[arg(long, default_value = "/etc/ubs/worker.yaml")]
        config: PathBuf,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    match Cli::parse() {
        Cli::Run { config } => ubs_worker::run(&config).await,
        Cli::Pod(phase) => ubs_worker::pod::run(phase).await,
        Cli::Config(Config::Validate { config }) => ubs_worker::validate(&config).await,
        Cli::Config(Config::Schema) => {
            println!("{}", serde_json::to_string_pretty(&ubs_worker::schema())?);
            Ok(())
        }
    }
}
