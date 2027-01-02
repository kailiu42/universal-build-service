#[path = "../tests/common/mod.rs"]
mod common;

use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use anyhow::Result;
use clap::Parser;
use serde::Deserialize;
use serde_json::{Value, json};

use common::Kind;

/// Print canonical JSON without running the Perl oracle; recipe batches include usage.
#[derive(Parser)]
struct Args {
    #[arg(
        value_enum,
        required_unless_present_any = ["spec_batch", "batch"],
        conflicts_with_all = ["spec_batch", "batch"]
    )]
    kind: Option<Kind>,
    /// Directory containing case.toml and its inputs.
    #[arg(
        required_unless_present_any = ["spec_batch", "batch"],
        conflicts_with_all = ["spec_batch", "batch"]
    )]
    case: Option<PathBuf>,
    /// Read newline-delimited spec requests and report the work charged per case.
    #[arg(long)]
    spec_batch: bool,
    /// Read newline-delimited requests referring to local case directories.
    #[arg(long, conflicts_with = "spec_batch")]
    batch: bool,
    /// Include usage and elapsed_ns in a directory response.
    #[arg(long, requires = "case")]
    measure: bool,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let mut stdout = io::stdout().lock();
    if args.spec_batch {
        return common::spec_batch(io::stdin().lock(), stdout);
    }
    if args.batch {
        return batch(io::stdin().lock(), stdout);
    }
    let kind = args.kind.expect("clap requires a kind outside batch mode");
    let case = args.case.expect("clap requires a case outside batch mode");
    let output = match (kind, args.measure) {
        (Kind::Recipe, include_single) => common::dump_recipe_measured(&case, include_single)?,
        (kind, true) => measured(kind, &case)?,
        (kind, false) => common::dump(kind, &case)?,
    };
    serde_json::to_writer(&mut stdout, &output)?;
    stdout.write_all(b"\n")?;
    Ok(())
}

fn measured(kind: Kind, directory: &Path) -> Result<Value> {
    match kind {
        Kind::Recipe => common::dump_recipe_measured(directory, true),
        Kind::Spec => common::dump_spec_measured(directory),
        kind => Ok(Value::Object(serde_json::Map::from_iter([(
            "result".to_owned(),
            common::dump(kind, directory)?,
        )]))),
    }
}

#[derive(Deserialize)]
struct Request {
    kind: Kind,
    directory: PathBuf,
}

fn batch(mut input: impl BufRead, mut output: impl Write) -> Result<()> {
    let mut line = Vec::new();
    while input.read_until(b'\n', &mut line)? != 0 {
        let mut row: Value = serde_json::from_slice(&line).unwrap_or(Value::Null);
        let id = row
            .as_object_mut()
            .and_then(|row| row.remove("id"))
            .filter(Value::is_string);
        let result = if id.is_some() {
            serde_json::from_value::<Request>(row)
                .map_err(anyhow::Error::from)
                .and_then(|request| measured(request.kind, &request.directory))
        } else {
            Err(anyhow::anyhow!("invalid case request"))
        };
        let mut response = result.unwrap_or_else(|error| json!({"error": format!("{error:#}")}));
        response["id"] = id.unwrap_or(Value::Null);
        serde_json::to_writer(&mut output, &response)?;
        output.write_all(b"\n")?;
        output.flush()?;
        line.clear();
    }
    Ok(())
}
