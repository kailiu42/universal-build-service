// SPDX-License-Identifier: Apache-2.0

mod classify;
mod diff;
mod native;
mod report;
mod run;
mod sample;

use anyhow::Result;
use clap::Subcommand;

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Rebuild frozen inputs in separately perturbed environments.
    Run(run::Args),
    /// Check the offline diagnostic against independently labeled cases.
    Classify(classify::Args),
    /// Capture a read-only build and publication snapshot.
    Sample(sample::Args),
    /// Compare snapshots and count observed downstream jobs.
    Report(report::Args),
}

pub(crate) async fn execute(args: Args) -> Result<()> {
    match args.command {
        Command::Run(args) => run::run(args),
        Command::Classify(args) => classify::run(args),
        Command::Sample(args) => sample::run(args).await,
        Command::Report(args) => report::run(args),
    }
}
