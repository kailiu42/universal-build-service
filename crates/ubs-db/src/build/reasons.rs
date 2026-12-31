//! Current reasons for public package scheduling, independent of job retention.

use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use sqlx::{PgConnection, PgTransaction};
use ubs_model::types::{JobId, MultibuildName, SrcMd5};

use super::jobs::producer_base_name;
use super::{BuildError, Target};

/// One input change in the scheduler's comparison, in the scheduler's order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageChange {
    /// Kind of change.
    pub change: String,
    /// Input key affected by the change.
    pub key: String,
}

/// Explanation of the latest public enqueue for one package or flavor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildReason {
    /// Human-readable scheduling explanation.
    pub explain: String,
    /// Scheduling time as Unix seconds.
    pub time: i64,
    /// Source digest from the comparison baseline, when known.
    pub oldsource: Option<SrcMd5>,
    /// Ordered input changes, including repeated entries.
    pub packagechange: Vec<PackageChange>,
}

/// A reason captured alongside a newly enqueued public package job.
#[derive(Debug)]
pub struct ReasonWrite<'a> {
    /// Durable ID of the source package, which can belong to another project.
    pub package_id: i64,
    /// Exact scheduled name, including any multibuild flavor.
    pub package_name: &'a MultibuildName,
    /// Job just enqueued for this package in the caller's transaction.
    pub job_id: JobId,
    /// Comparison captured by the scheduler for this enqueue.
    pub reason: &'a BuildReason,
}

/// Reads the current reason for a resolved target and live package in one snapshot.
///
/// Returns `None` for an absent reason, a removed target or package, or a
/// package incarnation or flavor that does not match. The reason survives later
/// checks and job cleanup.
///
/// # Errors
///
/// Returns an error if the database cannot read or decode the stored reason.
pub async fn current_build_reason(
    conn: &mut PgConnection,
    target: &Target,
    package_id: i64,
    package: &MultibuildName,
) -> Result<Option<BuildReason>, BuildError> {
    let row = sqlx::query!(
        r#"SELECT b.explain, b.time, b.oldsource,
                  b.packagechange AS "packagechange: Json<Vec<PackageChange>>"
           FROM package_build_reasons b
           JOIN repository_architectures a USING (repository_id, arch)
           JOIN repositories r ON r.id = a.repository_id
           JOIN projects p ON p.id = r.project_id AND p.deleted_at IS NULL
           JOIN packages k ON k.id = b.package_id AND k.deleted_at IS NULL AND k.name = $5
           JOIN projects src ON src.id = k.project_id AND src.deleted_at IS NULL
           WHERE b.repository_id = $1 AND b.arch = $2
             AND b.package_id = $3 AND b.package_name = $4"#,
        target.repository_id,
        target.arch.as_str(),
        package_id,
        package.as_str(),
        producer_base_name(package),
    )
    .fetch_optional(conn)
    .await?;

    row.map(|row| {
        Ok(BuildReason {
            explain: row.explain,
            time: row.time,
            oldsource: row.oldsource.map(SrcMd5::try_from).transpose()?,
            packagechange: row.packagechange.0,
        })
    })
    .transpose()
}

pub(super) async fn upsert(
    tx: &mut PgTransaction<'_>,
    target: &Target,
    epoch: i64,
    entry: &ReasonWrite<'_>,
) -> Result<(), BuildError> {
    // The caller holds the snapshot row lock. Read the generation produced by
    // that write, not the base generation supplied before the scheduling pass.
    let result = sqlx::query!(
        "INSERT INTO package_build_reasons
             (repository_id, arch, package_id, package_name, decision_generation,
              explain, time, oldsource, packagechange)
         SELECT j.repository_id, j.arch, producer.package_id, j.package_name,
                s.decision_generation, $8, $9, $10, $11
         FROM build_jobs j
         JOIN build_job_producers producer ON producer.job_id = j.id
         JOIN prpa_state s USING (repository_id, arch)
         JOIN repositories r ON r.id = j.repository_id
         JOIN projects p ON p.id = r.project_id AND p.deleted_at IS NULL
         JOIN packages k ON k.id = producer.package_id AND k.deleted_at IS NULL AND k.name = $7
         JOIN projects src ON src.id = k.project_id AND src.deleted_at IS NULL
         WHERE j.id = $1 AND j.repository_id = $2 AND j.arch = $3
           AND producer.package_id = $4 AND j.package_name = $5 AND j.epoch = $6
           AND producer.enqueue_txid = pg_current_xact_id()
           AND j.kind = 'package' AND j.scc_generation IS NULL
           AND j.state = 'scheduled' AND j.attempt = 0 AND j.cancel_requested_at IS NULL
         ON CONFLICT (repository_id, arch, package_id, package_name) DO UPDATE
         SET decision_generation = EXCLUDED.decision_generation,
             explain = EXCLUDED.explain, time = EXCLUDED.time,
             oldsource = EXCLUDED.oldsource, packagechange = EXCLUDED.packagechange",
        entry.job_id.get(),
        target.repository_id,
        target.arch.as_str(),
        entry.package_id,
        entry.package_name.as_str(),
        epoch,
        producer_base_name(entry.package_name),
        entry.reason.explain,
        entry.reason.time,
        entry.reason.oldsource.as_ref().map(SrcMd5::as_str),
        Json(entry.reason.packagechange.as_slice()) as _,
    )
    .execute(&mut **tx)
    .await?;
    if result.rows_affected() == 0 {
        return Err(BuildError::InvalidInput);
    }
    Ok(())
}
