//! Atomic preparation completion with a staging-independent replay receipt.

use std::{collections::BTreeMap, num::NonZeroU16};

use serde_json::Value;
use sqlx::{Acquire, PgConnection, PgTransaction};

use super::{
    downloads::{self, DownloadError, VerifiedDownload},
    planning::{self, ResolveCompletion},
    plans::{self, PlanCompletion, PlanError, PlanIndex},
    tasks::{self, TaskError, TaskKind},
};
use crate::{
    build::{
        Target,
        jobs::{CommitStatus, JobLease, ResultFile},
    },
    pool,
};

/// Exact routing and attempt fence for a preparation submission.
#[derive(Debug, Clone, Copy)]
pub struct Destination<'a> {
    /// Repository storage shard receiving the submission.
    pub repo_shard_id: i64,
    /// Composition target obtained from trusted routing.
    pub target: &'a Target,
    /// Exact ordinary build-job attempt and lease.
    pub lease: JobLease,
}

/// Outcome included in the replay identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Completed the assigned preparation.
    Succeeded,
    /// Terminal task failure.
    Failed,
    /// Bad host; retry on another worker when attempts remain.
    BadHost,
}

impl Outcome {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::BadHost => "badhost",
        }
    }
}

/// Exact identity available both before staging access and after verification.
#[derive(Debug, Clone, Copy)]
pub struct Submission<'a> {
    /// Reported outcome.
    pub outcome: Outcome,
    /// Entire declared staging manifest; input order is immaterial.
    pub files: &'a [ResultFile],
    /// Normalized request data outside the manifest that influences completion.
    /// Pass the same value used by preflight; omit it only when the outcome and
    /// manifest fully identify the request.
    pub report: Option<&'a Value>,
}

/// Read-only preflight decision; staging is unnecessary for an exact replay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Precheck {
    /// The lease is live. Verify the files and phase-specific result before writing.
    Pending,
    /// The exact submission already settled this lease.
    AlreadyCommitted,
}

/// Trusted phase result, after validating the submitted files and report.
#[derive(Debug, Clone, Copy)]
pub enum Completion<'a> {
    /// Verified revisions and the corresponding frozen inputs.
    Resolve {
        /// Sanitized resolve receipt.
        output: &'a Value,
        /// Frozen inputs with the resolved revisions.
        input: planning::Input<'a>,
    },
    /// Verified artifact and index from ordinary or review planning.
    Plan {
        /// Verified artifact digest and unit index.
        index: PlanIndex<'a>,
        /// Sanitized plan summary.
        stats: &'a Value,
    },
    /// Verified fetch results.
    Fetch {
        /// Write domain granted by the trusted fetch supervisor.
        domain: i64,
        /// Verified download audit entries.
        downloads: &'a [VerifiedDownload<'a>],
        /// Redacted per-recipe failures.
        failures: &'a BTreeMap<String, String>,
    },
    /// Sanitized terminal failure for the leased phase.
    Failed(&'a Value),
    /// Bad host penalty, with any logs included in the submitted manifest.
    BadHost,
}

impl Completion<'_> {
    const fn outcome(self) -> Outcome {
        match self {
            Self::Resolve { .. } | Self::Plan { .. } | Self::Fetch { .. } => Outcome::Succeeded,
            Self::Failed(_) => Outcome::Failed,
            Self::BadHost => Outcome::BadHost,
        }
    }
}

/// A preparation submission could not be checked or committed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A path appeared more than once in the staging manifest.
    #[error("duplicate preparation result path: {0}")]
    DuplicatePath(String),
    /// The submitted outcome does not describe the verified completion.
    #[error("preparation submission outcome does not match its completion")]
    OutcomeMismatch,
    /// The canonical file manifest could not be encoded.
    #[error(transparent)]
    Manifest(#[from] serde_json::Error),
    /// A lease was fenced or the submission conflicts with an accepted receipt.
    #[error(transparent)]
    Task(#[from] TaskError),
    /// Resolve or plan completion was rejected.
    #[error(transparent)]
    Plan(#[from] PlanError),
    /// Fetch completion was rejected.
    #[error(transparent)]
    Fetch(#[from] DownloadError),
    /// PostgreSQL failed to read or write the receipt.
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// Checks a declared submission without reading files or taking write locks.
///
/// A pending result is not authorization to write: [`complete`] checks the
/// exact route and lease again before doing any phase-specific work.
///
/// # Errors
///
/// Rejects duplicate paths, the wrong route or lease, and conflicting or legacy
/// receipts that cannot establish the submitted manifest and outcome.
pub async fn precheck(
    conn: &mut PgConnection,
    destination: Destination<'_>,
    submission: Submission<'_>,
) -> Result<Precheck, Error> {
    let manifest = canonical_manifest(submission.files)?;
    read_receipt(conn, destination, submission, &manifest, false)
        .await?
        .status()
        .map_err(Error::from)
}

/// Settles a verified preparation and stores its staging receipt atomically.
///
/// Call with a READ COMMITTED transaction. The phase writes, notifications and
/// canonical staging receipt all succeed or roll back to a savepoint together.
/// Do not pre-lock the job or target: resolve and plan must first lock the
/// architecture leader, and fetch must first lock its domain authority.
///
/// # Errors
///
/// Rejects invalid manifests or phase results, wrong routes, stale leadership
/// or leases, and conflicting or legacy receipts.
pub async fn complete(
    tx: &mut PgTransaction<'_>,
    destination: Destination<'_>,
    submission: Submission<'_>,
    completion: Completion<'_>,
) -> Result<CommitStatus, Error> {
    if submission.outcome != completion.outcome() {
        return Err(Error::OutcomeMismatch);
    }
    let manifest = canonical_manifest(submission.files)?;
    let mut savepoint = tx.begin().await?;
    let result = complete_inner(
        &mut savepoint,
        destination,
        submission,
        &manifest,
        completion,
    )
    .await;
    pool::finish(savepoint, result).await
}

async fn complete_inner(
    tx: &mut PgTransaction<'_>,
    destination: Destination<'_>,
    submission: Submission<'_>,
    manifest: &Value,
    completion: Completion<'_>,
) -> Result<CommitStatus, Error> {
    let Destination {
        repo_shard_id,
        target,
        lease,
    } = destination;
    let route = tasks::locate_preparation(tx, lease)
        .await?
        .filter(|route| route.repo_shard_id == repo_shard_id && &route.task.target == target)
        .ok_or(TaskError::LeaseLost)?;
    if route.committed {
        let receipt = read_receipt(tx, destination, submission, manifest, false).await?;
        return match receipt.status()? {
            Precheck::AlreadyCommitted => Ok(CommitStatus::AlreadyCommitted),
            Precheck::Pending => Err(TaskError::LeaseLost.into()),
        };
    }
    let kind = route.task.kind;
    let (epoch, domain_authorized) = match (kind, completion) {
        (_, Completion::BadHost) | (TaskKind::Fetch, Completion::Failed(_)) => (None, true),
        (TaskKind::Resolve, Completion::Resolve { .. } | Completion::Failed(_))
        | (TaskKind::Plan, Completion::Plan { .. } | Completion::Failed(_)) => {
            (Some(tasks::completion_epoch(tx, target).await?), true)
        }
        (TaskKind::Fetch, Completion::Fetch { domain, .. }) => (
            None,
            downloads::lock_domain(tx, target).await? == Some(domain),
        ),
        _ => return Err(TaskError::InvalidKind.into()),
    };
    plans::lock_target(tx, target).await?;
    // In addition to taking the row lock, this rechecks expiry after waiting.
    let locked = tasks::lock_for_target(tx, target, lease).await?;
    let receipt = read_receipt(tx, destination, submission, manifest, true).await?;
    if receipt.status()? == Precheck::AlreadyCommitted {
        return Ok(CommitStatus::AlreadyCommitted);
    }
    if !domain_authorized {
        // No authority row may have been locked. Do not attempt to obtain it
        // inside complete_fetch now that the target and job are locked.
        return Err(DownloadError::Scope.into());
    }
    let digest = receipt.digest.ok_or(TaskError::InvalidStoredValue)?;

    let status = match (kind, completion) {
        (_, Completion::BadHost) => tasks::bad_host(tx, repo_shard_id, lease).await?,
        (
            TaskKind::Fetch,
            Completion::Fetch {
                domain,
                downloads,
                failures,
            },
        ) => {
            downloads::complete_fetch(tx, lease, domain, downloads, failures).await?;
            CommitStatus::Accepted
        }
        (TaskKind::Fetch, Completion::Failed(output)) => {
            tasks::complete(tx, lease, tasks::Completion::Failed(output)).await?;
            CommitStatus::Accepted
        }
        (TaskKind::Resolve, completion) => {
            let completion = match completion {
                Completion::Resolve { output, input } => {
                    ResolveCompletion::Resolved { output, input }
                }
                Completion::Failed(output) => ResolveCompletion::Failed(output),
                _ => return Err(TaskError::InvalidKind.into()),
            };
            planning::complete_resolve(
                tx,
                epoch.as_ref().ok_or(TaskError::InvalidStoredValue)?,
                target,
                lease,
                completion,
                u16::try_from(locked.max_attempts)
                    .ok()
                    .and_then(NonZeroU16::new)
                    .ok_or(TaskError::InvalidStoredValue)?,
            )
            .await?;
            CommitStatus::Accepted
        }
        (TaskKind::Plan, completion) => {
            let completion = match completion {
                Completion::Plan { index, stats } => PlanCompletion::Planned { index, stats },
                Completion::Failed(output) => PlanCompletion::Failed(output),
                _ => return Err(TaskError::InvalidKind.into()),
            };
            plans::complete_and_ingest(
                tx,
                epoch.as_ref().ok_or(TaskError::InvalidStoredValue)?,
                target,
                lease,
                completion,
            )
            .await?;
            CommitStatus::Accepted
        }
        _ => return Err(TaskError::InvalidKind.into()),
    };

    let (id, attempt, lease_id) = tasks::token(lease)?;
    let updated = sqlx::query(
        "UPDATE build_jobs SET manifest = $4, manifest_digest = $5
         WHERE id = $1 AND attempt = $2 AND committed_lease_id = $3
           AND kind = 'yocto_prepare' AND repo_shard_id = $6
           AND repository_id = $7 AND arch = $8",
    )
    .bind(id)
    .bind(attempt)
    .bind(lease_id)
    .bind(manifest)
    .bind(digest)
    .bind(repo_shard_id)
    .bind(target.repository_id)
    .bind(target.arch.as_str())
    .execute(&mut **tx)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(TaskError::LeaseLost.into());
    }
    Ok(status)
}

#[derive(sqlx::FromRow)]
struct Receipt {
    digest: Option<Vec<u8>>,
    matches: Option<bool>,
}

impl Receipt {
    fn status(&self) -> Result<Precheck, TaskError> {
        match self.matches {
            None => Ok(Precheck::Pending),
            Some(true) => Ok(Precheck::AlreadyCommitted),
            Some(false) => Err(TaskError::Conflict),
        }
    }
}

async fn read_receipt(
    conn: &mut PgConnection,
    destination: Destination<'_>,
    submission: Submission<'_>,
    manifest: &Value,
    settling: bool,
) -> Result<Receipt, Error> {
    let (id, attempt, lease_id) = tasks::token(destination.lease)?;
    // A versioned fingerprint separates these receipts from legacy digests
    // that covered phase output or the BADHOST sentinel, not staged files.
    sqlx::query_as(
        "WITH receipt AS MATERIALIZED (
             SELECT j.manifest, j.manifest_digest, (j.committed_lease_id = $3) IS TRUE AS replay
             FROM build_jobs j JOIN yocto_preparations q ON q.job_id = j.id
             WHERE j.id = $1 AND j.attempt = $2 AND j.kind = 'yocto_prepare'
               AND j.repo_shard_id = $4 AND j.repository_id = $5 AND j.arch = $6
               AND q.repository_id = $5 AND q.arch = $6
               AND (j.committed_lease_id = $3 OR
                    (j.lease_id = $3 AND j.state IN ('dispatched', 'building')
                     AND j.lease_expires_at > clock_timestamp()
                     AND (j.cancel_mode IS NULL OR (j.cancel_mode = 'badhost' AND $8 = 'badhost'))))
         ), fingerprint AS MATERIALIZED (
             SELECT *, CASE WHEN replay OR $10 THEN sha256(convert_to(jsonb_build_array(
                 'ubs.yocto_prepare.staging.v1'::text, $8::text, $7::jsonb,
                 CASE WHEN $9::jsonb IS NULL THEN '[]'::jsonb ELSE jsonb_build_array($9::jsonb) END
             )::text, 'UTF8')) END AS digest
             FROM receipt
         )
         SELECT digest, CASE WHEN replay THEN
             (manifest = $7 AND manifest_digest = digest) IS TRUE
         END AS matches FROM fingerprint",
    )
    .bind(id)
    .bind(attempt)
    .bind(lease_id)
    .bind(destination.repo_shard_id)
    .bind(destination.target.repository_id)
    .bind(destination.target.arch.as_str())
    .bind(manifest)
    .bind(submission.outcome.as_str())
    .bind(submission.report)
    .bind(settling)
    .fetch_optional(conn)
    .await?
    .ok_or(Error::Task(TaskError::LeaseLost))
}

fn canonical_manifest(files: &[ResultFile]) -> Result<Value, Error> {
    if files.is_sorted_by(|left, right| left.name < right.name) {
        return Ok(serde_json::to_value(files)?);
    }
    let mut ordered: Vec<_> = files.iter().collect();
    ordered.sort_unstable_by(|left, right| left.name.cmp(&right.name));
    if let Some(pair) = ordered.windows(2).find(|pair| pair[0].name == pair[1].name) {
        return Err(Error::DuplicatePath(pair[0].name.clone()));
    }
    Ok(serde_json::to_value(ordered)?)
}
