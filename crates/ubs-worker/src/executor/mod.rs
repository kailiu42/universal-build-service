//! Prepare and supervise Package builds.

pub(crate) mod args;
mod log;
pub(crate) mod meta;
pub(crate) mod native;
pub(crate) mod native_inputs;
pub(crate) mod observations;
pub(crate) mod pesign;
pub(crate) mod podman;
pub(crate) mod recipe;
pub(crate) mod result_metadata;
pub(crate) mod results;
pub(crate) mod vm;

use std::{collections::BTreeMap, path::PathBuf};

use anyhow::Result;
use ubs_model::xml::BuildInfo;
use ubs_proto::worker::v1::{BootFailure, JobOutcome, ResourceTelemetry};

use crate::{config::WorkerConfig, resources::Execution, slot::DrainCause};

pub(crate) use args::BuildPlan;
pub(crate) use log::{append_log, input_fetch, note};
pub(crate) use result_metadata::BuildClock;
pub(crate) use vm::{VmType, clear_root};

pub(crate) fn record_package_budget(run: &str, budget: ubs_builder::core::Budget) {
    tracing::debug!(
        run,
        memory_bytes = budget.memory_bytes,
        disk_bytes = budget.disk_bytes,
        cpu_limit_millis = budget.cpu_limit_millis,
        jobs = budget.jobs,
        "applying Package build limits"
    );
}

pub(crate) fn validate<'a>(
    config: &WorkerConfig,
    info: &'a BuildInfo,
    pesign_admitted: bool,
    execution: Execution,
) -> Result<BuildPlan<'a>> {
    if execution == Execution::RootlessPodman {
        podman::validate(config, info, pesign_admitted)
    } else {
        args::validate(config, info, pesign_admitted, execution)
    }
}

#[derive(Debug)]
pub(crate) struct BuildResult {
    pub(crate) outcome: JobOutcome,
    pub(crate) files: BTreeMap<String, PathBuf>,
    pub(crate) drain: Option<BuildDrain>,
    pub(crate) telemetry: Option<ResourceTelemetry>,
    pub(crate) boot_failure: Option<BootFailure>,
}

#[derive(Debug)]
pub(crate) enum BuildDrain {
    ClearRoot(DrainCause),
    RetainRoot(DrainCause),
}

impl BuildResult {
    pub(crate) fn empty(outcome: JobOutcome) -> Self {
        Self {
            outcome,
            files: BTreeMap::new(),
            drain: None,
            telemetry: None,
            boot_failure: None,
        }
    }
}
