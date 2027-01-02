// SPDX-License-Identifier: Apache-2.0

mod cache;
mod columns;
mod input;
mod judge;
mod map;
mod registry;
mod report;
mod run;

use std::{fs, num::NonZeroUsize, path::PathBuf, process::ExitCode};

use anyhow::{Context, Result, ensure};
use clap::{Args, Parser, Subcommand};

use crate::input::{Family, Kind, Shard};

const DEFAULT_OUT: &str = "target/recipe-parity/run";

#[derive(Parser)]
#[command(about = "Compare recipe parsers without linking their implementations")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Collect raw outcomes and write the two parity reports.
    Run(RunArgs),
    /// Rejudge stored outcomes without running any parser or fetching inputs.
    Diff { run_dir: PathBuf },
}

#[derive(Args)]
struct RunArgs {
    #[arg(
        long,
        value_enum,
        required_unless_present = "case",
        conflicts_with = "case"
    )]
    family: Option<Family>,
    #[arg(long, num_args = 2, value_names = ["KIND", "DIR"])]
    case: Option<Vec<String>>,
    #[arg(long, requires = "family")]
    limit: Option<NonZeroUsize>,
    /// One-based shard (i/n).
    #[arg(long, default_value = "1/1")]
    shard: Shard,
    /// Maximum concurrent subprocess batches; spec downloads are capped at four.
    #[arg(long, default_value = "1")]
    jobs: NonZeroUsize,
    /// Git revision to use for the OBS oracle and the sparse legacy build.
    #[arg(long, default_value = "HEAD")]
    rev: String,
    /// Exact directory for run.json, logs and reports.
    #[arg(long)]
    out: Option<PathBuf>,
    /// Reproducible seed for the gen family.
    #[arg(long)]
    seed: Option<u64>,
    /// Wall-clock limit in seconds for parser subprocesses, including startup and I/O.
    #[arg(long, default_value = "1200")]
    timeout_seconds: NonZeroUsize,
}

fn main() -> Result<ExitCode> {
    let cli = Cli::parse();
    let repo = fs::canonicalize(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))?;
    let registry = repo.join("tools/recipe-parity/known-differences.toml");
    let (run, out) = match cli.command {
        Command::Run(args) => {
            let out = args.out.unwrap_or_else(|| repo.join(DEFAULT_OUT));
            fs::create_dir_all(&out).with_context(|| format!("create {}", out.display()))?;
            let out = fs::canonicalize(&out)?;
            let selection = match (args.case, args.family) {
                (Some(case), None) => {
                    ensure!(args.shard.is_whole(), "--case does not support --shard");
                    let [kind, dir] = case.as_slice() else {
                        anyhow::bail!("--case requires KIND and DIR");
                    };
                    input::Selection::Case(kind.parse::<Kind>()?, fs::canonicalize(dir)?)
                }
                (None, Some(family)) => input::Selection::Family(family),
                _ => anyhow::bail!("choose exactly one of --family and --case"),
            };
            ensure!(
                args.seed.is_none() || matches!(selection, input::Selection::Family(Family::Gen)),
                "--seed requires --family gen"
            );
            let run = run::collect(&run::Settings {
                repo: &repo,
                out: &out,
                selection,
                limit: args.limit,
                shard: args.shard,
                jobs: args.jobs,
                revision: &args.rev,
                seed: args.seed.unwrap_or(0),
                timeout: args.timeout_seconds,
            })?;
            run.save(&out)?;
            (run, out)
        }
        Command::Diff { run_dir } => (run::Run::read(&run_dir)?, run_dir),
    };
    let passes = report::write(&run, &registry, &out)?;
    println!("{}", out.join("report.md").display());
    Ok(if passes {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}
