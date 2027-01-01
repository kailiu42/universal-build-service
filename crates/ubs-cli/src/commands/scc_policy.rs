use std::collections::BTreeSet;
use std::env;
use std::io::{self, Write as _};

use anyhow::Result;
use clap::builder::{PossibleValuesParser, TypedValueParser as _};
use serde::de::{DeserializeOwned, value};
use ubs_cli_core::remote::{Remote, scc_policy::PolicyDocument};
use ubs_model::scc::{OnLimit, PolicyMode, PolicyOptions, PolicySelector, WaveLimit};

use crate::context::Context;

#[derive(clap::Args)]
pub(crate) struct Args {
    /// Print one JSON object on success.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(clap::Subcommand)]
enum Command {
    /// Show explicit settings, effective settings, revisions, and the ETag.
    Show { project: String },
    /// Change the specified settings, retaining all other explicit settings.
    #[command(
        after_help = r#"The required local producers array replaces the entire list; pass '[]' to clear it.
Targets use PROJECT/REPO/ARCH.

Examples:
  osc scc-policy set Project --mode bounded --max-waves 3
  osc scc-policy set Project --required-local-producers '[{"target":"Project/Repo/x86_64","producer":"pkg"}]'"#
    )]
    Set {
        project: String,
        #[command(flatten)]
        options: Options,
        #[command(flatten)]
        precondition: Precondition,
    },
    /// Clear all explicit settings and inherit the defaults.
    Reset {
        project: String,
        #[command(flatten)]
        precondition: Precondition,
    },
}

#[derive(clap::Args)]
struct Precondition {
    /// Require this ETag from a previous show, including its quotes.
    #[arg(long, value_name = "ETAG")]
    if_match: Option<String>,
}

#[derive(clap::Args)]
#[group(required = true, multiple = true)]
struct Options {
    /// Scheduler mode (default: legacy).
    #[arg(long, value_parser = enum_parser::<PolicyMode>(&["legacy", "observe", "bounded"]))]
    mode: Option<PolicyMode>,
    /// Wave budget, including the first wave (1–16; default: 2).
    #[arg(long, value_parser = parse_waves)]
    max_waves: Option<WaveLimit>,
    /// On exhaustion, held retains the candidate and discard releases it. Both stop
    /// feedback, preserve diagnostics, and prevent promotion (default: held).
    #[arg(long, value_parser = enum_parser::<OnLimit>(&["held", "discard"]))]
    on_limit: Option<OnLimit>,
    /// Replace required local producers with this JSON array; '[]' clears the list.
    #[arg(long, value_name = "JSON", value_parser = parse_array::<PolicySelector>)]
    required_local_producers: Option<BTreeSet<PolicySelector>>,
}

impl From<Options> for PolicyOptions {
    fn from(options: Options) -> Self {
        Self {
            mode: options.mode,
            max_waves: options.max_waves,
            on_limit: options.on_limit,
            required_local_producers: options.required_local_producers,
        }
    }
}

fn enum_parser<T>(
    variants: &'static [&'static str],
) -> impl clap::builder::TypedValueParser<Value = T>
where
    T: DeserializeOwned + Clone + Send + Sync + 'static,
{
    PossibleValuesParser::new(variants.iter().copied())
        .try_map(|input| T::deserialize(value::StrDeserializer::<value::Error>::new(&input)))
}

fn parse_waves(input: &str) -> std::result::Result<WaveLimit, &'static str> {
    input
        .parse::<u8>()
        .ok()
        .and_then(|value| WaveLimit::try_from(value).ok())
        .ok_or("max-waves must be an integer from 1 to 16")
}

fn parse_array<T: DeserializeOwned + Ord>(input: &str) -> serde_json::Result<BTreeSet<T>> {
    serde_json::from_str(input)
}

pub(crate) async fn run(context: &Context, args: Args) -> Result<()> {
    let cwd = env::current_dir()?;
    let host = context.for_remote(&cwd)?;
    let client = context.client(Some(host))?;
    let terminal = context.terminal(host);
    let remote = Remote::new(&client, &host.apiurl)?.with_ui(terminal.as_ref().map(|ui| ui as _));
    let document = match args.command {
        Command::Show { project } => remote.scc_policy_show(&project).await?,
        Command::Set {
            project,
            options,
            precondition,
        } => {
            remote
                .scc_policy_set(&project, options.into(), precondition.if_match.as_deref())
                .await?
        }
        Command::Reset {
            project,
            precondition,
        } => {
            remote
                .scc_policy_reset(&project, precondition.if_match.as_deref())
                .await?
        }
    };
    print_document(&document, args.json)
}

fn print_document(document: &PolicyDocument, json: bool) -> Result<()> {
    let mut out = io::stdout().lock();
    if json {
        serde_json::to_writer(&mut out, document)?;
    } else {
        writeln!(out, "Revision: {}", document.revision.0)?;
        writeln!(out, "Effective revision: {}", document.effective_revision.0)?;
        writeln!(out, "ETag: {}", document.etag)?;
        write!(out, "Explicit settings: ")?;
        serde_json::to_writer_pretty(&mut out, &document.explicit)?;
        write!(out, "\nEffective settings: ")?;
        serde_json::to_writer_pretty(&mut out, &document.effective)?;
    }
    writeln!(out)?;
    Ok(())
}
