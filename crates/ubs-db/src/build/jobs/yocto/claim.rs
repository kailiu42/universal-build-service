use std::collections::{BTreeMap, HashMap};
use std::num::NonZeroU32;
use std::time::Duration;

use sqlx::{Acquire, PgConnection, PgTransaction};
use ubs_model::types::{Arch, GrantRecord, JobId};

use crate::{advisory, lease::Claim, pool};

use super::super::{
    BuildError, BuildJobSelector, CandidateRow, DispatchKind, DispatchWorker, JobLease,
    MATCH_BATCH, MATCH_BUDGET, MatchCursor, PgBuildJobQueue, PricedCandidate, assign_rows,
    assignment_args, badhost, candidate_page, check, claim_policy_is_current, policies, profiles,
};
use super::{YoctoDispatchKind, YoctoDispatchSpec};

/// Worker payload of a claimed Yocto job.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct YoctoClaim {
    /// Fencing token for the assignment view and subsequent worker updates.
    pub lease: JobLease,
    /// Scheduler-supplied name of the job's staging area.
    pub job_name: String,
    /// Execution contract for the assignment identified by this lease.
    pub kind: YoctoDispatchKind,
}

/// Concurrent active jobs allowed per Yocto write domain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YoctoDomainCaps {
    /// Cap for a domain without a named override.
    pub default: NonZeroU32,
    /// Caps keyed by the exact domain name.
    pub overrides: BTreeMap<String, NonZeroU32>,
}

impl YoctoDomainCaps {
    pub(super) fn cap(&self, name: &str) -> i64 {
        i64::from(
            self.overrides
                .get(name)
                .copied()
                .unwrap_or(self.default)
                .get(),
        )
    }
}

/// The write domain fixed in a Yocto job's execution spec.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct YoctoDomainRef {
    /// Frozen domain ID.
    pub id: i64,
    /// Domain name, used to select the configured cap.
    pub name: String,
}

/// Pricing inputs for a Yocto job and its write domain.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct YoctoPricedCandidate {
    /// Resource policy, profile, and retry inputs.
    pub candidate: PricedCandidate<String>,
    /// Write domain that exists in the pricing snapshot.
    pub domain: YoctoDomainRef,
    /// Frozen task inputs under the same row lock used for claiming.
    pub task_spec: YoctoDispatchSpec,
}

impl PgBuildJobQueue {
    /// Checks whether this architecture has scheduled Yocto work below its attempt limit.
    ///
    /// This wakeup hint is not worker-specific and ignores badhost penalties, domain caps,
    /// and execution preflight. Actual eligibility is checked when claiming.
    ///
    /// # Errors
    ///
    /// Returns a database error if the hint cannot be read.
    pub async fn has_claimable_yocto(&self, arch: &Arch) -> Result<bool, BuildError> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS (
                   SELECT 1 FROM build_jobs WHERE arch = $1
                     AND kind IN ('yocto_build', 'yocto_prepare')
                     AND state = 'scheduled' AND attempt < max_attempts
               )",
        )
        .bind(arch.as_str())
        .fetch_one(self.db.pool())
        .await?)
    }

    /// Prices a bounded page of eligible Yocto jobs and claims at most one.
    ///
    /// As in [`Self::claim_priced`], the callback runs under row locks, must not
    /// block, and may choose only from its current page. It may be called again if
    /// the chosen domain filled concurrently or policy changed. The grant is
    /// stamped with the new attempt.
    ///
    /// Jobs with invalid specs or missing write domains are skipped before pricing.
    /// For these rows, or a scheduled job that fails execution or routing preflight, use
    /// [`PgBuildJobs::fail_unassignable`](super::super::PgBuildJobs::fail_unassignable)
    /// on the observed scheduled attempt after this call returns. Build preflight is
    /// available through
    /// [`PgBuildJobs::yocto_assignment_preflight`](super::super::PgBuildJobs::yocto_assignment_preflight);
    /// it is separate from the active lease view used after claiming.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid dispatch parameters, an out-of-page choice,
    /// or a database failure. The transaction rolls back before returning the error.
    pub async fn claim_yocto_priced(
        &self,
        selector: &BuildJobSelector,
        lease: Duration,
        worker: &str,
        cursor: &mut MatchCursor,
        caps: &YoctoDomainCaps,
        price: impl FnMut(&[YoctoPricedCandidate]) -> Option<(JobId, GrantRecord)> + Send,
    ) -> Result<Option<Claim<YoctoClaim>>, BuildError> {
        let micros = assignment_args(selector, lease, worker)?;
        let worker = DispatchWorker {
            pesign_followups: false,
            kind: DispatchKind::Yocto,
            ..self.worker(worker)
        };
        let mut tx = self
            .db
            .pool()
            .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
            .await?;
        let result = claim_in_tx(&mut tx, selector, micros, worker, cursor, caps, price).await;
        let (claim, next_cursor) = pool::finish(tx, result).await?;
        *cursor = next_cursor;
        Ok(claim)
    }
}

async fn claim_in_tx(
    tx: &mut PgTransaction<'_>,
    selector: &BuildJobSelector,
    micros: i64,
    worker: DispatchWorker<'_>,
    cursor: &MatchCursor,
    caps: &YoctoDomainCaps,
    mut price: impl FnMut(&[YoctoPricedCandidate]) -> Option<(JobId, GrantRecord)> + Send,
) -> Result<(Option<Claim<YoctoClaim>>, MatchCursor), BuildError> {
    let generation =
        badhost::generation(tx, worker.id, selector.worker_incarnation.as_deref()).await?;
    let mut position = cursor.0.unwrap_or((f64::INFINITY, 0));
    let mut scanned = 0;
    while scanned < MATCH_BUDGET {
        let page_size = MATCH_BATCH.min(MATCH_BUDGET - scanned);
        let page = candidate_page(
            tx,
            &selector.arch,
            position,
            page_size,
            worker,
            generation,
            true,
        )
        .await?;
        let Some(last) = page.last() else {
            break;
        };
        position = (last.dispatch_score, last.id);
        let page_len = page.len() as i64;
        let mut candidates = priceable_page(tx, &selector.arch, page, caps).await?;
        while !candidates.is_empty() {
            let Some((id, grant)) = price(&candidates) else {
                break;
            };
            let index = candidates
                .iter()
                .position(|candidate| candidate.candidate.id == id)
                .ok_or(BuildError::InvalidInput)?;
            let domain_id = candidates[index].domain.id;
            // Keep job-row -> domain lock ordering. Roll back the savepoint
            // before trying another domain, so no claim holds two domain locks.
            let mut gate = tx.begin().await?;
            advisory::xact_lock(&mut gate, "yocto-domain-dispatch", &domain_id.to_string()).await?;
            // A new READ COMMITTED statement sees assignments made by the preceding lock holder.
            let current = domain_load(&mut gate, &[domain_id]).await?;
            if !current
                .first()
                .is_some_and(|load| load.active < caps.cap(&load.name))
            {
                gate.rollback().await?;
                candidates.retain(|candidate| candidate.domain.id != domain_id);
                continue;
            }
            let candidate = &candidates[index].candidate;
            if !claim_policy_is_current(&mut gate, candidate.repository_id, None, &candidate.policy)
                .await?
            {
                gate.rollback().await?;
                candidates.remove(index);
                continue;
            }
            let mut rows = assign_rows(
                &mut gate,
                selector,
                1,
                micros,
                worker,
                Some(&[id.get()]),
                Some(&grant),
            )
            .await?;
            let Some(row) = rows.pop() else {
                gate.rollback().await?;
                candidates.remove(index);
                continue;
            };
            let kind = candidates[index].task_spec.kind();
            let claim = row.claim(|lease, job_name, _| {
                Ok(YoctoClaim {
                    lease,
                    job_name,
                    kind,
                })
            })?;
            gate.commit().await?;
            return Ok((Some(claim), MatchCursor::default()));
        }
        scanned += page_len;
        if page_len < page_size {
            break;
        }
    }
    Ok((
        None,
        MatchCursor((scanned == MATCH_BUDGET).then_some(position)),
    ))
}

#[derive(sqlx::FromRow)]
pub(super) struct DomainLoad {
    pub(super) id: i64,
    pub(super) name: String,
    pub(super) active: i64,
}

pub(super) async fn domain_load(
    conn: &mut PgConnection,
    ids: &[i64],
) -> Result<Vec<DomainLoad>, BuildError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    Ok(sqlx::query_as::<_, DomainLoad>(
        "SELECT d.id, d.name, count(j.id) AS active
           FROM yocto_domains d
           LEFT JOIN build_jobs j ON j.state IN ('dispatched', 'building')
             AND j.kind IN ('yocto_build', 'yocto_prepare')
             AND ((j.kind = 'yocto_build'
                   AND j.task_spec #> '{execution,domain_chain,0}' = to_jsonb(d.id))
                 OR (j.kind = 'yocto_prepare' AND j.task_spec -> 'domain_id' = to_jsonb(d.id)))
           WHERE d.id = ANY($1)
           GROUP BY d.id",
    )
    .bind(ids)
    .fetch_all(conn)
    .await?)
}

async fn priceable_page(
    conn: &mut PgConnection,
    arch: &Arch,
    page: Vec<CandidateRow>,
    caps: &YoctoDomainCaps,
) -> Result<Vec<YoctoPricedCandidate>, BuildError> {
    let page: Vec<_> = page
        .into_iter()
        .filter_map(|mut row| {
            let kind = YoctoDispatchKind::from_prepare(row.prepare);
            let (spec, domain_id) = check::yocto_snapshot(kind, row.task_spec.take().as_deref())?;
            Some((row, spec, domain_id))
        })
        .collect();
    let ids: Vec<_> = page.iter().map(|&(_, _, domain_id)| domain_id).collect();
    let loads: HashMap<_, _> = domain_load(conn, &ids)
        .await?
        .into_iter()
        .map(|load| (load.id, load))
        .collect();
    let page: Vec<_> = page
        .into_iter()
        .filter_map(|(row, spec, domain_id)| {
            let load = loads.get(&domain_id)?;
            (load.active < caps.cap(&load.name)).then_some((row, spec, load))
        })
        .collect();
    if page.is_empty() {
        return Ok(Vec::new());
    }
    let policies = policies::load_effective_scopes(
        conn,
        page.iter().map(|(row, _, _)| (row.repository_id, None)),
    )
    .await?;
    let profiles = profiles::load_pricing_batch(
        conn,
        "yocto_build",
        page.iter()
            .map(|(row, _, _)| (row.repository_id, arch.as_str(), row.package_name.as_str())),
    )
    .await?;
    page.into_iter()
        .zip(policies)
        .zip(profiles)
        .map(|(((mut row, task_spec, load), policy), profile)| {
            let profile_name = std::mem::take(&mut row.package_name);
            Ok(YoctoPricedCandidate {
                candidate: row.price(profile_name, policy, profile, None)?,
                task_spec,
                domain: YoctoDomainRef {
                    id: load.id,
                    name: load.name.clone(),
                },
            })
        })
        .collect()
}
