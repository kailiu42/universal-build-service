//! Fenced classification of scheduled jobs without blocking dispatch.

use std::collections::BTreeMap;

use sqlx::PgTransaction;
use sqlx::types::Json;
use ubs_model::types::{Arch, JobId, MultibuildName, WaitReason};

use super::super::scheduling::WaitDiagnostic;
use super::{
    BuildError, CandidateRow, PgBuildJobQueue, PricedCandidate, ReaperEpoch, check, job_write,
    policies, pool, profiles,
};

/// A scheduled job and the effective policy a worker must satisfy.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct WaitingJob {
    /// Target architecture.
    pub arch: Arch,
    /// The same pricing inputs used for a package claim.
    pub candidate: PricedCandidate,
    /// Workers with an active exclusion for their current generation at the database snapshot.
    pub active_badhosts: BTreeMap<String, i64>,
}

impl PgBuildJobQueue {
    /// Classifies a page of eligible jobs, updating changed reasons and renewing bad-host evidence.
    ///
    /// Each page commits independently. Continue from the returned ID when the scan
    /// filled the page, even if a job was claimed or locked before the update. The
    /// classifier runs before acquiring job row locks and must not block.
    ///
    /// # Errors
    ///
    /// Returns `InvalidInput` for a zero limit, `Fenced` for stale leadership,
    /// or an error when reading policies or updating jobs fails.
    pub async fn refresh_wait_reasons(
        &self,
        fence: &ReaperEpoch,
        after: Option<JobId>,
        limit: u32,
        classify: impl FnMut(&WaitingJob) -> Option<WaitDiagnostic> + Send,
    ) -> Result<Option<JobId>, BuildError> {
        if limit == 0 {
            return Err(BuildError::InvalidInput);
        }
        let mut tx = self.db.pool().begin().await?;
        let result = refresh_in_tx(&mut tx, fence, after, limit, classify).await;
        pool::finish(tx, result).await
    }
}

#[derive(sqlx::FromRow)]
pub(super) struct WaitingRow {
    #[sqlx(flatten)]
    pub(super) candidate: CandidateRow,
    pub(super) attempt: i32,
    pub(super) arch: String,
    pub(super) active_badhosts: Option<Json<BTreeMap<String, i64>>>,
}

pub(super) async fn waiting_rows(
    tx: &mut PgTransaction<'_>,
    kinds: &[&str],
    after: Option<JobId>,
    limit: u32,
) -> Result<Vec<WaitingRow>, BuildError> {
    Ok(sqlx::query_as::<_, WaitingRow>(
        "SELECT j.id, j.attempt, j.arch, j.repository_id, j.package_name, j.versrel, j.buildinfo,
                j.kind = 'yocto_prepare' AS prepare,
                j.recipe_type, j.recipe_max_jobs, j.dispatch_score, j.ready_at, j.resource_retries,
                j.resource_floor, j.task_spec::text AS task_spec,
                EXISTS (SELECT FROM build_followups f WHERE f.job_id = j.id) AS pesign_followup,
                CASE WHEN j.badhosts <> '{}'::jsonb
                     THEN active_badhost_generations(j.badhosts, j.badhost_generations) END
                    AS active_badhosts
         FROM build_jobs j
         WHERE j.id > $1 AND j.kind = ANY($2) AND j.state = 'scheduled' AND j.attempt < j.max_attempts
         ORDER BY j.id LIMIT $3",
    )
    .bind(after.map_or(0, JobId::get))
    .bind(kinds)
    .bind(i64::from(limit))
    .fetch_all(&mut **tx)
    .await?)
}

async fn refresh_in_tx(
    tx: &mut PgTransaction<'_>,
    fence: &ReaperEpoch,
    after: Option<JobId>,
    limit: u32,
    mut classify: impl FnMut(&WaitingJob) -> Option<WaitDiagnostic> + Send,
) -> Result<Option<JobId>, BuildError> {
    fence.fence(tx).await?;
    let rows = waiting_rows(tx, &["package"], after, limit).await?;
    let Some(last) = rows.last() else {
        return Ok(None);
    };
    let next = (rows.len() == limit as usize).then(|| JobId::new(last.candidate.id));
    let rows = rows
        .into_iter()
        .map(|mut row| {
            let package = std::mem::take(&mut row.candidate.package_name).try_into()?;
            Ok((row, package))
        })
        .collect::<Result<Vec<(_, MultibuildName)>, BuildError>>()?;
    let policies = policies::load_effective_scopes(
        tx,
        rows.iter()
            .map(|(row, package)| (row.candidate.repository_id, Some(package))),
    )
    .await?;
    let profiles = profiles::load_pricing_batch(
        tx,
        "package",
        rows.iter().map(|(row, package)| {
            (
                row.candidate.repository_id,
                row.arch.as_str(),
                package.as_str(),
            )
        }),
    )
    .await?;
    let mut ids = Vec::with_capacity(rows.len());
    let mut attempts = Vec::with_capacity(rows.len());
    let mut diagnostics = Vec::with_capacity(rows.len());
    for (((row, package), policy), profile) in rows.into_iter().zip(policies).zip(profiles) {
        let buildinfo = check::package_snapshot(
            row.candidate.buildinfo.as_deref(),
            row.candidate.recipe_type.as_deref(),
        );
        ids.push(row.candidate.id);
        attempts.push(row.attempt);
        diagnostics.push(classify(&WaitingJob {
            arch: row.arch.try_into()?,
            candidate: row.candidate.price(package, policy, profile, buildinfo)?,
            active_badhosts: row.active_badhosts.map(|value| value.0).unwrap_or_default(),
        }));
    }
    store_reasons(tx, &ids, &attempts, &diagnostics).await?;
    Ok(next)
}

pub(super) async fn store_reasons(
    tx: &mut PgTransaction<'_>,
    ids: &[i64],
    attempts: &[i32],
    diagnostics: &[Option<WaitDiagnostic>],
) -> Result<(), BuildError> {
    let mut reasons = Vec::with_capacity(diagnostics.len());
    let mut badhosts = Vec::with_capacity(diagnostics.len());
    for diagnostic in diagnostics {
        let (reason, workers) = match diagnostic {
            Some(WaitDiagnostic::Other(reason)) => (Some(reason.as_str()), None),
            Some(WaitDiagnostic::UnfrozenInputs) => (Some(WaitReason::Capabilities.as_str()), None),
            Some(WaitDiagnostic::Badhost(workers)) => (None, Some(Json(workers))),
            None => (None, None),
        };
        reasons.push(reason);
        badhosts.push(workers);
    }
    sqlx::query!(
        "WITH locked AS MATERIALIZED (
             SELECT j.id, reason.value, reason.badhosts
             FROM unnest($1::bigint[], $2::integer[], $3::text[], $4::jsonb[])
                 AS reason(id, attempt, value, badhosts)
             JOIN build_jobs j ON j.id = reason.id AND j.attempt = reason.attempt
             WHERE j.state = 'scheduled' AND j.attempt < j.max_attempts
               AND (j.wait_reason IS DISTINCT FROM reason.value
                    OR j.badhost_wait_workers IS DISTINCT FROM reason.badhosts
                    OR reason.badhosts IS NOT NULL)
             ORDER BY j.id FOR UPDATE OF j SKIP LOCKED
         )
         UPDATE build_jobs j SET wait_reason = locked.value,
             badhost_wait_workers = locked.badhosts,
             badhost_wait_checked_at = CASE WHEN locked.badhosts IS NOT NULL
                                            THEN transaction_timestamp() END
         FROM locked WHERE j.id = locked.id",
        ids,
        attempts,
        &reasons as _,
        &badhosts as _,
    )
    .execute(&mut **tx)
    .await
    .map_err(job_write)?;
    Ok(())
}
