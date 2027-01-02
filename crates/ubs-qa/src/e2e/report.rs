use std::fs;
use std::path::Path;

use anyhow::Result;
use clap::ValueEnum;
use serde::Serialize;

use super::{Scenario, corpus::Lane};

const HOST_PODMAN: &str = "host-podman";

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Status {
    Pass,
    Fail,
    Skipped,
    #[serde(rename = "not_run")]
    NotRun,
}

#[derive(Serialize)]
struct Entry {
    id: &'static str,
    status: Status,
    detail: String,
}

#[derive(Default, Serialize)]
pub(super) struct Report {
    #[serde(skip_serializing_if = "Option::is_none")]
    platform: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lane: Option<String>,
    steps: Vec<Entry>,
}

impl Report {
    pub(super) fn new(lane: Option<Lane>) -> Self {
        Self {
            platform: lane.map(|_| HOST_PODMAN),
            lane: lane
                .and_then(|lane| lane.to_possible_value())
                .map(|value| value.get_name().to_owned()),
            ..Self::default()
        }
    }

    pub(super) fn passed(&self, id: &str) -> bool {
        self.steps
            .iter()
            .any(|s| s.id == id && s.status == Status::Pass)
    }

    pub(super) fn failed(&self) -> bool {
        self.steps.iter().any(|s| s.status == Status::Fail)
    }

    pub(super) fn skip(&mut self, id: &'static str, dependency: &str) {
        self.steps.push(Entry {
            id,
            status: Status::Skipped,
            detail: format!("requires {dependency}"),
        });
    }

    pub(super) fn not_run(&mut self, id: &'static str, detail: &str) {
        self.steps.push(Entry {
            id,
            status: Status::NotRun,
            detail: detail.into(),
        });
    }

    pub(super) fn record(&mut self, id: &'static str, error: Option<String>) {
        let (status, detail) = match error {
            None => (Status::Pass, String::new()),
            Some(error) => (Status::Fail, error),
        };
        self.steps.push(Entry { id, status, detail });
    }

    pub(super) fn write(&self, dir: &Path, scenario: Scenario) -> Result<()> {
        fs::write(dir.join("report.json"), serde_json::to_vec_pretty(self)?)?;
        let platform = self.platform.unwrap_or_else(|| {
            if scenario.uses_pod_worker() {
                "K3s"
            } else {
                "kind"
            }
        });
        let lane = self
            .lane
            .as_deref()
            .map_or_else(String::new, |lane| format!(" ({lane})"));
        let mut md = format!(
            "# {platform} {scenario:?}{lane} lifecycle\n\n| Step | Status | Detail |\n| --- | --- | --- |\n",
        );
        for entry in &self.steps {
            let detail = entry.detail.replace('|', "\\|").replace(['\r', '\n'], " ");
            md.push_str(&format!(
                "| `{}` | {} | {} |\n",
                entry.id,
                format!("{:?}", entry.status).to_uppercase(),
                detail
            ));
        }
        fs::write(dir.join("report.md"), md)?;
        Ok(())
    }
}
