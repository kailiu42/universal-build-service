use std::collections::{BTreeMap, btree_map::Entry};
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde::Serialize;
use thiserror::Error;

#[expect(
    dead_code,
    reason = "the runner validates complete inputs before resolver operations are implemented"
)]
#[path = "case_runner/protocol.rs"]
mod protocol;

use protocol::Case;

#[derive(Debug, Error)]
enum RunnerError {
    #[error("usage: case-runner [--workdir DIR]")]
    Usage,
    #[error("invalid case input: {0}")]
    Input(#[source] serde_json::Error),
    #[error("duplicate case name {0:?}")]
    DuplicateName(String),
    #[error("cannot write case results: {0}")]
    Output(#[source] serde_json::Error),
    #[error("cannot write case results: {0}")]
    OutputIo(#[source] io::Error),
    #[error("cannot write diagnostics: {0}")]
    Diagnostics(#[source] io::Error),
}

#[derive(Serialize)]
struct Unsupported {
    unsupported: &'static str,
}

fn workdir(mut args: impl Iterator<Item = OsString>) -> Result<PathBuf, RunnerError> {
    match args.next() {
        None => Ok(PathBuf::from(".")),
        Some(option) if option == "--workdir" => {
            let path = args.next().filter(|path| !path.is_empty());
            match path {
                Some(path) if args.next().is_none() => Ok(path.into()),
                _ => Err(RunnerError::Usage),
            }
        }
        Some(_) => Err(RunnerError::Usage),
    }
}

fn dispatch<'a>(
    cases: &'a [Case],
    _workdir: &Path,
) -> Result<BTreeMap<&'a str, Unsupported>, RunnerError> {
    let mut results = BTreeMap::new();
    for case in cases {
        let (name, kind) = case.identity();
        match results.entry(name) {
            Entry::Vacant(entry) => entry.insert(Unsupported { unsupported: kind }),
            Entry::Occupied(_) => return Err(RunnerError::DuplicateName(name.to_owned())),
        };
    }
    Ok(results)
}

fn run(
    args: impl Iterator<Item = OsString>,
    stdin: impl Read,
    mut stdout: impl Write,
    mut stderr: impl Write,
) -> Result<ExitCode, RunnerError> {
    let workdir = workdir(args)?;
    let cases: Vec<Case> = serde_json::from_reader(stdin).map_err(RunnerError::Input)?;
    let results = dispatch(&cases, &workdir)?;

    serde_json::to_writer(&mut stdout, &results).map_err(RunnerError::Output)?;
    stdout
        .write_all(b"\n")
        .and_then(|()| stdout.flush())
        .map_err(RunnerError::OutputIo)?;

    if results.is_empty() {
        return Ok(ExitCode::SUCCESS);
    }
    let mut counts = BTreeMap::new();
    for result in results.values() {
        *counts.entry(result.unsupported).or_insert(0usize) += 1;
    }
    writeln!(stderr, "unsupported cases ({} total):", results.len())
        .map_err(RunnerError::Diagnostics)?;
    for (kind, count) in counts {
        writeln!(stderr, "  {kind}: {count}").map_err(RunnerError::Diagnostics)?;
    }
    Ok(ExitCode::from(2))
}

fn main() -> ExitCode {
    match run(
        std::env::args_os().skip(1),
        io::stdin().lock(),
        io::stdout().lock(),
        io::stderr().lock(),
    ) {
        Ok(status) => status,
        Err(error) => {
            let _ = writeln!(io::stderr().lock(), "case-runner: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
#[path = "case_runner/tests.rs"]
mod tests;
