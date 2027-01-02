// SPDX-License-Identifier: Apache-2.0

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    num::NonZeroUsize,
    path::Path,
    process::Output,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::{
    cache,
    columns::{self, Obs, Runner, Session},
    input::{self, Inputs, Kind, Request, Selection, Shard},
};

pub(crate) struct Settings<'a> {
    pub(crate) repo: &'a Path,
    pub(crate) out: &'a Path,
    pub(crate) selection: Selection,
    pub(crate) limit: Option<NonZeroUsize>,
    pub(crate) shard: Shard,
    pub(crate) jobs: NonZeroUsize,
    pub(crate) revision: &'a str,
    pub(crate) seed: u64,
    pub(crate) timeout: NonZeroUsize,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Run {
    pub(crate) family: String,
    pub(crate) revision: String,
    pub(crate) cases: Vec<CaseResult>,
}

impl Run {
    pub(crate) fn save(&self, out: &Path) -> Result<()> {
        cache::write(&out.join("run.json"), self)
    }

    pub(crate) fn read(out: &Path) -> Result<Self> {
        let path = out.join("run.json");
        cache::read(&path)?.with_context(|| format!("no saved outcomes in {}", path.display()))
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct CaseResult {
    pub(crate) id: String,
    pub(crate) kind: String,
    pub(crate) profiles: Vec<String>,
    pub(crate) config_id: Option<String>,
    pub(crate) limit: bool,
    pub(crate) auxiliary: bool,
    pub(crate) expected: Option<Value>,
    pub(crate) obs: Outcome,
    pub(crate) legacy: Outcome,
    pub(crate) recipe: Outcome,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Measurement {
    pub(crate) usage: BTreeMap<String, u64>,
    pub(crate) elapsed_ns: Option<u64>,
    pub(crate) resource_limits: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum Outcome {
    Skipped,
    Timeout,
    Error {
        message: String,
        measurement: Measurement,
    },
    Success {
        result: Value,
        measurement: Measurement,
    },
}

impl Outcome {
    fn error(message: String) -> Self {
        Self::Error {
            message,
            measurement: Measurement::default(),
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
enum Mode {
    Spec,
    General,
    RecipeDirectory,
}

struct Batch<'a> {
    mode: Mode,
    config: Option<&'a Value>,
    rows: Vec<&'a Request>,
}

fn batches(inputs: &Inputs) -> Vec<Batch<'_>> {
    let mut groups: BTreeMap<(_, _, Option<&str>), Vec<_>> = BTreeMap::new();
    let mut batches = Vec::new();
    for row in &inputs.rows {
        if !row.split_ids.is_empty() {
            // Keep the oracle's per-recipe alarm for a corpus directory. Its
            // generic NDJSON alarm applies to a whole request, not each recipe.
            batches.push(Batch {
                mode: Mode::RecipeDirectory,
                config: None,
                rows: vec![row],
            });
        } else {
            let mode = if row.kind == Kind::Spec {
                Mode::Spec
            } else {
                Mode::General
            };
            groups
                .entry((mode, row.kind, row.config_id.as_deref()))
                .or_default()
                .push(row);
        }
    }
    for ((mode, _, config), mut rows) in groups {
        // Pop bounded chunks without copying references. A spec batch uses at
        // most one registered profile stack, safely below the protocol limit.
        let config = config.and_then(|id| inputs.config_sets.get(id));
        while !rows.is_empty() {
            let tail = rows.split_off(rows.len().saturating_sub(64));
            batches.push(Batch {
                mode,
                config,
                rows: tail,
            });
        }
    }
    batches
}

pub(crate) fn collect(settings: &Settings<'_>) -> Result<Run> {
    let session = Session::new(settings)?;
    let (family, inputs) = input::prepare(settings, &session)?;
    let mut ids = BTreeSet::new();
    for request in &inputs.rows {
        for id in result_ids(request) {
            ensure!(
                ids.insert((request.kind.name(), id)),
                "duplicate case {}/{id}",
                request.kind.name()
            );
        }
    }
    let obs = inputs
        .rows
        .iter()
        .any(|request| request.kind != Kind::Expand)
        .then(|| session.obs())
        .transpose()?;
    let cache = settings.repo.join("target/recipe-parity/cache");
    let legacy_cache = cache.join("legacy");
    let obs_cache = cache.join("obs");
    fs::create_dir_all(&legacy_cache)?;
    if obs.is_some() {
        fs::create_dir_all(&obs_cache)?;
    }
    let execution = Execution {
        session: &session,
        obs: obs.as_ref(),
        legacy_cache: &legacy_cache,
        obs_cache: &obs_cache,
        timeout: settings.timeout.get(),
    };
    let batches = batches(&inputs);
    let index = AtomicUsize::new(0);
    let worker_count = settings.jobs.get().min(batches.len());
    let mut cases = thread::scope(|scope| -> Result<Vec<CaseResult>> {
        let workers = (0..worker_count)
            .map(|_| {
                scope.spawn(|| -> Result<Vec<CaseResult>> {
                    let mut cases = Vec::new();
                    while let Some(batch) = batches.get(index.fetch_add(1, Ordering::Relaxed)) {
                        execution.batch(batch, &mut cases)?;
                    }
                    Ok(cases)
                })
            })
            .collect::<Vec<_>>();
        let mut cases = Vec::new();
        for worker in workers {
            cases.extend(
                worker
                    .join()
                    .map_err(|_| anyhow::anyhow!("parser worker panicked"))??,
            );
        }
        Ok(cases)
    })?;
    cases.sort_unstable_by(|left, right| (&left.kind, &left.id).cmp(&(&right.kind, &right.id)));
    Ok(Run {
        family,
        revision: session.revision,
        cases,
    })
}

fn result_ids(request: &Request) -> impl Iterator<Item = &str> {
    let ids: &[String] = if request.split_ids.is_empty() {
        std::slice::from_ref(&request.id)
    } else {
        &request.split_ids
    };
    ids.iter().map(String::as_str)
}

struct Execution<'a> {
    session: &'a Session,
    obs: Option<&'a Obs>,
    legacy_cache: &'a Path,
    obs_cache: &'a Path,
    timeout: usize,
}

impl Execution<'_> {
    fn batch(&self, batch: &Batch<'_>, cases: &mut Vec<CaseResult>) -> Result<()> {
        let mut obs = if let Some(obs) = self.obs {
            self.column(batch, Runner::Obs(obs), Some((self.obs_cache, &obs.tree)))?
        } else {
            BTreeMap::new()
        };
        let mut legacy = self.column(
            batch,
            Runner::Native(self.session.legacy()),
            Some((self.legacy_cache, &self.session.legacy_identity)),
        )?;
        let mut recipe = if let Some(bin) = &self.session.recipe {
            self.column(batch, Runner::Native(bin), None)?
        } else {
            BTreeMap::new()
        };
        for request in &batch.rows {
            let obs_rows = obs.remove(&request.id).unwrap_or_else(|| skipped(request));
            let legacy_rows = legacy
                .remove(&request.id)
                .with_context(|| format!("missing legacy outcome for {}", request.id))?;
            let recipe_rows = recipe
                .remove(&request.id)
                .unwrap_or_else(|| skipped(request));
            for (((id, obs), legacy), recipe) in result_ids(request)
                .zip(obs_rows)
                .zip(legacy_rows)
                .zip(recipe_rows)
            {
                cases.push(CaseResult {
                    id: id.to_owned(),
                    kind: request.kind.name().to_owned(),
                    profiles: request.profiles.clone(),
                    config_id: request.config_id.clone(),
                    limit: request.limit,
                    auxiliary: request.auxiliary,
                    expected: request.expected.clone(),
                    obs,
                    legacy,
                    recipe,
                });
            }
        }
        Ok(())
    }

    fn column(
        &self,
        batch: &Batch<'_>,
        runner: Runner<'_>,
        cache: Option<(&Path, &str)>,
    ) -> Result<BTreeMap<String, Vec<Outcome>>> {
        let obs = matches!(runner, Runner::Obs(_));
        let is_recipe = !obs && cache.is_none();
        let mut outcomes = BTreeMap::new();
        let mut pending = BTreeMap::new();
        for &row in &batch.rows {
            if row.kind == Kind::Expand && (obs || is_recipe) {
                continue;
            }
            let path = cache
                .map(|(dir, identity)| {
                    cache::key(identity, &row.wire).map(|key| dir.join(format!("{key}.json")))
                })
                .transpose()?;
            if let Some(path) = &path
                && let Some(value) = cache::read::<Vec<Outcome>>(path)?
            {
                ensure!(
                    value.len() == result_ids(row).count(),
                    "inconsistent cached outcomes in {}",
                    path.display()
                );
                outcomes.insert(row.id.clone(), value);
                continue;
            }
            pending.insert(row.id.as_str(), (row, path));
        }
        if pending.is_empty() {
            return Ok(outcomes);
        }
        let mode = match (batch.mode, obs) {
            (Mode::Spec, _) => "--spec-batch",
            (Mode::RecipeDirectory, true) => "recipe",
            _ => "--batch",
        };
        let native_rows = if !obs && batch.mode != Mode::Spec {
            pending
                .values()
                .map(|(row, _)| {
                    json!({
                        "id": row.id, "kind": row.kind.name(), "directory": row.directory,
                    })
                })
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let dir = &self.session.dir;
        let output = if native_rows.is_empty() {
            runner.execute(
                mode,
                batch
                    .config
                    .into_iter()
                    .chain(pending.values().map(|(row, _)| &row.wire)),
                dir,
                self.timeout,
            )
        } else {
            runner.execute(mode, &native_rows, dir, self.timeout)
        };
        let mut responses = match output {
            Ok(output) => decode_output(output, mode, pending.keys().copied()),
            Err(error) => Err(format!("subprocess transport failed: {error:#}")),
        };
        for (id, (row, path)) in pending {
            let (outcome, durable) = match &mut responses {
                Ok(responses) => match responses.values.remove(id) {
                    Some(value) => match normalize(row, value) {
                        Ok(outcomes) => (outcomes, !responses.timeout),
                        Err(error) => (
                            repeat(row, || {
                                Outcome::error(format!("invalid response for {id}: {error:#}"))
                            }),
                            false,
                        ),
                    },
                    None if responses.timeout => (repeat(row, || Outcome::Timeout), false),
                    None => (
                        repeat(row, || {
                            Outcome::error(format!("subprocess omitted response for {id}"))
                        }),
                        false,
                    ),
                },
                Err(error) => (repeat(row, || Outcome::error(error.clone())), false),
            };
            if durable
                && let Some(path) = path
                && outcome.iter().all(|row| !matches!(row, Outcome::Timeout))
            {
                cache::write(&path, &outcome)?;
            }
            outcomes.insert(id.to_owned(), outcome);
        }
        Ok(outcomes)
    }
}

fn repeat(request: &Request, mut f: impl FnMut() -> Outcome) -> Vec<Outcome> {
    result_ids(request).map(|_| f()).collect()
}

fn skipped(request: &Request) -> Vec<Outcome> {
    repeat(request, || Outcome::Skipped)
}

struct Responses {
    values: BTreeMap<String, Value>,
    timeout: bool,
}

fn decode_output<'a>(
    output: Output,
    mode: &str,
    ids: impl Iterator<Item = &'a str>,
) -> Result<Responses, String> {
    let timeout = columns::timed_out(&output);
    if !output.status.success() && !timeout {
        let error = String::from_utf8_lossy(&output.stderr);
        let detail: String = error.trim().chars().take(2048).collect();
        return Err(format!(
            "subprocess exited with {}: {detail}",
            output.status
        ));
    }
    let ids: BTreeSet<_> = ids.collect();
    let mut values = BTreeMap::new();
    if mode == "recipe" {
        if !timeout {
            let id = ids
                .first()
                .ok_or_else(|| "missing recipe request ID".to_owned())?;
            let result: Value = serde_json::from_slice(&output.stdout)
                .map_err(|error| format!("invalid recipe response: {error}"))?;
            values.insert((*id).to_owned(), json!({"result": result}));
        }
    } else {
        for (index, line) in output
            .stdout
            .split_inclusive(|&byte| byte == b'\n')
            .enumerate()
        {
            if timeout && !line.ends_with(b"\n") {
                break;
            }
            let value: Value = serde_json::from_slice(line).map_err(|error| {
                format!("invalid NDJSON response on line {}: {error}", index + 1)
            })?;
            if index == 0 && value["ready"] == 1 && value["protocol"] == 2 {
                continue;
            }
            let id = value["id"]
                .as_str()
                .ok_or_else(|| format!("missing response ID on line {}", index + 1))?;
            if !ids.contains(id) {
                return Err(format!("unexpected response ID {id:?}"));
            }
            if values.insert(id.to_owned(), value).is_some() {
                return Err(format!("duplicate response ID on line {}", index + 1));
            }
        }
    }
    Ok(Responses { values, timeout })
}

fn metric<T: Default + DeserializeOwned>(object: &mut Value, key: &str) -> Result<T> {
    match object.get_mut(key) {
        Some(value) => serde_json::from_value(value.take())
            .with_context(|| format!("invalid {key} measurement")),
        None => Ok(T::default()),
    }
}

fn each_metric<T: Default + DeserializeOwned>(
    object: &mut Value,
    key: &str,
    count: usize,
) -> Result<Vec<T>> {
    let values: Vec<T> = if object.get(key).is_some() {
        metric(object, key)?
    } else {
        (0..count).map(|_| T::default()).collect()
    };
    ensure!(values.len() == count, "wrong number of {key} measurements");
    Ok(values)
}

fn error_message(value: &Value) -> String {
    if let Some(text) = value.as_str() {
        return text.to_owned();
    }
    if let Some(bytes) = value.as_array()
        && let Some(bytes) = bytes
            .iter()
            .map(|byte| u8::try_from(byte.as_u64()?).ok())
            .collect::<Option<Vec<_>>>()
    {
        return String::from_utf8_lossy(&bytes).trim_end().to_owned();
    }
    value.to_string()
}

fn is_resource_limit(error: &Value) -> bool {
    let label = error.as_str().or_else(|| {
        ["kind", "code", "type"]
            .into_iter()
            .find_map(|key| error.get(key)?.as_str())
    });
    label.is_some_and(|text| {
        text == "ResourceLimit"
            || text == "resource_limit"
            || text.contains("resource limit exceeded")
    })
}

fn normalize(request: &Request, mut envelope: Value) -> Result<Vec<Outcome>> {
    ensure!(
        envelope.get("result").is_some()
            != (envelope.get("error").is_some() || envelope.get("failure").is_some()),
        "expected one of result or error"
    );
    let result = envelope.get_mut("result").map(Value::take);
    if let Some(result) = result {
        if !request.split_ids.is_empty() {
            return split(request, result, &mut envelope);
        }
        let measurement = Measurement {
            usage: metric(&mut envelope, "usage")?,
            elapsed_ns: metric(&mut envelope, "elapsed_ns")?,
            resource_limits: metric::<u64>(&mut envelope, "resource_limits")?
                .max(recipe_resource_limits(request.kind, &result)),
        };
        return Ok(vec![Outcome::Success {
            result,
            measurement,
        }]);
    }
    let error = envelope
        .get("error")
        .or_else(|| envelope.get("failure"))
        .context("missing response error")?;
    let message = error_message(error);
    if message == "spec case timed out"
        || message == "oracle case timed out"
        || error["kind"] == "Timeout"
        || error["code"] == "timeout"
    {
        return Ok(repeat(request, || Outcome::Timeout));
    }
    let resource_limit = is_resource_limit(error);
    let measurement = if request.split_ids.is_empty() {
        Measurement {
            usage: metric(&mut envelope, "usage")?,
            elapsed_ns: metric(&mut envelope, "elapsed_ns")?,
            resource_limits: metric::<u64>(&mut envelope, "resource_limits")?
                .max(u64::from(resource_limit)),
        }
    } else {
        Measurement {
            resource_limits: u64::from(resource_limit),
            ..Measurement::default()
        }
    };
    Ok(repeat(request, || Outcome::Error {
        message: message.clone(),
        measurement: measurement.clone(),
    }))
}

fn split(request: &Request, result: Value, envelope: &mut Value) -> Result<Vec<Outcome>> {
    let count = request.split_ids.len();
    let arches = serde_json::from_value::<BTreeMap<String, BTreeMap<String, Vec<Value>>>>(result)?;
    let expected_arches: Vec<String> = serde_json::from_value(request.wire["arches"].clone())?;
    ensure!(
        arches.len() == expected_arches.len()
            && expected_arches.iter().all(|arch| arches.contains_key(arch)),
        "recipe response architectures do not match request"
    );
    let mut individual = (0..count)
        .map(|_| serde_json::Map::new())
        .collect::<Vec<_>>();
    for (arch, mut row) in arches {
        let values = row
            .remove("recipes")
            .context("missing recipes in batch outcome")?;
        ensure!(
            values.len() == count,
            "recipe response count does not match request"
        );
        for (outcome, result) in individual.iter_mut().zip(values) {
            outcome.insert(arch.clone(), result);
        }
    }
    let usage = each_metric(envelope, "usage", count)?;
    let times = each_metric(envelope, "elapsed_ns", count)?;
    let limits = each_metric::<u64>(envelope, "resource_limits", count)?;
    Ok(individual
        .into_iter()
        .zip(usage)
        .zip(times)
        .zip(limits)
        .map(|(((result, usage), elapsed_ns), resource_limits)| {
            let result = Value::Object(result);
            let resource_limits =
                resource_limits.max(recipe_resource_limits(request.kind, &result));
            Outcome::Success {
                result,
                measurement: Measurement {
                    usage,
                    elapsed_ns,
                    resource_limits,
                },
            }
        })
        .collect())
}

fn recipe_resource_limits(kind: Kind, result: &Value) -> u64 {
    if kind != Kind::Recipe {
        return 0;
    }
    result.as_object().map_or(0, |arches| {
        arches
            .values()
            .filter(|arch| is_resource_limit(&arch["error"]))
            .count() as u64
    })
}

#[cfg(all(test, unix))]
mod tests {
    use std::{
        os::unix::process::ExitStatusExt as _,
        process::{ExitStatus, Output},
    };

    use super::decode_output;

    #[test]
    fn timeout_preserves_completed_rows_but_not_partial_json() -> anyhow::Result<()> {
        let output = Output {
            status: ExitStatus::from_raw(124 << 8),
            stdout: b"{\"id\":\"first\",\"result\":{}}\n{\"id\":\"second\"".to_vec(),
            stderr: Vec::new(),
        };
        let response = decode_output(output, "--spec-batch", ["first", "second"].into_iter())
            .map_err(anyhow::Error::msg)?;
        assert!(response.timeout);
        assert!(response.values.contains_key("first"));
        assert!(!response.values.contains_key("second"));
        Ok(())
    }
}
