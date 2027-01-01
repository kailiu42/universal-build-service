use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};

use crate::http::{Response, Target};
use crate::report::{Report, Status, StepReport};
use crate::scenario::{self, Body, Scenario, Step};
use crate::schema::{Validation, Validator};
use crate::{service_tree, token, xml};

pub(crate) struct Harness<'root> {
    root: &'root Path,
    validator: Validator,
}

impl<'root> Harness<'root> {
    pub(crate) fn new(root: &'root Path) -> Result<Self> {
        Ok(Self {
            root,
            validator: Validator::load(root)?,
        })
    }

    pub(crate) fn scenarios(&self, suites: &[String]) -> Result<Vec<Scenario>> {
        let scenarios = if suites.is_empty() {
            scenario::load_all(self.root)?
        } else {
            let mut selected = Vec::new();
            for suite in suites {
                selected.extend(scenario::load(self.root, suite)?);
            }
            selected
        };
        let mut ids = BTreeSet::new();
        for scenario in &scenarios {
            ensure!(
                ids.insert(&scenario.id),
                "duplicate scenario ID {}",
                scenario.id
            );
            for step in scenario
                .setup
                .iter()
                .chain(&scenario.steps)
                .chain(&scenario.teardown)
            {
                if let Some(schema) = &step.expect.schema {
                    self.validator
                        .require_named(schema)
                        .with_context(|| format!("{}/{}", scenario.id, step.name))?;
                }
                if let Some(operation) = &step.token {
                    for schema in operation.schemas() {
                        self.validator
                            .require_named(schema)
                            .with_context(|| format!("{}/{}", scenario.id, step.name))?;
                    }
                }
            }
        }
        Ok(scenarios)
    }

    pub(crate) async fn contract(&self, target: &str, suites: &[String]) -> Result<Report> {
        let scenarios = self.scenarios(suites)?;
        let path = if scenario::valid_component(target) && Path::new(target).extension().is_none() {
            self.root.join("targets").join(format!("{target}.toml"))
        } else {
            PathBuf::from(target)
        };
        let mut target =
            Target::load(&path).with_context(|| format!("load target {}", path.display()))?;
        let mut report = Report::default();
        for scenario in &scenarios {
            let mut execution = Execution {
                target: &mut target,
                scenario,
                validator: &self.validator,
                variables: BTreeMap::new(),
                tokens: token::Session::new(scenario.token_scope.as_deref(), &self.validator),
            };
            execution.run(&mut report).await;
        }
        Ok(report)
    }
}

struct Execution<'a> {
    target: &'a mut Target,
    scenario: &'a Scenario,
    validator: &'a Validator,
    variables: BTreeMap<String, String>,
    tokens: token::Session<'a>,
}

impl Execution<'_> {
    async fn run(&mut self, report: &mut Report) {
        let scenario = self.scenario;
        let setup_ok = self
            .phase(report, "setup", &scenario.setup, |_: Response| {})
            .await;
        if setup_ok {
            let mut observations = Vec::new();
            let verify_tree = service_tree::applies(scenario);
            let completed = self
                .phase(report, "check", &scenario.steps, |response| {
                    if verify_tree {
                        observations.push(response);
                    }
                })
                .await;
            if completed && verify_tree {
                let mut step = StepReport::new(&scenario.id, "check", "service-tree");
                if let Err(error) = service_tree::validate(scenario, &observations) {
                    step.fail(Status::Mismatch, format!("{error:#}"));
                }
                report.steps.push(step);
            }
        }
        self.phase(report, "teardown", &scenario.teardown, |_| {})
            .await;
    }

    async fn phase(
        &mut self,
        report: &mut Report,
        phase: &'static str,
        steps: &[Step],
        mut observe: impl FnMut(Response),
    ) -> bool {
        let mut success = true;
        for step in steps {
            let mut result = StepReport::new(&self.scenario.id, phase, &step.name);
            match self.check(step, &mut result).await {
                Ok(Some(response)) => observe(response),
                Ok(None) => {}
                Err(error) => result.fail(Status::Error, format!("{error:#}")),
            }
            if phase != "check" && result.status != Status::Pass {
                result.status = Status::Error;
            }
            success &= result.status == Status::Pass;
            report.steps.push(result);
            if !success && phase != "teardown" {
                break;
            }
        }
        success
    }

    async fn check(&mut self, step: &Step, result: &mut StepReport) -> Result<Option<Response>> {
        let directory = &self.scenario.directory;
        let response = crate::poll::execute(
            self.target,
            step,
            directory,
            &self.variables,
            &mut self.tokens,
        )
        .await?;
        let expected = &step.expect;
        if expected.allow_not_found && response.status == 404 {
            return Ok(Some(response));
        }
        match expected.status {
            Some(status) if response.status != status => {
                result.fail(
                    Status::Mismatch,
                    format!("expected HTTP {status}, got HTTP {}", response.status),
                );
            }
            None if !(200..300).contains(&response.status) => {
                result.fail(Status::Mismatch, format!("got HTTP {}", response.status));
            }
            _ => {}
        }
        if result.status != Status::Pass {
            return Ok(None);
        }
        if let Some(media_type) = &expected.media_type
            && response.media_type.as_ref() != Some(media_type)
        {
            result.fail(
                Status::Mismatch,
                format!("expected response media type {media_type}"),
            );
        }
        if let Some(code) = &expected.error_code
            && (response
                .body
                .as_deref()
                .and_then(|body| xml::capture(body, "/status/@code").ok())
                .as_ref()
                != Some(code)
                || response.headers.get(token::ERROR_CODE).map(Vec::as_slice)
                    != Some(std::slice::from_ref(code)))
        {
            result.fail(
                Status::Mismatch,
                "unexpected XML status or X-Opensuse-Errorcode",
            );
        }
        if let Some(md5) = &expected.body_md5
            && response.md5.as_ref() != Some(md5)
        {
            result.fail(
                Status::Mismatch,
                "response bytes do not match expected checksum",
            );
        }
        if let Some(file) = &expected.body_file {
            let bytes = fs::read(scenario::resolve_body_file(directory, file)?)
                .context("reading expected response file")?;
            if response.body.as_deref() != Some(bytes.as_slice()) {
                result.fail(
                    Status::Mismatch,
                    "response bytes do not match expected file",
                );
            }
        }
        if let Some(text) = &expected.body_contains
            && !response
                .body
                .as_deref()
                .and_then(|bytes| std::str::from_utf8(bytes).ok())
                .is_some_and(|body| body.contains(text))
        {
            result.fail(
                Status::Mismatch,
                "response text does not contain expected content",
            );
        }
        if let Some(size) = expected.body_size
            && response.size != size
        {
            result.fail(
                Status::Mismatch,
                format!("expected a response of {size} bytes"),
            );
        }
        if let Some(members) = &expected.members {
            let archive = response.body.as_deref();
            let mut index = 0;
            let checked = archive
                .context("archive exceeds the retention limit")
                .and_then(|archive| {
                    crate::cpio::for_each_member(archive, |name, data| {
                        let member = members
                            .get(index)
                            .context("unexpected extra archive member")?;
                        index += 1;
                        ensure!(
                            member.name == name,
                            "expected archive member {}",
                            member.name
                        );
                        if let Some(file) = &member.body_file {
                            let bytes = fs::read(scenario::resolve_body_file(directory, file)?)
                                .context("reading expected member file")?;
                            ensure!(
                                data == bytes,
                                "archive member {} bytes do not match",
                                member.name
                            );
                        }
                        if let Some(needle) = &member.body_contains {
                            ensure!(
                                std::str::from_utf8(data).is_ok_and(|text| text.contains(needle)),
                                "archive member {} does not contain expected text",
                                member.name
                            );
                        }
                        Ok(())
                    })
                });
            if let Err(error) = checked {
                result.fail(Status::Mismatch, format!("{error:#}"));
            } else if index != members.len() {
                result.fail(Status::Mismatch, "archive is missing expected members");
            }
        }
        if matches!(step.body, Body::Xml) || expected.schema.is_some() {
            let Some(body) = response.body.as_deref() else {
                result.fail(Status::Mismatch, "XML response exceeds the retention limit");
                return Ok(None);
            };
            if let Some(schema) = &expected.schema
                && let Validation::Invalid(reason) = self.validator.validate_named(schema, body)?
            {
                result.fail(Status::Mismatch, reason);
                return Ok(None);
            }
            let conditions = expected
                .xml
                .iter()
                .map(|predicate| predicate.compile())
                .collect::<Result<Vec<_>>>()?;
            match xml::first_unmet(body, &conditions) {
                Ok(Some(index)) => result.fail(
                    Status::Mismatch,
                    format!(
                        "response violates an XML predicate at {}",
                        expected.xml[index].selector
                    ),
                ),
                Err(_) => result.fail(Status::Mismatch, "response is not valid XML"),
                Ok(None) => {}
            }
            if result.status == Status::Pass {
                for (key, selector) in &step.capture {
                    match xml::capture(body, selector) {
                        Ok(value) => {
                            self.variables.insert(key.clone(), value);
                        }
                        Err(_) => {
                            result.fail(
                                Status::Mismatch,
                                format!("could not capture exactly one value for {key}"),
                            );
                        }
                    }
                }
            }
        }
        Ok((result.status == Status::Pass).then_some(response))
    }
}
