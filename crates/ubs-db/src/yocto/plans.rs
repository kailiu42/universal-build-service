//! Composition planning requests, atomic index installation, and retention.

use std::collections::BTreeMap;
use std::num::NonZeroU16;

use futures_util::TryStreamExt as _;
use serde_json::{Value, json};
use sqlx::{Acquire, PgConnection, PgTransaction, Postgres, QueryBuilder, types::Json};
use ubs_model::types::Sha256;
use ubs_model::yocto::YoctoPlanUnit;

use super::{
    results,
    tasks::{self, Completion, TaskError, TaskKind, require_live_target},
};
use crate::{
    advisory,
    build::{BuildError, SchedulerEpoch, Target, jobs::JobLease},
    pool,
};

pub(super) mod history;
pub use history::{DispatchCycle, DispatchHistory, DispatchRounds, dispatch_history};

const TARGET_LOCK: &str = "yocto-target";

/// Number of recent plans kept per repository by default, before retaining pinned plans.
pub const DEFAULT_RETENTION: u32 = 20;

/// Request and settlement watermarks for a composition target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::FromRow)]
#[non_exhaustive]
pub struct PlanningState {
    /// Latest requested generation, possibly newer than running or installed work.
    pub requested_generation: i64,
    /// Number of settled Yocto jobs at this target.
    pub settle_seq: i64,
    /// Current plan, which may represent planning failure.
    pub current_plan_id: Option<i64>,
}

/// A completed planning task eligible for ingestion.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ReadyPlan {
    /// Completed plan task ID to pass to ingestion.
    pub task_id: i64,
    /// Artifact to retrieve and validate. Absent for a terminal planning error.
    pub blob_sha256: Option<Sha256>,
}

/// The currently installed plan artifact that can supply inputs to a fetch task.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct FetchSource {
    /// ID of the installed plan.
    pub plan_id: i64,
    /// Digest of the installed plan artifact.
    pub blob_sha256: Sha256,
}

/// The lightweight index from a verified cachestore artifact.
#[derive(Debug, Clone, Copy)]
pub struct PlanIndex<'a> {
    /// Verified digest; ingestion checks it against the task's durable receipt.
    pub blob_sha256: &'a Sha256,
    /// Unit rows to index. Dependencies and other graph data stay in cachestore.
    pub units: &'a [YoctoPlanUnit],
}

/// Failure to record or install a plan.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PlanError {
    /// A scheduler write was rejected.
    #[error(transparent)]
    Scheduler(#[from] BuildError),
    /// The context ID does not belong to the planning target.
    #[error("Yocto context does not belong to the planning target")]
    WrongContext,
    /// No completed plan task with this ID exists for the target.
    #[error("completed Yocto plan task not found for target")]
    TaskNotReady,
    /// The preparation's inputs or watermarks no longer allow plan installation.
    #[error("Yocto plan generation has been superseded")]
    Superseded,
    /// The artifact or requested outcome does not match the receipt or the plan it produced.
    #[error("Yocto plan artifact or outcome conflicts with the completed task or its plan")]
    ArtifactMismatch,
    /// Stored plan, task receipt, or target data could not be read.
    #[error("invalid stored Yocto plan value")]
    InvalidStoredValue,
    /// The publication snapshot or its plan references are invalid.
    #[error("invalid Yocto publication snapshot or plan references")]
    InvalidPublication,
    /// The target or planning task failed validation.
    #[error(transparent)]
    Task(#[from] TaskError),
    /// PostgreSQL could not read or update the planning state.
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// Acquires the shared plan, enqueue, import, and settlement lock.
///
/// Scheduler writers must fence their architecture epoch before acquiring this lock.
pub(crate) async fn lock_target(
    tx: &mut PgTransaction<'_>,
    target: &Target,
) -> Result<(), sqlx::Error> {
    require_read_committed(tx).await?;
    lock_arch(tx, target.repository_id, target.arch.as_str()).await
}

async fn lock_arch(
    tx: &mut PgTransaction<'_>,
    repository_id: i64,
    arch: &str,
) -> Result<(), sqlx::Error> {
    advisory::xact_lock(tx, TARGET_LOCK, &format!("{repository_id}:{arch}")).await
}

async fn require_read_committed(conn: &mut PgConnection) -> Result<(), sqlx::Error> {
    let read_committed: bool =
        sqlx::query_scalar("SELECT current_setting('transaction_isolation') = 'read committed'")
            .fetch_one(conn)
            .await?;
    if !read_committed {
        return Err(sqlx::Error::Protocol(
            "Yocto target writes require a read committed transaction".to_owned(),
        ));
    }
    Ok(())
}

/// Registers a new planning request without changing a task already in progress.
///
/// Calls can be made in the same transaction as a source change or user rebuild.
///
/// # Errors
///
/// Requires READ COMMITTED and a live composition target.
pub async fn request(tx: &mut PgTransaction<'_>, target: &Target) -> Result<i64, PlanError> {
    request_generation(tx, target, false).await
}

pub(super) async fn request_generation(
    tx: &mut PgTransaction<'_>,
    target: &Target,
    rebuild: bool,
) -> Result<i64, PlanError> {
    lock_target(tx, target).await?;
    require_live_target(tx, target).await?;
    Ok(sqlx::query_scalar(
        "INSERT INTO yocto_targets (repository_id, arch, requested_generation, rebuild_generation)
         VALUES ($1, $2, 1, $3::boolean::integer)
         ON CONFLICT (repository_id, arch) DO UPDATE
         SET requested_generation = yocto_targets.requested_generation + 1,
             rebuild_generation = CASE WHEN $3 THEN yocto_targets.requested_generation + 1
                                       ELSE yocto_targets.rebuild_generation END
         RETURNING requested_generation",
    )
    .bind(target.repository_id)
    .bind(target.arch.as_str())
    .bind(rebuild)
    .fetch_one(&mut **tx)
    .await?)
}

/// Reads the latest request, settlement, and current-plan watermarks.
///
/// # Errors
///
/// Returns a database error if PostgreSQL cannot read the target.
pub async fn state(
    conn: &mut PgConnection,
    target: &Target,
) -> Result<Option<PlanningState>, PlanError> {
    Ok(sqlx::query_as(
        "SELECT requested_generation, settle_seq, current_plan_id
         FROM yocto_targets WHERE repository_id = $1 AND arch = $2",
    )
    .bind(target.repository_id)
    .bind(target.arch.as_str())
    .fetch_optional(conn)
    .await?)
}

/// Counts retained dispatched plans for the target's immutable context.
///
/// This is not a cycle budget. For retention-independent scheduling history,
/// use [`dispatch_history`].
///
/// # Errors
///
/// Returns a database error if PostgreSQL cannot count the plans.
pub async fn dispatched_rounds(
    conn: &mut PgConnection,
    target: &Target,
    context_id: i64,
) -> Result<i64, PlanError> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM yocto_plans
         WHERE repository_id = $1 AND arch = $2 AND context_id = $3 AND dispatched",
    )
    .bind(target.repository_id)
    .bind(target.arch.as_str())
    .bind(context_id)
    .fetch_one(conn)
    .await?)
}

/// Starts planning for the requested generation using the supplied fixed context.
///
/// The generation is the one observed when choosing those inputs. A newer request
/// requires choosing inputs again. The start captures the settlement watermark
/// before the task can be leased. Returns `None` if the request is stale, a
/// build is still settling, or the planning work is already queued or done.
///
/// # Errors
///
/// Requires READ COMMITTED, a live composition target, its own context, and
/// the current scheduler epoch for the target architecture.
pub async fn start_plan(
    tx: &mut PgTransaction<'_>,
    epoch: &SchedulerEpoch,
    target: &Target,
    requested_generation: i64,
    context_id: i64,
    max_attempts: NonZeroU16,
) -> Result<Option<i64>, PlanError> {
    start_task(
        tx,
        epoch,
        target,
        requested_generation,
        context_id,
        max_attempts,
        false,
    )
    .await
}

/// Starts a read-only signature review of the current plan's fixed inputs.
///
/// Only a current primary plan still requiring review can start one. A review
/// captures the latest settlement watermark and never activates a rebuild.
///
/// # Errors
///
/// Requires READ COMMITTED, a live composition target, its own context, and
/// the current scheduler epoch for the target architecture.
pub async fn start_review(
    tx: &mut PgTransaction<'_>,
    epoch: &SchedulerEpoch,
    target: &Target,
    requested_generation: i64,
    context_id: i64,
    max_attempts: NonZeroU16,
) -> Result<Option<i64>, PlanError> {
    start_task(
        tx,
        epoch,
        target,
        requested_generation,
        context_id,
        max_attempts,
        true,
    )
    .await
}

async fn start_task(
    tx: &mut PgTransaction<'_>,
    epoch: &SchedulerEpoch,
    target: &Target,
    requested_generation: i64,
    context_id: i64,
    max_attempts: NonZeroU16,
    review_only: bool,
) -> Result<Option<i64>, PlanError> {
    fence_target(tx, epoch, target).await?;
    lock_target(tx, target).await?;
    require_live_target(tx, target).await?;
    let owns_context: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM yocto_contexts
         WHERE id = $1 AND repository_id = $2 AND arch = $3)",
    )
    .bind(context_id)
    .bind(target.repository_id)
    .bind(target.arch.as_str())
    .fetch_one(&mut **tx)
    .await?;
    if !owns_context {
        return Err(PlanError::WrongContext);
    }
    let planning: Option<(i64, i64)> = sqlx::query_as(
        "SELECT t.requested_generation, t.settle_seq
         FROM yocto_targets t
         LEFT JOIN yocto_plans p ON p.id = t.current_plan_id
         WHERE t.repository_id = $1 AND t.arch = $2 AND t.requested_generation = $3
           AND t.requested_generation > 0
           AND CASE WHEN $5 THEN p.review_required AND p.generation = $3 AND p.context_id = $4
                                 AND p.blob_sha256 IS NOT NULL AND NOT p.review_only
                    ELSE COALESCE(p.generation, 0) < $3 END
           AND NOT EXISTS (
               SELECT 1 FROM yocto_preparation_state q
               WHERE q.repository_id = t.repository_id AND q.arch = t.arch AND q.kind = 'plan'
                 AND ((q.state IN ('pending', 'running')
                       AND (NOT q.review_only
                            OR (q.generation = $3 AND q.settled_at = t.settle_seq)))
                      OR (q.generation = $3 AND q.settled_at = t.settle_seq
                          AND q.context_id = $4 AND q.review_only = $5
                          AND q.state IN ('succeeded', 'failed')))
           )",
    )
    .bind(target.repository_id)
    .bind(target.arch.as_str())
    .bind(requested_generation)
    .bind(context_id)
    .bind(review_only)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(watermarks) = planning else {
        return Ok(None);
    };
    if results::unsettled_job(tx, target).await? {
        return Ok(None);
    }
    Ok(Some(
        tasks::enqueue_locked(
            tx,
            target,
            TaskKind::Plan,
            context_id,
            max_attempts,
            Some(watermarks),
            review_only,
        )
        .await?,
    ))
}

/// Finds a completed plan or signature review matching the current watermarks and inputs.
///
/// # Errors
///
/// Returns an error on database failure or malformed stored artifact references.
pub async fn ready_plan(
    conn: &mut PgConnection,
    target: &Target,
) -> Result<Option<ReadyPlan>, PlanError> {
    let row: Option<(i64, Option<String>)> = sqlx::query_as(
        "SELECT q.id, CASE WHEN q.state = 'succeeded' THEN q.output ->> 'blob_sha256' END
         FROM yocto_preparations q
         JOIN yocto_targets t USING (repository_id, arch)
         LEFT JOIN yocto_planning_cursors c USING (repository_id, arch)
         LEFT JOIN yocto_plans p ON p.id = t.current_plan_id
         WHERE q.repository_id = $1 AND q.arch = $2 AND q.kind = 'plan'
           AND q.state IN ('succeeded', 'failed')
           AND q.generation = t.requested_generation AND q.settled_at = t.settle_seq
           AND (c.repository_id IS NULL OR
                (c.effective_context_id = q.context_id AND c.effective_round = c.input_round
                 AND c.effective_generation = q.generation))
           AND (NOT q.review_only AND q.generation > COALESCE(p.generation, 0)
                OR q.review_only AND p.review_required AND p.generation = q.generation
                   AND p.context_id = q.context_id)
         ORDER BY q.review_only, q.id DESC LIMIT 1",
    )
    .bind(target.repository_id)
    .bind(target.arch.as_str())
    .fetch_optional(conn)
    .await?;
    row.map(|(task_id, digest)| {
        Ok(ReadyPlan {
            task_id,
            blob_sha256: digest
                .map(|digest| digest.try_into().map_err(|_| PlanError::InvalidStoredValue))
                .transpose()?,
        })
    })
    .transpose()
}

/// Reads the current plan artifact for the given context.
///
/// Returns `None` if the context is missing or the target has no current plan
/// with an artifact for that exact context. This is an unlocked snapshot: the
/// current plan can be replaced after the read.
///
/// # Errors
///
/// Returns an error on database failure or a malformed stored artifact digest.
pub async fn fetch_source(
    conn: &mut PgConnection,
    context_id: i64,
) -> Result<Option<FetchSource>, PlanError> {
    let row: Option<(i64, String)> = sqlx::query_as(
        "SELECT p.id, p.blob_sha256
         FROM yocto_contexts c
         JOIN yocto_targets t USING (repository_id, arch)
         JOIN yocto_plans p ON p.id = t.current_plan_id
         WHERE c.id = $1 AND p.context_id = c.id AND p.blob_sha256 IS NOT NULL",
    )
    .bind(context_id)
    .fetch_optional(conn)
    .await?;
    row.map(|(plan_id, digest)| {
        Ok(FetchSource {
            plan_id,
            blob_sha256: digest
                .try_into()
                .map_err(|_| PlanError::InvalidStoredValue)?,
        })
    })
    .transpose()
}

/// Installs the verified index or a failed plan and confirms matching prior signatures.
///
/// A successful plan requires an index derived from its validated artifact;
/// graph validation and cachestore reads must happen before this call. Pass
/// `None` for a failed task. An exact replay of a retained plan returns its ID
/// without writing, even if a newer plan is current. A signature review
/// confirms matching results without replacing the current primary plan.
///
/// # Errors
///
/// Rejects a stale epoch, wrong target, a superseded plan, mismatched artifact,
/// or invalid unit rows. Errors roll back the entire install to a savepoint.
pub async fn ingest(
    tx: &mut PgTransaction<'_>,
    epoch: &SchedulerEpoch,
    target: &Target,
    task_id: i64,
    index: Option<PlanIndex<'_>>,
) -> Result<i64, PlanError> {
    write_plan(
        tx,
        epoch,
        target,
        task_id,
        index.map_or(PlanWrite::TaskFailure, PlanWrite::Index),
    )
    .await
}

/// Verified plan completion to store and install atomically.
#[derive(Debug, Clone, Copy)]
pub enum PlanCompletion<'a> {
    /// Artifact and index verified by the trusted caller.
    Planned {
        /// Indexed units and verified artifact digest.
        index: PlanIndex<'a>,
        /// Validated plan summary.
        stats: &'a Value,
    },
    /// Sanitized planner failure, with no artifact to index.
    Failed(&'a Value),
}

/// Installs a verified plan and settles its ordinary job in the same transaction.
///
/// An exact replay returns the already committed plan ID without changing the
/// current plan. Use [`ingest`] to recover a standalone completion receipt.
///
/// # Errors
///
/// Rejects a superseded input, wrong phase, conflicting receipt, lost lease,
/// stale scheduler epoch, or failure to install the index.
pub async fn complete_and_ingest(
    tx: &mut PgTransaction<'_>,
    epoch: &SchedulerEpoch,
    target: &Target,
    lease: JobLease,
    completion: PlanCompletion<'_>,
) -> Result<i64, PlanError> {
    let mut savepoint = tx.begin().await?;
    let result = async {
        fence_target(&mut savepoint, epoch, target).await?;
        lock_target(&mut savepoint, target).await?;
        let locked = tasks::lock_for_target(&mut savepoint, target, lease).await?;
        if locked.task.kind != TaskKind::Plan {
            return Err(TaskError::InvalidKind.into());
        }
        let (receipt, write) = match completion {
            PlanCompletion::Planned { index, stats } => (
                Completion::Planned {
                    blob_sha256: index.blob_sha256,
                    stats,
                },
                PlanWrite::Index(index),
            ),
            PlanCompletion::Failed(failure) => {
                (Completion::Failed(failure), PlanWrite::TaskFailure)
            }
        };
        tasks::complete_locked(&mut savepoint, &locked, receipt).await?;
        write_plan_locked(
            &mut savepoint,
            epoch,
            target,
            locked.task.id,
            write,
            locked.replay,
        )
        .await
    }
    .await;
    pool::finish(savepoint, result).await
}

/// Records a failed plan for a successful task whose artifact is deterministically invalid.
///
/// The caller supplies the matching artifact digest and a sanitized, deterministic failure
/// object. The successful task receipt is unchanged; no units or signatures are installed.
/// An exact replay of a retained rejection returns its plan ID.
///
/// # Errors
///
/// Rejects a stale epoch, wrong target, superseded task, nonmatching receipt, or conflicting
/// outcome for a previously ingested task. Errors roll back the entire rejection to a savepoint.
pub async fn reject_invalid(
    tx: &mut PgTransaction<'_>,
    epoch: &SchedulerEpoch,
    target: &Target,
    task_id: i64,
    blob_sha256: &Sha256,
    failure: &Value,
) -> Result<i64, PlanError> {
    write_plan(
        tx,
        epoch,
        target,
        task_id,
        PlanWrite::Reject {
            blob_sha256,
            failure,
        },
    )
    .await
}

enum PlanWrite<'a> {
    Index(PlanIndex<'a>),
    TaskFailure,
    Reject {
        blob_sha256: &'a Sha256,
        failure: &'a Value,
    },
}

async fn write_plan(
    tx: &mut PgTransaction<'_>,
    epoch: &SchedulerEpoch,
    target: &Target,
    task_id: i64,
    write: PlanWrite<'_>,
) -> Result<i64, PlanError> {
    let mut savepoint = tx.begin().await?;
    let result = async {
        fence_target(&mut savepoint, epoch, target).await?;
        lock_target(&mut savepoint, target).await?;
        write_plan_locked(&mut savepoint, epoch, target, task_id, write, false).await
    }
    .await;
    pool::finish(savepoint, result).await
}

#[derive(sqlx::FromRow)]
struct PlanTask {
    state: String,
    context_id: i64,
    generation: i64,
    settled_at: i64,
    review_only: bool,
    output: Value,
}

async fn write_plan_locked(
    tx: &mut PgTransaction<'_>,
    epoch: &SchedulerEpoch,
    target: &Target,
    task_id: i64,
    write: PlanWrite<'_>,
    lease_replay: bool,
) -> Result<i64, PlanError> {
    let task = sqlx::query_as::<_, PlanTask>(
        "SELECT state, context_id, generation, settled_at, review_only, output FROM yocto_preparations
         WHERE id = $1 AND repository_id = $2 AND arch = $3 AND kind = 'plan'
           AND state IN ('succeeded', 'failed')",
    )
    .bind(task_id)
    .bind(target.repository_id)
    .bind(target.arch.as_str())
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(PlanError::TaskNotReady)?;
    let (artifact, failure, index) = match write {
        PlanWrite::Index(index) => (Some(index.blob_sha256), None, Some(index)),
        PlanWrite::TaskFailure => (None, Some(&task.output), None),
        PlanWrite::Reject {
            blob_sha256,
            failure,
        } => (Some(blob_sha256), Some(failure), None),
    };
    match (task.state.as_str(), artifact) {
        ("succeeded", Some(artifact)) => {
            let expected = task.output["blob_sha256"]
                .as_str()
                .ok_or(PlanError::InvalidStoredValue)?;
            if artifact.as_str() != expected {
                return Err(PlanError::ArtifactMismatch);
            }
        }
        ("failed", None) => {}
        _ => return Err(PlanError::ArtifactMismatch),
    }
    if let Some((id, same_failure)) = sqlx::query_as::<_, (i64, bool)>(
        "SELECT id, failure IS NOT DISTINCT FROM $2 FROM yocto_plans WHERE task_id = $1",
    )
    .bind(task_id)
    .bind(failure)
    .fetch_optional(&mut **tx)
    .await?
    {
        return if same_failure {
            Ok(id)
        } else {
            Err(PlanError::ArtifactMismatch)
        };
    }
    if lease_replay {
        return Err(PlanError::TaskNotReady);
    }
    require_live_target(tx, target).await?;
    let current: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM yocto_targets t
             LEFT JOIN yocto_planning_cursors c USING (repository_id, arch)
             LEFT JOIN yocto_plans p ON p.id = t.current_plan_id
             WHERE t.repository_id = $1 AND t.arch = $2
               AND t.requested_generation = $3 AND t.settle_seq = $4
               AND (c.repository_id IS NULL OR
                    (c.effective_context_id = $5 AND c.effective_round = c.input_round
                     AND c.effective_generation = $3))
               AND (NOT $6 AND $3 > COALESCE(p.generation, 0)
                    OR $6 AND p.review_required AND p.generation = $3 AND p.context_id = $5)
         )",
    )
    .bind(target.repository_id)
    .bind(target.arch.as_str())
    .bind(task.generation)
    .bind(task.settled_at)
    .bind(task.context_id)
    .bind(task.review_only)
    .fetch_one(&mut **tx)
    .await?;
    if !current || results::unsettled_job(tx, target).await? {
        return Err(PlanError::Superseded);
    }
    let empty_stats = json!({});
    let (digest, stats) = index.map_or((None, &empty_stats), |index| {
        (Some(index.blob_sha256.as_str()), &task.output["stats"])
    });
    let plan_id = sqlx::query_scalar(
        "INSERT INTO yocto_plans (
             context_id, repository_id, arch, epoch, generation, settled_at,
             task_id, blob_sha256, stats, failure, review_only
         ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) RETURNING id",
    )
    .bind(task.context_id)
    .bind(target.repository_id)
    .bind(target.arch.as_str())
    .bind(epoch.epoch)
    .bind(task.generation)
    .bind(task.settled_at)
    .bind(task_id)
    .bind(digest)
    .bind(stats)
    .bind(failure)
    .bind(task.review_only)
    .fetch_one(&mut **tx)
    .await?;
    if let Some(index) = index {
        store_units(tx, plan_id, index.units).await?;
        confirm_finished(tx, target, plan_id).await?;
    }
    if task.review_only {
        sqlx::query(
            "UPDATE yocto_plans p SET review_required = false
             FROM yocto_targets t
             WHERE p.id = t.current_plan_id AND t.repository_id = $1 AND t.arch = $2",
        )
        .bind(target.repository_id)
        .bind(target.arch.as_str())
        .execute(&mut **tx)
        .await?;
    } else {
        history::install_plan(tx, target, plan_id).await?;
    }
    Ok(plan_id)
}

async fn confirm_finished(
    conn: &mut PgConnection,
    target: &Target,
    plan_id: i64,
) -> Result<(), sqlx::Error> {
    let latest_origin = sqlx::query_scalar(
        "WITH confirmed AS (
             UPDATE yocto_unit_results r
             SET status = 'succeeded', last_success_signature = r.actual_signature
             FROM yocto_plan_units u
             WHERE u.plan_id = $3 AND r.repository_id = $1 AND r.arch = $2
               AND r.unit = u.unit AND r.status = 'finished' AND r.actual_signature = u.signature
             RETURNING r.plan_id, r.job_id
         )
         SELECT plan_id FROM confirmed ORDER BY job_id DESC LIMIT 1",
    )
    .bind(target.repository_id)
    .bind(target.arch.as_str())
    .bind(plan_id)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(source_plan_id) = latest_origin {
        history::record_success(conn, target, source_plan_id).await?;
    }
    Ok(())
}

async fn store_units(
    conn: &mut PgConnection,
    plan_id: i64,
    units: &[YoctoPlanUnit],
) -> Result<(), sqlx::Error> {
    // Stay below PostgreSQL's bind parameter limit without round trips per unit.
    for chunk in units.chunks(1_000) {
        let mut query = QueryBuilder::<Postgres>::new(
            "INSERT INTO yocto_plan_units (plan_id, unit, pn, layer, recipe_path, appends, signature, reason) ",
        );
        query.push_values(chunk, |mut row, unit| {
            row.push_bind(plan_id)
                .push_bind(unit.unit.as_str())
                .push_bind(unit.pn.as_str())
                .push_bind(unit.layer.as_str())
                .push_bind(unit.recipe_path.as_str())
                .push_bind(Json(&unit.appends))
                .push_bind(unit.signature.as_str())
                .push_bind(unit.reason.as_ref().map(Json));
        });
        // The final chunk's query shape can vary with every input graph.
        query.build().persistent(false).execute(&mut *conn).await?;
    }
    Ok(())
}

/// Maps existing plans for the target to their context IDs.
///
/// Plans from other targets and missing plans (including pruned plans) are omitted.
///
/// # Errors
///
/// Returns a database error if the plans cannot be read.
pub async fn context_ids(
    conn: &mut PgConnection,
    target: &Target,
    plan_ids: &[i64],
) -> Result<BTreeMap<i64, i64>, PlanError> {
    if plan_ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut ids = BTreeMap::new();
    let mut rows = sqlx::query_as::<_, (i64, i64)>(
        "SELECT id, context_id FROM yocto_plans
         WHERE repository_id = $1 AND arch = $2 AND id = ANY($3::bigint[])",
    )
    .bind(target.repository_id)
    .bind(target.arch.as_str())
    .bind(plan_ids)
    .fetch(conn);
    while let Some((plan_id, context_id)) = rows.try_next().await? {
        ids.insert(plan_id, context_id);
    }
    Ok(ids)
}

/// Locks the repository's currently configured Yocto targets in architecture order.
pub(super) async fn lock_repository_targets(
    tx: &mut PgTransaction<'_>,
    repository_id: i64,
) -> Result<Vec<String>, sqlx::Error> {
    require_read_committed(tx).await?;
    let arches: Vec<String> =
        sqlx::query_scalar("SELECT arch FROM yocto_targets WHERE repository_id = $1 ORDER BY arch")
            .bind(repository_id)
            .fetch_all(&mut **tx)
            .await?;
    for arch in &arches {
        lock_arch(tx, repository_id, arch).await?;
    }
    Ok(arches)
}

/// Prunes plans older than the newest `keep` plans in a repository, across its arches.
///
/// If no override is supplied, keeps the newest [`DEFAULT_RETENTION`] plans.
/// Current plans and plans referenced by a queued or running preparation, an unsettled job,
/// a current unit result, or a served publication remain. This does not delete cachestore
/// objects or task receipts.
/// Run pruning before acquiring any individual target lock in the transaction.
///
/// # Errors
///
/// Requires READ COMMITTED. Returns an error if the target locks cannot be
/// acquired or PostgreSQL cannot prune the unreferenced plans.
pub async fn prune(
    tx: &mut PgTransaction<'_>,
    repository_id: i64,
    keep: Option<u32>,
) -> Result<u64, PlanError> {
    let arches = lock_repository_targets(tx, repository_id).await?;
    // An architecture added concurrently may be ranked, but cannot be deleted
    // because it was not among the targets locked above.
    let deleted = sqlx::query(
        "WITH old AS (
             SELECT id, arch FROM yocto_plans
             WHERE repository_id = $1
             ORDER BY id DESC OFFSET $2
         )
         DELETE FROM yocto_plans p USING old
         WHERE p.id = old.id AND old.arch = ANY($3::text[])
           AND NOT EXISTS (SELECT 1 FROM yocto_targets t WHERE t.current_plan_id = p.id)
           AND NOT EXISTS (
               SELECT 1 FROM yocto_job_units u WHERE u.plan_id = p.id
                 AND NOT EXISTS (SELECT 1 FROM yocto_job_settlements s WHERE s.job_id = u.job_id)
           )
           AND NOT EXISTS (
               SELECT 1 FROM yocto_preparations q JOIN build_jobs j ON j.id = q.job_id
               WHERE q.baseline_plan_id = p.id AND q.state IS NULL
                 AND j.state IN ('scheduled', 'dispatched', 'building')
           )
           AND NOT EXISTS (SELECT 1 FROM yocto_unit_results r WHERE r.plan_id = p.id)
           AND NOT EXISTS (SELECT 1 FROM yocto_plan_publication_refs r WHERE r.plan_id = p.id)",
    )
    .bind(repository_id)
    .bind(i64::from(keep.unwrap_or(DEFAULT_RETENTION)))
    .bind(&arches)
    .execute(&mut **tx)
    .await?;
    Ok(deleted.rows_affected())
}

/// Lists distinct retained plan artifacts in `(domain_id, digest)` order.
///
/// Pass the last pair as the exclusive cursor for the next page. Failed plans
/// have no blob. Live preparations also retain their baseline in the frozen
/// context's domain, even if the project's current domain has changed.
/// Use a repeatable-read transaction if pages need to share one
/// snapshot while plans or domain assignments are changing.
///
/// # Errors
///
/// Returns a database error if the read fails or a stored digest is invalid.
pub async fn retained_blobs(
    conn: &mut PgConnection,
    domain_ids: &[i64],
    after: Option<&(i64, Sha256)>,
    limit: u32,
) -> Result<Vec<(i64, Sha256)>, sqlx::Error> {
    let rows = sqlx::query_file!(
        "src/yocto/plans/retained_blobs.sql",
        domain_ids,
        after.map(|(domain_id, _)| *domain_id),
        after.map(|(_, digest)| digest.as_str()),
        i64::from(limit),
    )
    .fetch_all(conn)
    .await?;
    rows.into_iter()
        .map(|row| {
            let digest = row
                .blob_sha256
                .try_into()
                .map_err(|error| sqlx::Error::Decode(Box::new(error)))?;
            Ok((row.domain_id, digest))
        })
        .collect()
}

pub(super) async fn fence_target(
    tx: &mut PgTransaction<'_>,
    epoch: &SchedulerEpoch,
    target: &Target,
) -> Result<(), PlanError> {
    if epoch.arch != target.arch {
        return Err(BuildError::Fenced.into());
    }
    epoch.fence(tx).await?;
    Ok(())
}
