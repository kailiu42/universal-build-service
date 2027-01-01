use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::Write as _;
use std::path::Path;

use anyhow::Result;
use serde::Serialize;

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Status {
    Pass,
    Mismatch,
    Error,
}

#[derive(Serialize)]
pub(crate) struct StepReport {
    scenario: String,
    step: String,
    phase: &'static str,
    pub(crate) status: Status,
    details: Vec<String>,
}

impl StepReport {
    pub(crate) fn new(scenario: &str, phase: &'static str, step: &str) -> Self {
        Self {
            scenario: scenario.to_owned(),
            step: step.to_owned(),
            phase,
            status: Status::Pass,
            details: Vec::new(),
        }
    }

    pub(crate) fn fail(&mut self, status: Status, detail: impl Into<String>) {
        self.status = status;
        self.details.push(detail.into());
    }
}

#[derive(Default, Serialize)]
pub(crate) struct Report {
    pub(crate) steps: Vec<StepReport>,
}

impl Report {
    pub(crate) fn exit_code(&self) -> u8 {
        self.steps
            .iter()
            .map(|step| match step.status {
                Status::Pass => 0,
                Status::Mismatch => 1,
                Status::Error => 2,
            })
            .max()
            .unwrap_or(0)
    }

    pub(crate) fn markdown(&self) -> String {
        let mut output = String::from("## UBS HTTP contract report\n\n");
        for step in &self.steps {
            let status = match step.status {
                Status::Pass => "pass",
                Status::Mismatch => "mismatch",
                Status::Error => "error",
            };
            let _ = writeln!(
                output,
                "- **{status}** — {}/{} ({})",
                step.scenario, step.step, step.phase
            );
            for detail in &step.details {
                let _ = writeln!(output, "    {detail}");
            }
        }
        output
    }

    pub(crate) fn write(&self, directory: &Path) -> Result<()> {
        fs::create_dir_all(directory)?;
        serde_json::to_writer_pretty(File::create(directory.join("report.json"))?, self)?;
        let markdown = self.markdown();
        fs::write(directory.join("report.md"), &markdown)?;
        if let Some(path) = std::env::var_os("GITHUB_STEP_SUMMARY") {
            OpenOptions::new()
                .append(true)
                .create(true)
                .open(path)?
                .write_all(markdown.as_bytes())?;
        }
        Ok(())
    }
}
