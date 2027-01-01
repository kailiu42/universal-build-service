use std::num::NonZeroU16;

use sqlx::{PgConnection, PgTransaction};
use time::OffsetDateTime;

use super::{LeasedTask, PreparationRow, TaskError, token};
use crate::{
    build::{
        SchedulerEpoch, Target,
        jobs::{BuildJobState, CancelMode, JobLease},
    },
    transitions::StateMachine as _,
};

/// Trusted storage route and lifecycle state of an exact preparation attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PreparationRoute {
    /// Preparation identity bound to the given lease.
    pub task: LeasedTask,
    /// Repository shard frozen when the job was enqueued.
    pub repo_shard_id: i64,
    /// Staging area name fixed by the ordinary job.
    pub job_name: String,
    /// Current ordinary job state.
    pub state: BuildJobState,
    /// Live deadline, using the DB clock. Absent for committed replays.
    pub lease_expires_at: Option<OffsetDateTime>,
    /// Requested cancellation of this live attempt, if any.
    pub cancel_mode: Option<CancelMode>,
    /// Whether this lease has a receipt and must be handled as a replay.
    pub committed: bool,
    /// Attempt budget frozen at enqueue.
    pub max_attempts: NonZeroU16,
}

/// Locates an exact active or committed preparation lease without a caller-supplied shard.
///
/// Active cancelled leases remain visible so the Gateway can apply the correct
/// cancellation behavior. A wrong attempt, stale token or expired lease is
/// absent. This snapshot authorizes routing, not writes.
///
/// # Errors
///
/// Returns an error for malformed IDs or stored state, or a PostgreSQL failure.
pub async fn locate_preparation(
    conn: &mut PgConnection,
    lease: JobLease,
) -> Result<Option<PreparationRoute>, TaskError> {
    read_route(conn, None, lease).await
}

pub(super) async fn read_route(
    conn: &mut PgConnection,
    repo_shard_id: Option<i64>,
    lease: JobLease,
) -> Result<Option<PreparationRoute>, TaskError> {
    let (id, attempt, lease_id) = token(lease)?;
    let row = sqlx::query_as::<_, RouteRow>(
        "SELECT q.id, q.kind, q.context_id, q.repository_id, q.arch,
                (j.task_spec ->> 'domain_id')::bigint AS write_domain,
                j.repo_shard_id, j.job_name, j.state, j.lease_expires_at, j.cancel_mode,
                (j.committed_lease_id = $3) IS TRUE AS committed, j.max_attempts
         FROM yocto_preparations q JOIN build_jobs j ON j.id = q.job_id
         WHERE j.id = $1 AND j.kind = 'yocto_prepare' AND j.attempt = $2
           AND ($4::bigint IS NULL OR j.repo_shard_id = $4)
           AND (j.committed_lease_id = $3
                OR (j.lease_id = $3 AND j.state IN ('dispatched', 'building')
                    AND j.lease_expires_at > clock_timestamp()))",
    )
    .bind(id)
    .bind(attempt)
    .bind(lease_id)
    .bind(repo_shard_id)
    .fetch_optional(conn)
    .await?;
    row.map(|row| {
        Ok(PreparationRoute {
            task: row.preparation.leased(lease)?,
            repo_shard_id: row.repo_shard_id,
            job_name: row.job_name,
            state: BuildJobState::from_db_str(&row.state).ok_or(TaskError::InvalidStoredValue)?,
            lease_expires_at: row.lease_expires_at,
            cancel_mode: row
                .cancel_mode
                .as_deref()
                .map(CancelMode::parse)
                .transpose()
                .map_err(|_| TaskError::InvalidStoredValue)?,
            committed: row.committed,
            max_attempts: u16::try_from(row.max_attempts)
                .ok()
                .and_then(NonZeroU16::new)
                .ok_or(TaskError::InvalidStoredValue)?,
        })
    })
    .transpose()
}

/// Reads and fences the current scheduler epoch for a preparation completion.
///
/// Call in the result transaction before acquiring the target or job lock;
/// never use the job's original enqueue epoch for this purpose.
///
/// # Errors
///
/// Returns [`TaskError::EpochUnavailable`] if the target has no scheduler
/// epoch, or a database error.
pub async fn completion_epoch(
    tx: &mut PgTransaction<'_>,
    target: &Target,
) -> Result<SchedulerEpoch, TaskError> {
    let epoch = sqlx::query_scalar(
        "SELECT epoch FROM leader_epochs WHERE name = $1 AND epoch > 0 FOR SHARE",
    )
    .bind(SchedulerEpoch::election_name(&target.arch))
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(TaskError::EpochUnavailable)?;
    Ok(SchedulerEpoch {
        arch: target.arch.clone(),
        epoch,
    })
}

#[derive(sqlx::FromRow)]
struct RouteRow {
    #[sqlx(flatten)]
    preparation: PreparationRow,
    repo_shard_id: i64,
    job_name: String,
    state: String,
    lease_expires_at: Option<OffsetDateTime>,
    cancel_mode: Option<String>,
    committed: bool,
    max_attempts: i32,
}
