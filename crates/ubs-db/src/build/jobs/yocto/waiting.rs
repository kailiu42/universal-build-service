use std::collections::{BTreeMap, HashMap};

use sqlx::PgTransaction;
use ubs_model::types::{Arch, JobId};

use super::super::{
    BuildError, DispatchKind, PgBuildJobQueue, PricedCandidate, ReaperEpoch, check, policies, pool,
    profiles,
    waiting::{store_reasons, waiting_rows},
};
use super::claim::{YoctoDomainCaps, YoctoDomainRef, domain_load};
use super::{YoctoDispatchKind, YoctoDispatchSpec};
use crate::build::scheduling::WaitDiagnostic;

/// A scheduled Yocto job and its current inputs for wait-reason classification.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct WaitingYoctoJob {
    /// Target architecture.
    pub arch: Arch,
    /// The same resource pricing inputs used for a Yocto claim.
    pub candidate: PricedCandidate<String>,
    /// Execution contract, even if the stored snapshot is invalid.
    pub kind: YoctoDispatchKind,
    /// Frozen task inputs, when valid, independent of whether the domain still exists.
    pub task_spec: Option<YoctoDispatchSpec>,
    /// Frozen write domain, or `None` when validation fails or the domain was removed.
    pub domain: Option<YoctoDomainRef>,
    /// Whether the write domain's active job count meets its cap in this snapshot.
    /// Always false when the domain is absent.
    pub domain_full: bool,
    /// Workers with an active exclusion for their current generation at the database snapshot.
    pub active_badhosts: BTreeMap<String, i64>,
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
    let mut rows = waiting_rows(tx, DispatchKind::Yocto.kinds(), after, limit).await?;
    let Some(last) = rows.last() else {
        return Ok(None);
    };
    let next = (rows.len() == limit as usize).then(|| JobId::new(last.candidate.id));
    let snapshots: Vec<_> = rows
        .iter_mut()
        .map(|row| {
            let kind = YoctoDispatchKind::from_prepare(row.candidate.prepare);
            (
                kind,
                check::yocto_snapshot(kind, row.candidate.task_spec.take().as_deref()),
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
    let policies = policies::load_effective_scopes(
        tx,
        rows.iter().map(|row| (row.candidate.repository_id, None)),
    )
    .await?;
    let profiles = profiles::load_pricing_batch(
        tx,
        "yocto_build",
        rows.iter().map(|row| {
            (
                row.candidate.repository_id,
                row.arch.as_str(),
                row.candidate.package_name.as_str(),
            )
        }),
    )
    .await?;
    let mut ids = Vec::with_capacity(rows.len());
    let mut attempts = Vec::with_capacity(rows.len());
    let mut diagnostics = Vec::with_capacity(rows.len());
    for (((mut row, (kind, snapshot)), policy), profile) in
        rows.into_iter().zip(snapshots).zip(policies).zip(profiles)
    {
        let domain = snapshot.as_ref().and_then(|(_, id)| domains.get(id));
        let name = std::mem::take(&mut row.candidate.package_name);
        ids.push(row.candidate.id);
        attempts.push(row.attempt);
        diagnostics.push(classify(&WaitingYoctoJob {
            arch: row.arch.try_into()?,
            candidate: row.candidate.price(name, policy, profile, None)?,
            kind,
            task_spec: snapshot.map(|(spec, _)| spec),
            domain: domain.map(|(domain, _)| domain.clone()),
            domain_full: domain.is_some_and(|(_, full)| *full),
            active_badhosts: row.active_badhosts.map(|value| value.0).unwrap_or_default(),
        }));
    }
    store_reasons(tx, &ids, &attempts, &diagnostics).await?;
    Ok(next)
}
