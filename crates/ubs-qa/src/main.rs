//! Command-line interface for black-box compatibility checks.

mod builder;
mod checksum;
mod cpio;
mod denoise;
mod e2e;
mod http;
mod mcp;
mod poll;
mod report;
mod rewrite;
mod runner;
mod scenario;
mod schema;
mod service_tree;
mod token;
mod xml;

use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[arg(long, global = true, default_value = env!("CARGO_MANIFEST_DIR"))]
    root: PathBuf,
    #[arg(long, global = true, default_value = "target/compat/report")]
    report_dir: PathBuf,
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Capture and compare independent build execution evidence.
    #[command(subcommand)]
    Builder(builder::Command),
    /// Verify package reproducibility and report observed downstream rebuilds.
    Denoise(denoise::Args),
    /// Exercise package lifecycles on a disposable kind cluster.
    #[command(subcommand)]
    E2e(e2e::Command),
    /// Verify the MCP contract independently of the server implementation.
    #[command(subcommand)]
    Mcp(mcp::Command),
    /// Check one running UBS target against explicit HTTP contracts.
    Contract {
        #[arg(long, default_value = "ubs-kind")]
        target: String,
        #[arg(long, required = true)]
        suite: Vec<String>,
    },
    /// Lint scenario definitions and fixture references without issuing requests.
    CheckContracts {
        #[arg(long)]
        suite: Vec<String>,
    },
    /// Validate XML documents using a named, vendored RNG or XSD schema.
    Validate {
        #[arg(long)]
        schema: String,
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
    /// Canonicalize an XML document.
    Normalize { file: PathBuf },
}

async fn run(cli: Cli) -> Result<ExitCode> {
    match cli.command {
        Action::Builder(command) => builder::execute(command, &cli.report_dir),
        Action::Denoise(command) => {
            denoise::execute(command).await?;
            Ok(ExitCode::SUCCESS)
        }
        Action::E2e(command) => e2e::execute(command, cli.root, cli.report_dir).await,
        Action::Mcp(command) => {
            mcp::execute(command, &cli.root, &cli.report_dir).await?;
            Ok(ExitCode::SUCCESS)
        }
        Action::Normalize { file } => {
            let body = std::fs::read(&file).with_context(|| file.display().to_string())?;
            let normalized = xml::normalize(
                &body,
                &xml::Options::default(),
                &rewrite::Rewrites::default(),
            )?;
            io::stdout()
                .lock()
                .write_all(normalized.canonical.as_bytes())?;
            Ok(ExitCode::SUCCESS)
        }
        Action::Validate { schema, files } => {
            let validator = schema::Validator::load(&cli.root)?;
            let mut invalid = false;
            for file in files {
                let body = std::fs::read(&file).with_context(|| file.display().to_string())?;
                match validator.validate_named(&schema, &body)? {
                    schema::Validation::Valid => println!("{}: valid", file.display()),
                    schema::Validation::Invalid(detail) => {
                        println!("{}: invalid: {detail}", file.display());
                        invalid = true;
                    }
                    schema::Validation::NotConfigured => bail!("schema {schema} not configured"),
                }
            }
            Ok(ExitCode::from(u8::from(invalid)))
        }
        Action::Contract { target, suite } => {
            let harness = runner::Harness::new(&cli.root)?;
            let report = harness.contract(&target, &suite).await?;
            report.write(&cli.report_dir)?;
            println!("{}", report.markdown());
            Ok(ExitCode::from(report.exit_code()))
        }
        Action::CheckContracts { suite } => {
            let harness = runner::Harness::new(&cli.root)?;
            println!(
                "Checked {} contract scenarios",
                harness.scenarios(&suite)?.len()
            );
            Ok(ExitCode::SUCCESS)
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .without_time()
        .with_writer(io::stderr)
        .init();
    match run(Cli::parse()).await {
        Ok(code) => code,
        Err(error) => {
            eprintln!("ubs-qa: {error:#}");
            ExitCode::from(2)
        }
    }
}
