//! Attempt telemetry archived alongside fenced result commits.

use std::num::NonZeroU32;

use sqlx::postgres::PgTransaction;
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool};
use time::OffsetDateTime;
use ubs_model::types::{BuildOutcome, MultibuildName, ResourceGrant, ResourceTelemetry};

use super::jobs::{JobAttempt, from_db_attempt};
use super::{BuildError, Target};

/// One accepted attempt's observed usage and actual resource grant, if available.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct TelemetryRow {
    /// Build attempt that produced the observation.
    pub job: JobAttempt,
    /// Database time of the accepted submission.
    pub finished_at: OffsetDateTime,
    /// Source revision checksum observed by the scheduler.
    pub srcmd5: String,
    /// Package version and release.
    pub versrel: String,
    /// Worker that owned the accepted lease.
    pub worker_id: String,
    /// Result accepted by the build state machine.
    pub outcome: BuildOutcome,
    /// Actual resources granted at dispatch.
    pub grant: Option<ResourceGrant>,
    /// Observations, with absent metrics kept distinct from zero.
    pub observations: ResourceTelemetry,
    /// Reader-safe explanation for an applied retry or accepted terminal failure.
    pub resolution_reason: Option<String>,
}

#[derive(sqlx::FromRow)]
struct HistoryRow {
    job_id: i64,
    attempt: i32,
    finished_at: OffsetDateTime,
    srcmd5: String,
    versrel: String,
    worker_id: String,
    outcome: Json<BuildOutcome>,
    grant: Option<Json<ResourceGrant>>,
    observations: Json<ResourceTelemetry>,
    resolution_reason: Option<String>,
}

/// Lists a package flavor's retained attempts newest first.
///
/// # Errors
///
/// Returns an error if the read fails or the stored telemetry is invalid.
pub async fn package_history(
    connection: &mut PgConnection,
    target: &Target,
    package: &MultibuildName,
    limit: u32,
) -> Result<Vec<TelemetryRow>, BuildError> {
    sqlx::query_as::<_, HistoryRow>(
        "SELECT job_id, attempt, finished_at, srcmd5, versrel, worker_id,
                to_jsonb(outcome) AS outcome, resource_grant AS grant, to_jsonb(t) AS observations,
                resolution_reason
         FROM build_resource_telemetry t
         WHERE repository_id = $1 AND arch = $2 AND package_name = $3 AND kind = 'package'
         ORDER BY finished_at DESC, job_id DESC, attempt DESC LIMIT $4",
    )
    .bind(target.repository_id)
    .bind(target.arch.as_str())
    .bind(package.as_str())
    .bind(i64::from(limit))
    .fetch_all(connection)
    .await?
    .into_iter()
    .map(|row| {
        Ok(TelemetryRow {
            job: from_db_attempt(row.job_id, row.attempt)?,
            finished_at: row.finished_at,
            srcmd5: row.srcmd5,
            versrel: row.versrel,
            worker_id: row.worker_id,
            outcome: row.outcome.0,
            grant: row.grant.map(|value| value.0),
            observations: row.observations.0,
            resolution_reason: row.resolution_reason,
        })
    })
    .collect()
}

/// Precreates and repairs UTC monthly partitions and drops expired whole months.
///
/// `None` uses the database default of 90 days. Migration-time precreation is separate.
///
/// # Errors
///
/// Returns an error if the retention does not fit a PostgreSQL `integer` or maintenance fails.
pub async fn maintain_partitions(
    pool: &PgPool,
    retention_days: Option<NonZeroU32>,
) -> Result<i32, BuildError> {
    match retention_days {
        Some(days) => {
            let days = i32::try_from(days.get()).map_err(|_| BuildError::InvalidInput)?;
            Ok(sqlx::query_scalar!(
                r#"SELECT build_resource_telemetry_maintain_partitions($1) AS "dropped!""#,
                days,
            )
            .fetch_one(pool)
            .await?)
        }
        None => Ok(sqlx::query_scalar!(
            r#"SELECT build_resource_telemetry_maintain_partitions() AS "dropped!""#,
        )
        .fetch_one(pool)
        .await?),
    }
}

/// Archives an accepted submission and learns only from its successful observations.
pub(super) async fn record_commit(
    tx: &mut PgTransaction<'_>,
    (id, attempt): (i64, i32),
    outcome: &str,
    observations: Option<&ResourceTelemetry>,
    reason: Option<&str>,
) -> Result<(), BuildError> {
    sqlx::query(
        "WITH observed AS (
             INSERT INTO build_resource_telemetry (
                 finished_at, job_id, attempt, repository_id, arch, package_name, kind, srcmd5,
                 versrel, recipe_type, execution_class, worker_id, resource_grant, outcome,
                 failure_class, main_wall_ms, main_cpu_ms, setup_ms, post_ms, working_set_peak,
                 memory_peak, disk_peak, oom_kills, metadata, resolution_reason
             )
             SELECT j.committed_at, j.id, j.attempt, j.repository_id, j.arch, j.package_name,
                 j.kind, j.srcmd5, j.versrel, coalesce(g.record ->> 'recipe_type', o.recipe_type),
                 coalesce(g.record ->> 'execution_class', o.execution_class), j.worker_id,
                 nullif(g.record -> 'actual', 'null'), $3, o.failure_class, o.main_wall_ms,
                 o.main_cpu_ms, o.setup_ms, o.post_ms, o.working_set_peak, o.memory_peak, o.disk_peak,
                 o.oom_kills, o.metadata, $5
             FROM build_jobs j
             CROSS JOIN LATERAL (
                 SELECT CASE WHEN j.resource_grant -> 'attempt' = to_jsonb(j.attempt)
                             THEN j.resource_grant END AS record
             ) g
             CROSS JOIN jsonb_to_record(coalesce($4::jsonb, '{}'::jsonb)) o(
                 recipe_type text, execution_class text, failure_class text,
                 main_wall_ms bigint, main_cpu_ms bigint, setup_ms bigint, post_ms bigint,
                 working_set_peak bigint, memory_peak bigint, disk_peak bigint, oom_kills bigint,
                 metadata jsonb
             )
             WHERE j.id = $1 AND j.attempt = $2
             RETURNING repository_id, arch, package_name, kind, memory_peak, disk_peak
         )
         INSERT INTO package_resource_profiles AS p (repository_id, arch, package_name, kind,
                                                      memory_peak, disk_peak)
         SELECT repository_id, arch, package_name, kind, memory_peak, disk_peak FROM observed
         WHERE $3 = 'succeeded' AND (memory_peak IS NOT NULL OR disk_peak IS NOT NULL)
         ON CONFLICT (repository_id, arch, package_name, kind) DO UPDATE SET
             memory_peak = greatest(p.memory_peak, EXCLUDED.memory_peak),
             disk_peak = greatest(p.disk_peak, EXCLUDED.disk_peak)
         WHERE EXCLUDED.memory_peak > p.memory_peak OR EXCLUDED.disk_peak > p.disk_peak
            OR (p.memory_peak IS NULL AND EXCLUDED.memory_peak IS NOT NULL)
            OR (p.disk_peak IS NULL AND EXCLUDED.disk_peak IS NOT NULL)",
    )
    .bind(id)
    .bind(attempt)
    .bind(outcome)
    .bind(observations.map(Json))
    .bind(reason)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
