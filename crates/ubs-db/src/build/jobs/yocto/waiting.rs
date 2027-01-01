use std::collections::{BTreeMap, HashMap};

use sqlx::PgTransaction;
use sqlx::types::Json;
use ubs_model::types::{Arch, EffectivePolicy, JobId, ResourceVector};

use super::super::{
    BuildError, PgBuildJobQueue, ReaperEpoch, check, policies, pool, waiting::store_reasons,
};
use super::claim::{YoctoDomainCaps, YoctoDomainRef, domain_load};
use super::{YoctoDispatchKind, YoctoDispatchSpec};
use crate::build::scheduling::WaitDiagnostic;

/// A scheduled Yocto job and its current inputs for wait-reason classification.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct WaitingYoctoJob {
    /// Job ID.
    pub id: JobId,
    /// Target architecture.
    pub arch: Arch,
    /// Repository of the build destination.
    pub repository_id: i64,
    /// Execution contract, even if the stored snapshot is invalid.
    pub kind: YoctoDispatchKind,
    /// Whether the frozen spec is valid, independent of whether its domain still exists.
    pub snapshot_valid: bool,
    /// Frozen task inputs, when valid.
    pub task_spec: Option<YoctoDispatchSpec>,
    /// Bounds from resource failures of this job, if any.
    pub resource_floor: Option<ResourceVector>,
    /// Parallelism ceiling on the next retry, if any.
    pub retry_jobs_cap: Option<u32>,
    /// Effective control-plane policy for the composition, not a source package.
    pub policy: EffectivePolicy,
    /// Frozen write domain, or `None` when validation fails or the domain was removed.
    pub domain: Option<YoctoDomainRef>,
    /// Whether the write domain's active job count meets its cap in this snapshot.
    /// Always false when the domain is absent.
    pub domain_full: bool,
    /// Workers with an active exclusion for their current generation at the database snapshot.
    pub active_badhosts: BTreeMap<String, i64>,
}

#[derive(sqlx::FromRow)]
struct WaitingRow {
    id: i64,
    attempt: i32,
    arch: String,
    repository_id: i64,
    prepare: bool,
    resource_floor: Option<Json<ResourceVector>>,
    retry_jobs_cap: Option<i32>,
    task_spec: Option<String>,
    active_badhosts: Option<Json<BTreeMap<String, i64>>>,
}

impl PgBuildJobQueue {
    /// Classifies Yocto jobs, updating changed reasons and renewing bad-host evidence.
    ///
    /// Domain capacity is advisory here: callers can report worker admission failures
    /// even for a full domain. Claiming still enforces capacity under the dispatch lock.
    /// Returning `None` from the classifier clears any old reason.
    ///
    /// Each page commits independently. Continue from the returned ID when the scan
    /// filled the page, even if a job was claimed or locked before the update. The
    /// classifier runs before acquiring job row locks and must not block.
    ///
    /// # Errors
    ///
    /// Returns `InvalidInput` for a zero limit, `Fenced` for stale leadership,
    /// or an error when reading classification inputs or updating jobs fails.
    pub async fn refresh_yocto_wait_reasons(
        &self,
        fence: &ReaperEpoch,
        after: Option<JobId>,
        limit: u32,
        caps: &YoctoDomainCaps,
        classify: impl FnMut(&WaitingYoctoJob) -> Option<WaitDiagnostic> + Send,
    ) -> Result<Option<JobId>, BuildError> {
        if limit == 0 {
            return Err(BuildError::InvalidInput);
        }
        let mut tx = self.db.pool().begin().await?;
        let result = refresh_in_tx(&mut tx, fence, after, limit, caps, classify).await;
        pool::finish(tx, result).await
    }
}

async fn refresh_in_tx(
    tx: &mut PgTransaction<'_>,
    fence: &ReaperEpoch,
    after: Option<JobId>,
    limit: u32,
    caps: &YoctoDomainCaps,
    mut classify: impl FnMut(&WaitingYoctoJob) -> Option<WaitDiagnostic> + Send,
) -> Result<Option<JobId>, BuildError> {
    fence.fence(tx).await?;
    let mut rows = sqlx::query_as::<_, WaitingRow>(
        "SELECT id, attempt, arch, repository_id, kind = 'yocto_prepare' AS prepare,
                  resource_floor, retry_jobs_cap,
                  task_spec::text AS task_spec,
                  CASE WHEN badhosts <> '{}'::jsonb
                       THEN active_badhost_generations(badhosts, badhost_generations) END
                      AS active_badhosts
           FROM build_jobs
           WHERE id > $1 AND kind IN ('yocto_build', 'yocto_prepare')
                 AND state = 'scheduled' AND attempt < max_attempts
           ORDER BY id LIMIT $2",
    )
    .bind(after.map_or(0, JobId::get))
    .bind(i64::from(limit))
    .fetch_all(&mut **tx)
    .await?;
    let Some(last) = rows.last() else {
        return Ok(None);
    };
    let next = (rows.len() == limit as usize).then(|| JobId::new(last.id));
    let snapshots: Vec<_> = rows
        .iter_mut()
        .map(|row| {
            let kind = YoctoDispatchKind::from_prepare(row.prepare);
            (
                kind,
                check::yocto_snapshot(kind, row.task_spec.take().as_deref()),
            )
        })
        .collect();
    let mut domain_ids: Vec<_> = snapshots
        .iter()
        .filter_map(|(_, snapshot)| snapshot.as_ref().map(|(_, domain)| *domain))
        .collect();
    domain_ids.sort_unstable();
    domain_ids.dedup();
    let domains: HashMap<_, _> = domain_load(tx, &domain_ids)
        .await?
        .into_iter()
        .map(|load| {
            let full = load.active >= caps.cap(&load.name);
            let domain = YoctoDomainRef {
                id: load.id,
                name: load.name,
            };
            (load.id, (domain, full))
        })
        .collect();
    let policies =
        policies::load_effective_scopes(tx, rows.iter().map(|row| (row.repository_id, None)))
            .await?;
    let mut ids = Vec::with_capacity(rows.len());
    let mut attempts = Vec::with_capacity(rows.len());
    let mut diagnostics = Vec::with_capacity(rows.len());
    for ((row, (kind, snapshot)), policy) in rows.into_iter().zip(snapshots).zip(policies) {
        let domain = snapshot.as_ref().and_then(|(_, id)| domains.get(id));
        let job = WaitingYoctoJob {
            id: JobId::new(row.id),
            arch: row.arch.try_into()?,
            repository_id: row.repository_id,
            kind,
            snapshot_valid: snapshot.is_some(),
            task_spec: snapshot.map(|(spec, _)| spec),
            resource_floor: row.resource_floor.map(|value| value.0),
            retry_jobs_cap: row
                .retry_jobs_cap
                .map(u32::try_from)
                .transpose()
                .map_err(|_| BuildError::InvalidInput)?,
            policy,
            domain: domain.map(|(domain, _)| domain.clone()),
            domain_full: domain.is_some_and(|(_, full)| *full),
            active_badhosts: row.active_badhosts.map(|value| value.0).unwrap_or_default(),
        };
        ids.push(row.id);
        attempts.push(row.attempt);
        diagnostics.push(classify(&job));
    }
    store_reasons(tx, &ids, &attempts, &diagnostics).await?;
    Ok(next)
}
