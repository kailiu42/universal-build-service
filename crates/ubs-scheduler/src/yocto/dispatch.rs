//! Prepare and enqueue at most one execution of a settled plan.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU16;

use anyhow::{Context as _, Result};
use futures_util::{StreamExt as _, TryStreamExt as _, stream};
use serde::Deserialize as _;
use sqlx::{PgConnection, PgPool, PgTransaction};
use ubs_db::build::scheduling::SchedulingTarget;
use ubs_db::build::{SchedulerEpoch, prpa_state::PrpaStateUpdate};
use ubs_db::yocto::{
    check_rules::{self, CheckRules, CheckRulesError},
    config, domains,
    planning::{self, InputAction, InstalledPlan, Reconcile, Snapshot, TaskState},
    projects, rebuilds,
    results::{self, YoctoResultState},
    tasks,
};
use ubs_model::types::{
    FlagKind, FlagState, MultibuildName, PackageCode, PackageName, RepoStateCode, Sha256,
};
use ubs_model::yocto::{
    LayerPath, YoctoConfig, YoctoExecution, YoctoInputKind, YoctoInputRef, YoctoJobMode,
    YoctoJobSpec, YoctoLayerRef, YoctoPlanUnit, YoctoSchemaVersion, YoctoSnapshotRef,
};
use ubs_proto::yocto::{
    YoctoTaskError, grant_budget, task_budget, validate_check_disabled_units_in_closure,
};
use ubs_storage_client::{
    StorageClient,
    cache::{CacheClass, CacheKey},
};
use ubs_yocto::{context::ContextInputs, impact, plan::ValidatedPlan, result::Activity};

use super::{
    ATTEMPTS, Check, Recheck, YoctoOptions, current, ingest, plan_state, publication, publish,
    recover,
};
use crate::core::flags;

pub(super) struct Dispatch<'a> {
    pub pool: &'a PgPool,
    pub options: &'a YoctoOptions,
    pub epoch: &'a SchedulerEpoch,
    pub target: &'a SchedulingTarget,
}

impl Dispatch<'_> {
    pub(super) async fn resume(
        &self,
        storage: &StorageClient,
        view: &Snapshot,
        domain: i64,
        next: Recheck,
    ) -> Result<Option<Check>> {
        let Some((installed, context_id)) = current(view) else {
            return Ok(None);
        };
        let Some(blob) = &installed.blob_sha256 else {
            return Ok(None);
        };
        let mut conn = self.pool.acquire().await?;
        if fetch_pending(latest_fetch(&mut conn, installed.id).await?) {
            return Ok(Some(recover()));
        }
        let context = tasks::context(&mut conn, context_id)
            .await?
            .context("installed Yocto plan context is missing")?;
        drop(conn);
        let input = ContextInputs::deserialize(&context.inputs)
            .map_err(|_| anyhow::anyhow!("invalid immutable Yocto plan context"))?;
        if input.domain_id != domain {
            return Ok(None);
        }
        let plan = ingest::installed(
            self.options,
            storage,
            self.pool,
            installed,
            &context,
            blob,
            &input,
        )
        .await?;
        self.run(view, input, &plan, next, probe_downloads)
            .await
            .map(Some)
    }

    pub(super) async fn run(
        &self,
        view: &Snapshot,
        input: ContextInputs,
        plan: &ValidatedPlan,
        next: Recheck,
        probe: impl for<'a> AsyncFnOnce(
            &'a YoctoOptions,
            &'a [i64],
            BTreeSet<&'a LayerPath>,
        ) -> Result<Downloads>,
    ) -> Result<Check> {
        let Some((installed, context_id)) = current(view) else {
            return Ok(recover());
        };
        let Some(blob) = &installed.blob_sha256 else {
            return Ok(recover());
        };
        let target = &self.target.target;
        let mut conn = self.pool.acquire().await?;
        if results::unsettled_job(&mut conn, target).await? {
            return Ok(recover());
        }
        let rows = results::unit_results(&mut conn, target).await?;
        // Project the attempt, including any confirmations from a read-only
        // review. Signature drift never makes a dispatched plan runnable.
        if installed.dispatched {
            let settled: Vec<_> = rows
                .iter()
                .filter(|row| row.plan_id == installed.id)
                .map(|row| &row.result)
                .cloned()
                .collect();
            drop(conn);
            let mut state = plan_state(plan, installed.id, &super::history(rows), &BTreeMap::new());
            for result in settled {
                if let Some(status) = state.packstatus.packages.get_mut(&result.unit) {
                    status.code = match result.state {
                        YoctoResultState::Succeeded => PackageCode::Succeeded,
                        YoctoResultState::Finished => PackageCode::Finished,
                        YoctoResultState::Failed => PackageCode::Failed,
                        YoctoResultState::Blocked => PackageCode::Blocked,
                    };
                    status.details = result.details;
                }
            }
            return self
                .apply(
                    view,
                    (installed, context_id),
                    plan,
                    state,
                    Write::Projection,
                    next,
                )
                .await;
        }
        let fetch = latest_fetch(&mut conn, installed.id).await?;
        if fetch_pending(fetch) {
            return Ok(recover());
        }
        let rebuilds = rebuilds::pending_rebuilds(&mut conn, target)
            .await?
            .into_iter()
            .map(|(unit, _)| unit)
            .collect();
        let history = super::history(rows);
        let impact = impact::analyze(plan, &history, &rebuilds);
        let mut activity = BTreeMap::new();
        let mut failure = None;
        let build = if impact.changed().is_empty() {
            None
        } else {
            let revision = config::get(&mut conn, self.target.project_id, Some(input.config_rev))
                .await?
                .context("missing frozen Yocto configuration revision")?;
            let feed_enabled = YoctoConfig::parse(&revision.content)?
                .feed
                .is_some_and(|feed| feed.enabled);
            Some((
                domain_chain(&mut conn, input.domain_id).await?,
                feed_enabled,
            ))
        };
        drop(conn);
        let write = if let Some((chain, feed_enabled)) = build {
            let domain = input.domain_id;
            let execution = execution(input, installed.context_digest.clone(), chain, feed_enabled);
            if grant_budget(&execution).is_err() {
                failure = Some("exceeds capability limits");
                Write::Projection
            } else {
                let paths = plan
                    .topological()
                    .filter(|unit| unit.skip_reason.is_none())
                    .flat_map(|unit| required_downloads(unit, impact.is_forced(&unit.unit)))
                    .collect();
                let mut downloads = probe(self.options, &execution.domain_chain, paths).await?;
                if fetch.is_none() && !downloads.missing.is_empty() {
                    activity = waiting_for_fetch(plan, &downloads.missing);
                    Write::Fetch(execution.domain_chain)
                } else {
                    downloads.inputs.push(YoctoInputRef {
                        domain,
                        kind: YoctoInputKind::Plan,
                        path: format!("{blob}.json.zst"),
                        sha256: blob.clone(),
                    });
                    let job = build_job(installed.id, execution, plan, &impact, downloads.inputs);
                    activity.extend(
                        job.units
                            .iter()
                            .cloned()
                            .map(|unit| (unit, Activity::Queued)),
                    );
                    Write::Enqueue(Box::new(job))
                }
            }
        } else {
            Write::Projection
        };
        let mut state = plan_state(plan, installed.id, &history, &activity);
        if let Some(details) = failure {
            reject(&mut state, impact.changed().iter().copied(), details);
        }
        self.apply(view, (installed, context_id), plan, state, write, next)
            .await
    }

    async fn apply(
        &self,
        view: &Snapshot,
        (installed, context_id): (&InstalledPlan, i64),
        plan: &ValidatedPlan,
        mut state: PrpaStateUpdate,
        mut write: Write,
        next: Recheck,
    ) -> Result<Check> {
        let target = &self.target.target;
        let mut tx = self.pool.begin().await?;
        // Fence the exact planning snapshot after doing cache and source I/O.
        if planning::reconcile(
            &mut tx,
            self.epoch,
            target,
            Some(view.version.clone()),
            InputAction::Resume,
            ATTEMPTS,
        )
        .await?
            != Reconcile::Unchanged
            || results::unsettled_job(&mut tx, target).await?
        {
            return Ok(recover());
        }
        let fetch = latest_fetch(&mut tx, installed.id).await?;
        if fetch_pending(fetch) || (matches!(&write, Write::Fetch(_)) && fetch.is_some()) {
            return Ok(recover());
        }
        let chain = match &write {
            Write::Projection => None,
            Write::Fetch(chain) => Some(chain),
            Write::Enqueue(job) => job
                .spec
                .execution
                .as_ref()
                .map(|execution| &execution.domain_chain),
        };
        if let Some(chain) = chain {
            // Do not commit cache probes from an obsolete trust domain or lineage.
            let domain = chain[0];
            if !projects::by_project(&mut tx, self.target.project_id)
                .await?
                .is_some_and(|project| project.domain_id == Some(domain))
                || &domain_chain(&mut tx, domain).await? != chain
            {
                return Ok(recover());
            }
        }
        if let Write::Enqueue(job) = &mut write {
            match freeze_checks(&mut tx, self.target, plan, job).await {
                Ok(()) => {}
                Err(FreezeError::Rejected(details)) => {
                    reject(&mut state, job.units.iter(), details);
                    write = Write::Projection;
                }
                Err(FreezeError::Rules(error)) => return Err(error.into()),
            }
        }
        let next = match write {
            Write::Projection => {
                // No executable work remains at this generation; blocked
                // units may still explain a terminal dependency failure.
                if state.state != RepoStateCode::from("unresolvable") {
                    state.state = RepoStateCode::Finished;
                }
                publication::checkpoint(
                    &mut tx,
                    self.target,
                    installed,
                    context_id,
                    plan,
                    &mut state,
                )
                .await?;
                next
            }
            Write::Fetch(_) => {
                let attempts = u16::try_from(self.options.fetch_attempts)
                    .ok()
                    .and_then(NonZeroU16::new)
                    .context("Yocto fetch attempts must fit a positive u16")?;
                if tasks::enqueue_fetch(&mut tx, target, installed.id, attempts)
                    .await?
                    .is_none()
                {
                    return Ok(recover());
                }
                Recheck::Recover
            }
            Write::Enqueue(job) => {
                let name = format!("_yocto_build-{}", installed.id);
                let ids = results::enqueue_wave(
                    &mut tx,
                    self.epoch,
                    target,
                    &job.spec,
                    &[results::YoctoWaveJob {
                        job_name: &name,
                        units: &job.units,
                        dispatch_score: 0.0,
                    }],
                )
                .await?;
                state.lastcheck = Some(serde_json::json!({
                    "yocto_plan_id": installed.id,
                    "yocto_job_id": ids[0],
                }));
                tracing::debug!(
                    plan_id = installed.id,
                    units = job.units.len(),
                    "Yocto build enqueued"
                );
                Recheck::Recover
            }
        };
        publish(tx, self.epoch, self.target, Some(state), next).await
    }
}

enum Write {
    Projection,
    Fetch(Vec<i64>),
    Enqueue(Box<FrozenJob>),
}

fn reject<'a>(
    state: &mut PrpaStateUpdate,
    changed: impl IntoIterator<Item = &'a MultibuildName>,
    details: &str,
) {
    for name in changed {
        if let Some(status) = state.packstatus.packages.get_mut(name) {
            status.code = PackageCode::Failed;
            status.details = Some(details.to_owned());
        }
    }
}

struct FrozenJob {
    units: Vec<MultibuildName>,
    spec: YoctoJobSpec,
}

fn required_downloads(unit: &YoctoPlanUnit, forced: bool) -> impl Iterator<Item = &LayerPath> {
    unit.downloads.iter().filter_map(move |download| {
        let path = &download.filename;
        (forced || !unit.missing_sstate.is_empty() || path.as_str().starts_with("uninative/"))
            .then_some(path)
    })
}

fn build_job(
    plan_id: i64,
    execution: YoctoExecution,
    plan: &ValidatedPlan,
    impact: &impact::Impact<'_>,
    inputs: Vec<YoctoInputRef>,
) -> FrozenJob {
    let units = plan
        .topological()
        .filter(|unit| unit.skip_reason.is_none())
        .map(|unit| unit.unit.clone())
        .collect();
    let ignore_sstate = impact
        .changed()
        .iter()
        .filter(|unit| impact.is_forced(unit))
        .filter_map(|unit| plan.unit(unit))
        .map(|unit| unit.pn.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    FrozenJob {
        units,
        spec: YoctoJobSpec {
            version: YoctoSchemaVersion::V1,
            plan_id,
            mode: YoctoJobMode::Batch,
            mode_reason: None,
            execution: Some(execution),
            inputs,
            ignore_sstate,
            check_disabled_units: Vec::new(),
        },
    }
}

#[derive(Debug, thiserror::Error)]
enum FreezeError {
    #[error("{0}")]
    Rejected(&'static str),
    #[error(transparent)]
    Rules(CheckRulesError),
}

const INVALID_CLOSURE: &str = "invalid Yocto execution closure";
const INVALID_SPEC: &str = "invalid Yocto job specification";

async fn freeze_checks(
    tx: &mut PgTransaction<'_>,
    target: &SchedulingTarget,
    plan: &ValidatedPlan,
    job: &mut FrozenJob,
) -> std::result::Result<(), FreezeError> {
    let packages = logical_mothers(plan).map_err(FreezeError::Rejected)?;
    let rules = check_rules::snapshot(tx, target.project_id, &packages)
        .await
        .map_err(|error| match error {
            CheckRulesError::Metadata(_) | CheckRulesError::InvalidPackageName(_) => {
                FreezeError::Rejected("invalid Yocto check rules")
            }
            error => FreezeError::Rules(error),
        })?;
    if !rules.unmatched.is_empty() {
        return Err(FreezeError::Rejected("unmatched Yocto package check rules"));
    }
    let closure = job.units.iter().collect::<BTreeSet<_>>();
    job.spec.check_disabled_units = check_exclusions(target, &rules, &closure);
    job.spec
        .validate()
        .map_err(|_| FreezeError::Rejected(INVALID_SPEC))?;
    validate_check_disabled_units_in_closure(&job.spec, |unit| closure.contains(unit))
        .map_err(|_| FreezeError::Rejected(INVALID_CLOSURE))?;
    task_budget(&job.spec, &job.units).map_err(|error| match error {
        YoctoTaskError::TooLarge(_) => FreezeError::Rejected("exceeds worker message limit"),
        _ => FreezeError::Rejected(INVALID_SPEC),
    })
}

fn logical_mother(unit: &MultibuildName) -> &str {
    let name = unit.as_str();
    name.split_once(':').map_or(name, |(mother, _)| mother)
}

fn logical_mothers(plan: &ValidatedPlan) -> std::result::Result<Vec<PackageName>, &'static str> {
    let mut recipes = BTreeMap::new();
    for unit in &plan.output().units {
        let mother = logical_mother(&unit.unit);
        let recipe = (&unit.layer, &unit.recipe_path);
        if *recipes.entry(mother).or_insert(recipe) != recipe {
            return Err("ambiguous Yocto logical package mother");
        }
    }
    recipes
        .into_keys()
        .map(|mother| mother.parse().map_err(|_| INVALID_CLOSURE))
        .collect()
}

fn check_exclusions(
    target: &SchedulingTarget,
    rules: &CheckRules,
    closure: &BTreeSet<&MultibuildName>,
) -> Vec<MultibuildName> {
    let enabled = |rules, default| {
        flags::enabled(
            rules,
            FlagKind::Check,
            &target.repository,
            &target.target.arch,
            default,
        )
    };
    let inherited = enabled(rules.project.as_slice(), FlagState::Enable);
    closure
        .iter()
        .copied()
        .filter(|name| {
            !rules
                .packages
                .get(logical_mother(name))
                .map_or(inherited, |rules| enabled(rules, flags::state(inherited)))
        })
        .cloned()
        .collect()
}

fn waiting_for_fetch(
    plan: &ValidatedPlan,
    missing: &BTreeSet<String>,
) -> BTreeMap<MultibuildName, Activity<'static>> {
    let uninative = missing.iter().any(|path| path.starts_with("uninative/"));
    plan.topological()
        .filter(|unit| {
            unit.skip_reason.is_none()
                && (uninative
                    || unit
                        .downloads
                        .iter()
                        .any(|download| missing.contains(download.filename.as_str())))
        })
        .map(|unit| (unit.unit.clone(), Activity::Fetching))
        .collect()
}

async fn latest_fetch(conn: &mut PgConnection, plan_id: i64) -> Result<Option<TaskState>> {
    Ok(tasks::latest_fetch_for_plan(conn, plan_id)
        .await?
        .map(|(_, state)| state))
}

fn fetch_pending(state: Option<TaskState>) -> bool {
    matches!(state, Some(TaskState::Pending | TaskState::Running))
}

async fn domain_chain(conn: &mut PgConnection, domain: i64) -> Result<Vec<i64>> {
    Ok(std::iter::once(domain)
        .chain(
            domains::ancestors(conn, domain)
                .await?
                .into_iter()
                .map(|parent| parent.id),
        )
        .collect())
}

fn execution(
    input: ContextInputs,
    context_digest: Sha256,
    domain_chain: Vec<i64>,
    feed_enabled: bool,
) -> YoctoExecution {
    YoctoExecution {
        release: input.release,
        executor_image: input.executor_image,
        context_digest,
        bitbake: YoctoSnapshotRef {
            project: input.bitbake.project,
            snapshot_id: input.bitbake.snapshot_id,
            commit: input.bitbake.commit,
        },
        core_project: input.core_project,
        layers: input
            .layers
            .into_iter()
            .map(|layer| YoctoLayerRef {
                project: layer.project,
                snapshot_id: layer.snapshot_id,
                commit: layer.commit,
                subdir: layer.subdir,
                mount: layer.mount,
            })
            .collect(),
        machine: input.machine,
        distro: input.distro,
        local_conf: input.local_conf,
        targets: input.targets,
        revisions: input.revisions,
        domain_chain,
        feed_enabled,
    }
}

#[derive(Default)]
pub(super) struct Downloads {
    pub inputs: Vec<YoctoInputRef>,
    pub missing: BTreeSet<String>,
}

pub(super) async fn probe_downloads(
    options: &YoctoOptions,
    domains: &[i64],
    paths: BTreeSet<&LayerPath>,
) -> Result<Downloads> {
    let mut found = stream::iter(paths)
        .map(|path| async move {
            for &domain in domains {
                let Ok(key) = CacheKey::new(domain, CacheClass::Download, path.as_str()) else {
                    // Reserved mirror entries stay on the native fetch path.
                    break;
                };
                if let Some(metadata) = options
                    .cache
                    .head_internal(&key, &options.credential)
                    .await?
                {
                    return Ok((
                        path,
                        Some(YoctoInputRef {
                            domain,
                            kind: YoctoInputKind::Download,
                            path: path.to_string(),
                            sha256: metadata.sha256,
                        }),
                    ));
                }
            }
            Ok::<_, anyhow::Error>((path, None))
        })
        .buffered(options.download_probe_concurrency);
    let mut downloads = Downloads::default();
    while let Some((path, hit)) = found.try_next().await? {
        if let Some(hit) = hit {
            downloads.inputs.push(hit);
        } else {
            downloads.missing.insert(path.to_string());
        }
    }
    Ok(downloads)
}
