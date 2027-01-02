use std::{
    collections::BTreeMap,
    io::{self, Write},
};

use anyhow::Result;
use serde::Serialize;

use crate::architecture;

#[derive(Serialize)]
pub(crate) struct ChangePlan<'a> {
    pub(crate) schema: u8,
    pub(crate) helm: bool,
    pub(crate) seed: bool,
    pub(crate) proto: bool,
    pub(crate) fuzz: bool,
    pub(crate) loom: bool,
    pub(crate) miri: bool,
    pub(crate) asan_solv: bool,
    pub(crate) solver_corpus: bool,
    pub(crate) source_corpus: bool,
    pub(crate) builder_corpus: bool,
    pub(crate) podman_smoke: bool,
    pub(crate) rust_tests: bool,
    pub(crate) recipe_corpus: bool,
    pub(crate) binary_corpus: bool,
    pub(crate) xml_corpus: bool,
    pub(crate) rpm_changelog: bool,
    pub(crate) package_diff: bool,
    pub(crate) reasons: BTreeMap<&'static str, &'a str>,
}

pub(crate) fn print() -> Result<()> {
    let input = io::read_to_string(io::stdin().lock())?;
    let plan = architecture::change_plan(&input)?;
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, &plan)?;
    writeln!(output)?;
    Ok(())
}
