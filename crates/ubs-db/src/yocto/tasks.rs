//! Immutable composition contexts and ordinary build-job preparation receipts.

use std::{collections::BTreeMap, num::NonZeroU16};

use serde::Deserialize as _;
use serde::de::value::{Error as DeserializeError, StrDeserializer};
use serde_json::{Value, json};
use sqlx::{Acquire, PgConnection, PgTransaction};
use ubs_model::types::{ProjectName, Sha256};

use super::planning::TaskState;
use crate::{
    build::{
        Target,
        jobs::{BADHOST_PENALTY, CommitStatus, JobLease},
    },
    pool,
    wakeup::{self, Topic},
};

const SCHEDULER_HINT_PREFIX: &str = "yocto:";
const BADHOST_RECEIPT: &str = "ubs.yocto_prepare.badhost.v1";

/// Parses a Yocto scheduler wakeup into the architecture and repository ID.
#[must_use]
pub fn parse_scheduler_hint(hint: &str) -> Option<(&str, i64)> {
    let (arch, id) = hint.strip_prefix(SCHEDULER_HINT_PREFIX)?.split_once(':')?;
    if arch.is_empty() || id.starts_with('+') {
        return None;
    }
    let id = id.parse().ok()?;
    (id > 0).then_some((arch, id))
}

pub(crate) async fn notify_scheduler(
    tx: &mut PgTransaction<'_>,
    arch: &str,
    repository_id: i64,
) -> Result<(), sqlx::Error> {
    let hint = format!("{SCHEDULER_HINT_PREFIX}{arch}:{repository_id}");
    wakeup::notify(tx, Topic::Dispatch, &hint).await
}

/// An immutable input snapshot, addressed by its digest within a composition target.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Context {
    /// Database ID used to bind tasks and plans to the snapshot.
    pub id: i64,
    /// Composition target, not a layer repository.
    pub target: Target,
    /// Digest computed by the caller from the fixed inputs.
    pub digest: Sha256,
    /// Fixed inputs, including the configuration, commits, image, and resolved revisions.
    pub inputs: Value,
}

/// Preparation phase authorized by a build-job lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskKind {
    /// Resolve moving revisions before planning.
    Resolve,
    /// Produce a graph for a fixed context.
    Plan,
    /// Populate the download cache for a fixed context.
    Fetch,
}

impl TaskKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Resolve => "resolve",
            Self::Plan => "plan",
            Self::Fetch => "fetch",
        }
    }
}

impl TryFrom<String> for TaskKind {
    type Error = TaskError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "resolve" => Ok(Self::Resolve),
            "plan" => Ok(Self::Plan),
            "fetch" => Ok(Self::Fetch),
            _ => Err(TaskError::InvalidStoredValue),
        }
    }
}

/// Durable preparation identity and frozen scope for the ordinary job lease.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct LeasedTask {
    /// Preparation provenance ID; distinct from the build-job ID.
    pub id: i64,
    /// Ordinary job attempt and lease.
    pub lease: JobLease,
    /// Operation authorized by the claim.
    pub kind: TaskKind,
    /// Immutable input snapshot.
    pub context_id: i64,
    /// Target from the trusted database row.
    pub target: Target,
    /// Write domain pinned in the frozen context.
    pub write_domain: Option<i64>,
}

/// Committed preparation inputs and source routes; never serialize routes to the runner.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Assignment {
    /// Lease scope.
    pub task: LeasedTask,
    /// Frozen context for this preparation (without an obligatory plan ID).
    pub context: Context,
    /// Source-shard URLs for the BitBake and layer projects.
    pub storage_urls: BTreeMap<ProjectName, String>,
}

/// Durable completion information; full plan graphs are never stored in the queue.
#[derive(Debug, Clone, Copy)]
pub enum Completion<'a> {
    /// Validated resolve or fetch output.
    Succeeded(&'a Value),
    /// Validated plan artifact reference and summary statistics.
    Planned {
        /// Digest of the artifact in cachestore.
        blob_sha256: &'a Sha256,
        /// Summary statistics as a JSON object.
        stats: &'a Value,
    },
    /// Sanitized terminal error; a failed plan can be installed as the current plan.
    Failed(&'a Value),
}

/// Failure to operate Yocto preparations or their immutable inputs.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum TaskError {
    /// No live composition repository with this architecture exists.
    #[error("configured Yocto composition target not found")]
    TargetNotFound,
    /// The supplied context ID does not exist.
    #[error("Yocto context not found")]
    ContextNotFound,
    /// The digest was already used at this target with different inputs.
    #[error("Yocto context digest already identifies different inputs")]
    ContextConflict,
    /// Context inputs and completion payloads must be objects.
    #[error("Yocto context inputs and task output must be JSON objects")]
    ExpectedObject,
    /// The selected operation is not the preparation's phase.
    #[error("operation does not apply to this Yocto preparation phase")]
    InvalidKind,
    /// A different resolve is already pending or running for the target.
    #[error("a Yocto resolve is already in flight for the target")]
    ResolveInFlight,
    /// The exact ordinary job lease is no longer active or has been cancelled.
    #[error("Yocto preparation lease lost")]
    LeaseLost,
    /// The completion does not match the already accepted receipt.
    #[error("conflicting Yocto preparation completion")]
    Conflict,
    /// An invariant of stored preparation or context data was violated.
    #[error("invalid stored Yocto preparation or context value")]
    InvalidStoredValue,
    /// PostgreSQL rejected the operation.
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// Stores fixed inputs once, or returns the existing ID if the inputs match.
///
/// # Errors
///
/// Requires READ COMMITTED. Rejects non-object inputs, an unknown target, a
/// conflicting digest, and database errors.
pub async fn store_context(
    tx: &mut PgTransaction<'_>,
    target: &Target,
    digest: &Sha256,
    inputs: &Value,
) -> Result<i64, TaskError> {
    require_object(inputs)?;
    super::plans::lock_target(tx, target).await?;
    require_live_target(tx, target).await?;
    sqlx::query(
        "INSERT INTO yocto_targets (repository_id, arch) VALUES ($1, $2)
         ON CONFLICT (repository_id, arch) DO NOTHING",
    )
    .bind(target.repository_id)
    .bind(target.arch.as_str())
    .execute(&mut **tx)
    .await?;
    let inserted = sqlx::query_scalar(
        "INSERT INTO yocto_contexts (repository_id, arch, digest, inputs)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (repository_id, arch, digest) DO NOTHING
         RETURNING id",
    )
    .bind(target.repository_id)
    .bind(target.arch.as_str())
    .bind(digest.as_str())
    .bind(inputs)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(id) = inserted {
        return Ok(id);
    }
    sqlx::query_scalar(
        "SELECT id FROM yocto_contexts
         WHERE repository_id = $1 AND arch = $2 AND digest = $3 AND inputs = $4",
    )
    .bind(target.repository_id)
    .bind(target.arch.as_str())
    .bind(digest.as_str())
    .bind(inputs)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(TaskError::ContextConflict)
}

/// Loads a fixed input snapshot by its database ID.
///
/// # Errors
///
/// Returns an error for database failures or malformed stored values.
pub async fn context(conn: &mut PgConnection, id: i64) -> Result<Option<Context>, TaskError> {
    let row: Option<(i64, String, String, Value)> = sqlx::query_as(
        "SELECT repository_id, arch, digest, inputs FROM yocto_contexts WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(conn)
    .await?;
    row.map(|(repository_id, arch, digest, inputs)| {
        Ok(Context {
            id,
            target: decode_target(repository_id, arch)?,
            digest: digest
                .try_into()
                .map_err(|_| TaskError::InvalidStoredValue)?,
            inputs,
        })
    })
    .transpose()
}

/// Enqueues resolve or fetch work for an immutable context in `build_jobs`.
///
/// # Errors
///
/// Prefer [`super::planning::reconcile`] for scheduler resolve work. An active
/// resolve for the same context is reused. Plan work must use [`super::plans::start_plan`].
/// Rejects a missing context, an invalid target, or a conflicting resolve.
pub async fn enqueue(
    tx: &mut PgTransaction<'_>,
    kind: TaskKind,
    context_id: i64,
    max_attempts: NonZeroU16,
) -> Result<i64, TaskError> {
    if kind == TaskKind::Plan {
        return Err(TaskError::InvalidKind);
    }
    let row = sqlx::query_as("SELECT repository_id, arch FROM yocto_contexts WHERE id = $1")
        .bind(context_id)
        .fetch_optional(&mut **tx)
        .await?;
    let (repository_id, arch) = row.ok_or(TaskError::ContextNotFound)?;
    let target = decode_target(repository_id, arch)?;
    super::plans::lock_target(tx, &target).await?;
    require_live_target(tx, &target).await?;
    if kind == TaskKind::Resolve
        && let Some((id, existing)) = sqlx::query_as::<_, (i64, i64)>(
            "SELECT id, context_id FROM yocto_preparation_state
             WHERE repository_id = $1 AND arch = $2 AND kind = 'resolve'
               AND state IN ('pending', 'running') ORDER BY id DESC LIMIT 1",
        )
        .bind(target.repository_id)
        .bind(target.arch.as_str())
        .fetch_optional(&mut **tx)
        .await?
    {
        return if existing == context_id {
            Ok(id)
        } else {
            Err(TaskError::ResolveInFlight)
        };
    }
    enqueue_locked(tx, &target, kind, context_id, max_attempts, None, false).await
}

pub(super) async fn enqueue_locked(
    tx: &mut PgTransaction<'_>,
    target: &Target,
    kind: TaskKind,
    context_id: i64,
    max_attempts: NonZeroU16,
    watermarks: Option<(i64, i64)>,
    review_only: bool,
) -> Result<i64, TaskError> {
    let (generation, settled_at) = watermarks.unzip();
    let id = sqlx::query_scalar(
        "WITH input AS MATERIALIZED (
             SELECT nextval(pg_get_serial_sequence('yocto_preparations', 'id')::regclass) AS id,
                    c.repository_id, c.arch, c.inputs, c.digest, p.repo_shard_id,
                    coalesce(e.epoch, 1) AS epoch
             FROM yocto_contexts c JOIN repositories r ON r.id = c.repository_id
             JOIN projects p ON p.id = r.project_id AND p.deleted_at IS NULL
             LEFT JOIN leader_epochs e ON e.name = 'scheduler:' || c.arch AND e.epoch > 0
             WHERE c.id = $1 AND c.repository_id = $2 AND c.arch = $3
         ), job AS (
             INSERT INTO build_jobs (repository_id, arch, package_name, repo_shard_id, job_name,
                                     srcmd5, versrel, bcnt, epoch, kind, task_spec, max_attempts)
             SELECT repository_id, arch, '_yocto_prepare:' || $4::text || ':' || id,
                    repo_shard_id, 'yocto-prep-' || id, digest, '', 0, epoch,
                    'yocto_prepare', inputs, $5 FROM input
             RETURNING id AS job_id
         )
         INSERT INTO yocto_preparations (id, kind, context_id, repository_id, arch,
                                         generation, settled_at, job_id, review_only)
         OVERRIDING SYSTEM VALUE
         SELECT input.id, $4, $1, repository_id, arch, $6, $7, job.job_id, $8
         FROM input CROSS JOIN job
         RETURNING id",
    )
    .bind(context_id)
    .bind(target.repository_id)
    .bind(target.arch.as_str())
    .bind(kind.as_str())
    .bind(i32::from(max_attempts.get()))
    .bind(generation)
    .bind(settled_at)
    .bind(review_only)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(TaskError::ContextNotFound)?;
    wakeup::notify(tx, Topic::Dispatch, &format!("job:{}", target.arch)).await?;
    Ok(id)
}

/// Locates the preparation linked to the exact lease on the specified repository shard.
///
/// Includes a committed lease for replay while its attempt is still recorded,
/// and a live lease marked `badhost` for recovery. Does not load source routes
/// or authorize a write. Use [`assignment`] to obtain an active assignment.
///
/// # Errors
///
/// Returns an error for malformed data or PostgreSQL failures.
pub async fn lookup(
    conn: &mut PgConnection,
    repo_shard_id: i64,
    lease: JobLease,
) -> Result<Option<LeasedTask>, TaskError> {
    read_preparation(conn, Some(repo_shard_id), lease, true).await
}

pub(super) async fn read_preparation(
    conn: &mut PgConnection,
    repo_shard_id: Option<i64>,
    lease: JobLease,
    include_replay: bool,
) -> Result<Option<LeasedTask>, TaskError> {
    let (job_id, attempt, lease_id) = token(lease)?;
    sqlx::query_as::<_, PreparationRow>(
        "SELECT q.id, q.kind, q.context_id, q.repository_id, q.arch,
                (j.task_spec ->> 'domain_id')::bigint AS write_domain
         FROM yocto_preparations q JOIN build_jobs j ON j.id = q.job_id
         WHERE j.id = $1 AND j.kind = 'yocto_prepare' AND j.attempt = $2
           AND ($4::bigint IS NULL OR j.repo_shard_id = $4)
           AND (($5 AND j.committed_lease_id = $3)
                OR (j.lease_id = $3 AND j.state IN ('dispatched', 'building')
                    AND j.lease_expires_at > clock_timestamp()
                    AND (j.cancel_requested_at IS NULL OR ($5 AND j.cancel_mode = 'badhost'))))",
    )
    .bind(job_id)
    .bind(attempt)
    .bind(lease_id)
    .bind(repo_shard_id)
    .bind(include_replay)
    .fetch_optional(conn)
    .await?
    .map(|row| row.leased(lease))
    .transpose()
}

/// Returns the frozen preparation and trusted source routes for an active ordinary lease.
/// This snapshot does not authorize writes: recheck the lease in the write transaction.
///
/// # Errors
///
/// Returns an error for a malformed snapshot, broken routing, or database failure.
pub async fn assignment(
    conn: &mut PgConnection,
    lease: JobLease,
) -> Result<Option<Assignment>, TaskError> {
    let Some(task) = read_preparation(conn, None, lease, false).await? else {
        return Ok(None);
    };
    let context = context(conn, task.context_id)
        .await?
        .ok_or(TaskError::ContextNotFound)?;
    let inputs = &context.inputs;
    let bitbake = inputs["bitbake"]["project"]
        .as_str()
        .ok_or(TaskError::InvalidStoredValue)?;
    let layers = inputs["layers"]
        .as_array()
        .ok_or(TaskError::InvalidStoredValue)?;
    let projects = std::iter::once(Ok(bitbake))
        .chain(layers.iter().map(|layer| {
            layer["project"]
                .as_str()
                .ok_or(TaskError::InvalidStoredValue)
        }))
        .collect::<Result<std::collections::BTreeSet<_>, _>>()?;
    let urls = sqlx::query_as::<_, (String, String)>(
        "SELECT p.name, s.external_url FROM projects p
         JOIN storage_shards s ON s.id = p.src_shard_id
         WHERE p.deleted_at IS NULL AND p.name = ANY($1::text[])",
    )
    .bind(projects.iter().copied().collect::<Vec<_>>())
    .fetch_all(conn)
    .await?;
    if urls.len() != projects.len() {
        return Err(TaskError::InvalidStoredValue);
    }
    Ok(Some(Assignment {
        task,
        context,
        storage_urls: urls
            .into_iter()
            .map(|(name, url)| {
                name.parse()
                    .map(|name| (name, url))
                    .map_err(|_| TaskError::InvalidStoredValue)
            })
            .collect::<Result<_, _>>()?,
    }))
}

/// Locks a preparation target and verifies the exact live ordinary job lease.
///
/// # Errors
///
/// Returns [`TaskError::LeaseLost`] for a cancelled, stale, or expired lease.
pub async fn lock_lease(
    tx: &mut PgTransaction<'_>,
    lease: JobLease,
) -> Result<LeasedTask, TaskError> {
    let locked = lock_preparation(tx, None, lease).await?;
    locked.require_live(false)?;
    Ok(locked.task)
}

pub(super) async fn lock_for_target(
    tx: &mut PgTransaction<'_>,
    target: &Target,
    lease: JobLease,
) -> Result<Locked, TaskError> {
    // The caller fences the epoch and acquires only this target lock before
    // the job lock. An unrelated target in a submitted lease cannot add a lock.
    lock_linked_job(tx, target, None, lease).await
}

pub(super) async fn lock_preparation(
    tx: &mut PgTransaction<'_>,
    repo_shard_id: Option<i64>,
    lease: JobLease,
) -> Result<Locked, TaskError> {
    let task = read_preparation(tx, repo_shard_id, lease, true)
        .await?
        .ok_or(TaskError::LeaseLost)?;
    super::plans::lock_target(tx, &task.target).await?;
    lock_linked_job(tx, &task.target, repo_shard_id, lease).await
}

async fn lock_linked_job(
    tx: &mut PgTransaction<'_>,
    target: &Target,
    repo_shard_id: Option<i64>,
    lease: JobLease,
) -> Result<Locked, TaskError> {
    let (job_id, attempt, lease_id) = token(lease)?;
    let row = sqlx::query_as::<_, LockedRow>(
        "SELECT q.id, q.kind, q.context_id, q.repository_id, q.arch,
                (j.task_spec ->> 'domain_id')::bigint AS write_domain,
                q.state, q.output, q.resolved_context_id, q.generation, q.settled_at,
                j.lease_expires_at, j.cancel_mode,
                (j.committed_lease_id = $3) IS TRUE AS replay,
                (j.manifest_digest = sha256(convert_to($7, 'UTF8'))) IS TRUE AS badhost,
                j.max_attempts
         FROM yocto_preparations q JOIN build_jobs j ON j.id = q.job_id
         WHERE j.id = $1 AND j.kind = 'yocto_prepare' AND j.attempt = $2
           AND q.repository_id = $4 AND q.arch = $5
           AND ($6::bigint IS NULL OR j.repo_shard_id = $6)
           AND (j.committed_lease_id = $3 OR
                (j.lease_id = $3 AND j.state IN ('dispatched', 'building')))
         FOR UPDATE OF j",
    )
    .bind(job_id)
    .bind(attempt)
    .bind(lease_id)
    .bind(target.repository_id)
    .bind(target.arch.as_str())
    .bind(repo_shard_id)
    .bind(BADHOST_RECEIPT)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(TaskError::LeaseLost)?;
    if !row.replay {
        let live: bool = sqlx::query_scalar("SELECT ($1::timestamptz > clock_timestamp()) IS TRUE")
            .bind(row.lease_expires_at)
            .fetch_one(&mut **tx)
            .await?;
        if !live {
            return Err(TaskError::LeaseLost);
        }
    }
    Ok(Locked {
        task: row.preparation.leased(lease)?,
        state: row.state,
        output: row.output,
        resolved_context_id: row.resolved_context_id,
        generation: row.generation,
        settled_at: row.settled_at,
        replay: row.replay,
        badhost: row.badhost,
        cancel_mode: row.cancel_mode,
        max_attempts: row.max_attempts,
    })
}

/// Stores the exact completion receipt and releases the ordinary build-job lease.
/// Prefer `plans::complete_and_ingest` or `planning::complete_resolve` when installing
/// a verified result, and `downloads::complete_fetch` for verified downloads.
///
/// # Errors
///
/// Rejects a stale or cancelled lease, wrong phase, or conflicting replay. No
/// state or notifications are committed if any write fails.
pub async fn complete(
    tx: &mut PgTransaction<'_>,
    lease: JobLease,
    completion: Completion<'_>,
) -> Result<(), TaskError> {
    let mut savepoint = tx.begin().await?;
    let result = async {
        let locked = lock_preparation(&mut savepoint, None, lease).await?;
        complete_locked(&mut savepoint, &locked, completion).await
    }
    .await;
    pool::finish(savepoint, result).await
}

pub(super) async fn complete_locked(
    tx: &mut PgTransaction<'_>,
    locked: &Locked,
    completion: Completion<'_>,
) -> Result<(), TaskError> {
    let task = &locked.task;
    let kind = task.kind;
    let (id, attempt, lease_id) = token(task.lease)?;
    let artifact;
    let (state, output) = match completion {
        Completion::Planned { blob_sha256, stats } if kind == TaskKind::Plan => {
            require_object(stats)?;
            artifact = json!({ "blob_sha256": blob_sha256, "stats": stats });
            ("succeeded", &artifact)
        }
        Completion::Succeeded(output) if kind != TaskKind::Plan => ("succeeded", output),
        Completion::Failed(output) => ("failed", output),
        _ => return Err(TaskError::InvalidKind),
    };
    require_object(output)?;
    if locked.replay {
        return if locked.state.as_deref() == Some(state) && locked.output.as_ref() == Some(output) {
            Ok(())
        } else {
            Err(TaskError::Conflict)
        };
    }
    locked.require_live(false)?;
    let updated = sqlx::query(
        "UPDATE build_jobs SET state = 'finished', result = $2, manifest = '[]',
             manifest_digest = sha256(convert_to($3::jsonb::text, 'UTF8')),
             committed_lease_id = lease_id, committed_at = clock_timestamp(),
             finished_at = clock_timestamp(), updated_at = clock_timestamp(),
             lease_id = NULL, lease_expires_at = NULL, session_id = NULL
         WHERE id = $1 AND lease_expires_at > clock_timestamp()",
    )
    .bind(id)
    .bind(state)
    .bind(output)
    .execute(&mut **tx)
    .await?;
    if updated.rows_affected() == 0 {
        return Err(TaskError::LeaseLost);
    }
    sqlx::query("UPDATE build_jobs SET state = 'done' WHERE id = $1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "UPDATE yocto_preparations SET state = $2, output = $3, attempt = $4,
             committed_lease_id = $5, updated_at = clock_timestamp() WHERE id = $1",
    )
    .bind(task.id)
    .bind(state)
    .bind(output)
    .bind(attempt)
    .bind(lease_id)
    .execute(&mut **tx)
    .await?;
    notify_scheduler(tx, task.target.arch.as_str(), task.target.repository_id).await?;
    Ok(())
}

/// Settles a preparation's `BADHOST` outcome on its assigned repository shard.
///
/// The ordinary job records the worker-generation penalty. If attempts remain,
/// the same preparation is requeued; otherwise it is cancelled and the
/// scheduler is woken to reconcile its target. An exact replay does no work.
///
/// # Errors
///
/// Rejects wrong routes, expired or superseded leases, incompatible cancellation,
/// and conflicts with an already committed result.
pub async fn bad_host(
    tx: &mut PgTransaction<'_>,
    repo_shard_id: i64,
    lease: JobLease,
) -> Result<CommitStatus, TaskError> {
    let mut savepoint = tx.begin().await?;
    let result = bad_host_locked(&mut savepoint, repo_shard_id, lease).await;
    pool::finish(savepoint, result).await
}

async fn bad_host_locked(
    tx: &mut PgTransaction<'_>,
    repo_shard_id: i64,
    lease: JobLease,
) -> Result<CommitStatus, TaskError> {
    let locked = lock_preparation(tx, Some(repo_shard_id), lease).await?;
    if locked.replay {
        return if locked.badhost {
            Ok(CommitStatus::AlreadyCommitted)
        } else {
            Err(TaskError::Conflict)
        };
    }
    locked.require_live(true)?;
    let (id, attempt, lease_id) = token(lease)?;
    let updated = sqlx::query(
        "WITH live AS MATERIALIZED (
             SELECT id, checked_at FROM build_jobs,
                    (SELECT clock_timestamp() AS checked_at) AS clock
             WHERE id = $1 AND attempt = $2 AND lease_id = $3 AND lease_expires_at > checked_at
         )
         UPDATE build_jobs j SET state = 'scheduled', result = NULL, manifest = '[]',
             manifest_digest = sha256(convert_to($4, 'UTF8')),
             committed_lease_id = $3, committed_at = live.checked_at,
             badhosts = j.badhosts || jsonb_build_object(
                 j.worker_id, live.checked_at + $5::double precision * interval '1 second'),
             badhost_generations = j.badhost_generations ||
                 jsonb_build_object(j.worker_id, j.claimed_badhost_generation),
             updated_at = live.checked_at, lease_id = NULL, lease_expires_at = NULL,
             session_id = NULL, cancel_requested_at = NULL, cancel_mode = NULL
         FROM live WHERE j.id = live.id",
    )
    .bind(id)
    .bind(attempt)
    .bind(lease_id)
    .bind(BADHOST_RECEIPT)
    .bind(BADHOST_PENALTY.as_secs_f64())
    .execute(&mut **tx)
    .await?;
    if updated.rows_affected() == 0 {
        return Err(TaskError::LeaseLost);
    }
    let target = &locked.task.target;
    if attempt < locked.max_attempts {
        wakeup::notify(tx, Topic::Dispatch, &format!("job:{}", target.arch)).await?;
        return Ok(CommitStatus::Requeued);
    }
    sqlx::query(
        "UPDATE build_jobs SET state = 'failed', failure_reason = 'lease_retry_exhausted',
             finished_at = committed_at WHERE id = $1",
    )
    .bind(id)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "UPDATE yocto_preparations SET state = 'cancelled', attempt = $2,
             committed_lease_id = $3, updated_at = clock_timestamp() WHERE id = $1",
    )
    .bind(locked.task.id)
    .bind(attempt)
    .bind(lease_id)
    .execute(&mut **tx)
    .await?;
    notify_scheduler(tx, target.arch.as_str(), target.repository_id).await?;
    Ok(CommitStatus::Accepted)
}

/// Reads the output of a completed preparation, including sanitized errors.
///
/// # Errors
///
/// Returns a database error if PostgreSQL cannot read the output.
pub async fn output(conn: &mut PgConnection, task_id: i64) -> Result<Option<Value>, TaskError> {
    Ok(sqlx::query_scalar(
        "SELECT output FROM yocto_preparations WHERE id = $1 AND output IS NOT NULL",
    )
    .bind(task_id)
    .fetch_optional(conn)
    .await?)
}

/// Reads the newest fetch for the target and context after an exclusive preparation ID.
///
/// # Errors
///
/// Returns a database or decoding error if the fetch state could not be read.
pub async fn latest_fetch(
    conn: &mut PgConnection,
    target: &Target,
    context_id: i64,
    after_task_id: i64,
) -> Result<Option<(i64, TaskState)>, TaskError> {
    let row: Option<(i64, String)> = sqlx::query_as(
        "SELECT id, state FROM yocto_preparation_state
         WHERE repository_id = $1 AND arch = $2 AND context_id = $3 AND kind = 'fetch'
           AND id > $4 ORDER BY id DESC LIMIT 1",
    )
    .bind(target.repository_id)
    .bind(target.arch.as_str())
    .bind(context_id)
    .bind(after_task_id)
    .fetch_optional(conn)
    .await?;
    row.map(|(id, state)| {
        let state = TaskState::deserialize(StrDeserializer::<DeserializeError>::new(&state))
            .map_err(|_| TaskError::InvalidStoredValue)?;
        Ok((id, state))
    })
    .transpose()
}

/// Reports whether another fetch for the plan's exact context and target succeeded since install.
///
/// # Errors
///
/// Returns a database error if PostgreSQL cannot read the plan or fetch receipts.
pub async fn fetch_succeeded_since_plan(
    conn: &mut PgConnection,
    plan_id: i64,
    current_task_id: i64,
) -> Result<bool, TaskError> {
    Ok(sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (
             SELECT 1 FROM yocto_plans p JOIN yocto_preparations t
               ON t.repository_id = p.repository_id AND t.arch = p.arch AND t.context_id = p.context_id
             WHERE p.id = $1 AND t.kind = 'fetch' AND t.state = 'succeeded'
               AND t.id <> $2 AND t.updated_at >= p.created_at
         )",
    )
    .bind(plan_id)
    .bind(current_task_id)
    .fetch_one(conn)
    .await?)
}

pub(super) async fn require_live_target(
    conn: &mut PgConnection,
    target: &Target,
) -> Result<(), TaskError> {
    let live: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM repository_architectures ra
             JOIN repositories r ON r.id = ra.repository_id
             JOIN projects p ON p.id = r.project_id AND p.deleted_at IS NULL
             JOIN yocto_projects yp ON yp.project_id = p.id AND yp.role = 'composition'
             WHERE ra.repository_id = $1 AND ra.arch = $2
         )",
    )
    .bind(target.repository_id)
    .bind(target.arch.as_str())
    .fetch_one(conn)
    .await?;
    if !live {
        return Err(TaskError::TargetNotFound);
    }
    Ok(())
}

fn token(lease: JobLease) -> Result<(i64, i32, i64), TaskError> {
    let attempt = i32::try_from(lease.job.attempt.get()).map_err(|_| TaskError::LeaseLost)?;
    let lease_id = i64::try_from(lease.lease_id.get()).map_err(|_| TaskError::LeaseLost)?;
    Ok((lease.job.id.get(), attempt, lease_id))
}

fn require_object(value: &Value) -> Result<(), TaskError> {
    if !value.is_object() {
        return Err(TaskError::ExpectedObject);
    }
    Ok(())
}

fn decode_target(repository_id: i64, arch: String) -> Result<Target, TaskError> {
    Ok(Target {
        repository_id,
        arch: arch.try_into().map_err(|_| TaskError::InvalidStoredValue)?,
    })
}

#[derive(sqlx::FromRow)]
struct PreparationRow {
    id: i64,
    kind: String,
    context_id: i64,
    repository_id: i64,
    arch: String,
    write_domain: Option<i64>,
}

impl PreparationRow {
    fn leased(self, lease: JobLease) -> Result<LeasedTask, TaskError> {
        Ok(LeasedTask {
            id: self.id,
            lease,
            kind: self.kind.try_into()?,
            context_id: self.context_id,
            target: decode_target(self.repository_id, self.arch)?,
            write_domain: self.write_domain,
        })
    }
}

#[derive(sqlx::FromRow)]
struct LockedRow {
    #[sqlx(flatten)]
    preparation: PreparationRow,
    state: Option<String>,
    output: Option<Value>,
    resolved_context_id: Option<i64>,
    generation: Option<i64>,
    settled_at: Option<i64>,
    lease_expires_at: Option<time::OffsetDateTime>,
    cancel_mode: Option<String>,
    replay: bool,
    badhost: bool,
    max_attempts: i32,
}

pub(super) struct Locked {
    pub(super) task: LeasedTask,
    pub(super) resolved_context_id: Option<i64>,
    pub(super) generation: Option<i64>,
    pub(super) settled_at: Option<i64>,
    pub(super) replay: bool,
    state: Option<String>,
    output: Option<Value>,
    badhost: bool,
    cancel_mode: Option<String>,
    max_attempts: i32,
}

impl Locked {
    pub(super) fn require_live(&self, allow_badhost_cancel: bool) -> Result<(), TaskError> {
        if self.replay
            || (self.cancel_mode.is_some()
                && !(allow_badhost_cancel && self.cancel_mode.as_deref() == Some("badhost")))
        {
            return Err(TaskError::LeaseLost);
        }
        Ok(())
    }
}
