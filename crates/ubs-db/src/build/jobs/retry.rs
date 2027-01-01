use std::collections::HashSet;

use sqlx::PgConnection;
use sqlx::types::Json;
use ubs_model::types::{Arch, EffectivePolicy, GrantRecord, MultibuildName, RetryState};

use super::{BuildError, JobAttempt, PgBuildJobs, policies};

const MAX_RESOURCE_RETRIES: u8 = 3;

#[derive(sqlx::FromRow)]
struct RetryRow {
    repository_id: i64,
    arch: String,
    kind: String,
    package_name: String,
    max_attempts: i32,
    worker_id: String,
    resource_grant: Json<GrantRecord>,
    resource_retries: i32,
    badhosts: Vec<String>,
}

/// Current attempt and policy inputs for deciding whether a failed build can retry.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RetryContext {
    /// Grant used by the failed attempt.
    pub grant: GrantRecord,
    /// Budget consumed by previous attempts of this job.
    pub state: RetryState,
    /// Current resource policy for the build's destination.
    pub policy: EffectivePolicy,
    /// Build architecture.
    pub arch: Arch,
    /// Overall limit on attempts, including non-resource retries.
    pub max_attempts: i32,
    /// Worker assigned to the attempt.
    pub worker_id: String,
    /// Workers still excluded from this job at the time of the read.
    pub badhosts: HashSet<String>,
}

impl PgBuildJobs {
    /// Reads retry inputs for the matching active attempt without taking a row lock.
    ///
    /// An inactive or superseded attempt, or one without a matching grant, returns
    /// `None`. Committing the result must still fence the attempt and lease.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid attempt token or a failed read or decode.
    pub async fn retry_context(
        &self,
        conn: &mut PgConnection,
        job: JobAttempt,
    ) -> Result<Option<RetryContext>, BuildError> {
        let (id, attempt) = job.db()?;
        let row = sqlx::query_as::<_, RetryRow>(
            "SELECT repository_id, arch, kind, package_name, max_attempts, worker_id,
                      resource_grant, resource_retries,
                      ARRAY(
                          SELECT excluded.worker_id FROM jsonb_object_keys(badhosts) AS excluded(worker_id)
                          LEFT JOIN workers w ON w.worker_id = excluded.worker_id
                          WHERE badhost_deadline(badhosts, badhost_generations, excluded.worker_id,
                              coalesce(w.badhost_generation, 0)) > statement_timestamp()
                      ) AS badhosts
               FROM build_jobs
               WHERE id = $1 AND attempt = $2 AND kind IN ('package', 'yocto_build', 'yocto_prepare')
                   AND state IN ('dispatched', 'building')
                   AND resource_grant -> 'attempt' = to_jsonb(attempt)",
        )
        .bind(id)
        .bind(attempt)
        .fetch_optional(&mut *conn)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let package_name: Option<MultibuildName> = if row.kind == "package" {
            Some(row.package_name.try_into()?)
        } else {
            None
        };
        let mut policy = policies::load_effective_scopes(
            conn,
            std::iter::once((row.repository_id, package_name.as_ref())),
        )
        .await?;
        let policy = policy.pop().ok_or(BuildError::InvalidInput)?;
        Ok(Some(RetryContext {
            grant: row.resource_grant.0,
            state: RetryState {
                resource_retries: u8::try_from(row.resource_retries)
                    .map_err(|_| BuildError::InvalidInput)?,
            },
            policy,
            arch: row.arch.try_into()?,
            max_attempts: row.max_attempts,
            worker_id: row.worker_id,
            badhosts: row.badhosts.into_iter().collect(),
        }))
    }
}

/// A resource retry spends exactly one allowance from the remaining budget.
pub(super) fn advances_retry(current: RetryState, next: RetryState) -> bool {
    current.resource_retries < MAX_RESOURCE_RETRIES
        && next.resource_retries == current.resource_retries + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_retry_cannot_skip_counts_or_exceed_budget() {
        let state = |resource_retries| RetryState { resource_retries };
        assert!(advances_retry(state(2), state(3)));
        assert!(!advances_retry(state(2), state(2)));
        assert!(!advances_retry(state(1), state(3)));
        assert!(!advances_retry(state(3), state(4)));
    }
}
