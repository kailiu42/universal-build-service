//! Lease-fenced build-stage cache access and atomic hash/PR submissions.

use std::collections::BTreeSet;

use serde::Serialize;
use serde_json::Value;
use sqlx::types::Json;
use sqlx::{Acquire as _, PgConnection, PgTransaction};

use super::{hashequiv, pr};
use crate::advisory;
use crate::build::jobs::JobLease;
use crate::pool;

/// Cache access granted by the caller based on trusted build configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildCacheMode {
    /// Read the cache and commit hash evidence, but do not allocate package revisions.
    HashOnly,
    /// Hold exclusive feed access in the write domain from the first read through commit.
    Feed,
}

/// The kind of cache object authorized by a particular preparation or build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CachePublishStage {
    /// A verified plan or its attribution artifacts.
    Plan,
    /// A verified download object.
    Fetch,
    /// A verified shared-state object.
    Build,
}

impl CachePublishStage {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Fetch => "fetch",
            Self::Build => "build",
        }
    }
}

/// Hash evidence to apply in the domain, in worker observation order.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HashChange<'a> {
    /// Propose a task equivalence without reporting an output.
    Equivalence {
        /// BitBake signature method.
        method: &'a str,
        /// Task signature before equivalence.
        taskhash: &'a str,
        /// Proposed equivalent signature.
        unihash: &'a str,
    },
    /// Report a task's output and propose its equivalence.
    Output {
        /// BitBake signature method.
        method: &'a str,
        /// Task signature before equivalence.
        taskhash: &'a str,
        /// Signature of the produced output.
        outhash: &'a str,
        /// Proposed equivalent signature if the output is new.
        unihash: &'a str,
        /// Optional provenance of the report.
        source: Option<&'a Value>,
    },
}

/// A package checksum and its local revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PrRevision<'a> {
    /// Package checksum.
    pub checksum: &'a str,
    /// Revision assigned within this package series.
    pub value: i64,
}

/// A compare-and-append step in a package revision series.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct PrChange<'a> {
    /// Package version.
    pub version: &'a str,
    /// Package architecture.
    pub pkgarch: &'a str,
    /// Expected current local entry, after earlier steps in the same series.
    pub expected: Option<PrRevision<'a>>,
    /// Next entry, or `None` to validate a read without allocating a revision.
    pub append: Option<PrRevision<'a>>,
}

/// Ordered observations and writes from one build assignment.
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct BuildCacheDelta<'a> {
    /// Local hash evidence; existing equivalences and canonical outputs win.
    pub hashes: &'a [HashChange<'a>],
    /// Feed PR observations and appends; include observations that reused current revisions.
    pub pr: &'a [PrChange<'a>],
}

/// Successful cache submission disposition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheCommitStatus {
    /// The delta was applied.
    Accepted,
    /// The identical delta was previously applied for this lease.
    AlreadyCommitted,
}

/// Failure to authorize cache access or commit a cache delta.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum CacheCommitError {
    /// The exact lease is not an active, uncancelled build in the requested write domain.
    #[error("Yocto build cache lease fenced")]
    Fenced,
    /// A different feed build owns the domain, or its lease is currently changing.
    #[error("Yocto feed cache already reserved in this domain")]
    FeedBusy,
    /// This lease did not reserve the feed cache before attempting to commit.
    #[error("Yocto feed cache was not reserved by this lease")]
    FeedNotStarted,
    /// The lease already committed, or tried to replay with different content.
    #[error("Yocto build cache was already committed by this lease")]
    Conflict,
    /// Stored package revisions no longer match the build's observations.
    #[error("Yocto package revision changed since the build read it")]
    PrChanged,
    /// A proposed change is inconsistent with the mode or the PR sequence.
    #[error("invalid Yocto build cache delta")]
    InvalidDelta,
    /// Fresh snapshots after waiting on locks require READ COMMITTED.
    #[error("Yocto build cache requires a read committed transaction")]
    RequiresReadCommitted,
    /// Failed to apply hash evidence.
    #[error(transparent)]
    Hash(#[from] hashequiv::ReportError),
    /// PostgreSQL could not authorize access or persist the delta.
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// Fences the final publication of an already staged and verified object.
///
/// Call after streaming and after acquiring any publication queue or bucket
/// lock, immediately before linking the object. The task that performs the
/// link must own the transaction until the link returns, even on client
/// disconnect. The caller still validates the key, digest and token claims.
///
/// # Errors
///
/// Rejects stale or cancelled leases and mismatched phase or write domain.
pub async fn authorize_cache_publish(
    tx: &mut PgTransaction<'_>,
    lease: JobLease,
    domain_id: i64,
    stage: CachePublishStage,
) -> Result<time::OffsetDateTime, CacheCommitError> {
    let (job, _) = lock_scope(tx, lease, domain_id, stage).await?;
    active_deadline(tx, job).await
}

/// Authorizes a build-stage cache read and, for feeds, claims the write domain.
///
/// Call this before the first cache read of a feed build, then commit the
/// short transaction before the build proceeds. The feed reservation remains
/// until the cache commit or until another build reclaims it after lease loss.
/// For later reads call again in the transaction that reads the cache.
///
/// # Errors
///
/// Rejects inactive or out-of-domain leases, a lease that already committed,
/// and feed access while another live feed lease owns the domain.
pub async fn begin_build_cache(
    tx: &mut PgTransaction<'_>,
    lease: JobLease,
    domain_id: i64,
    mode: BuildCacheMode,
) -> Result<(), CacheCommitError> {
    let mut savepoint = tx.begin().await?;
    let result = async {
        let job = lock_build(&mut savepoint, lease, domain_id, mode).await?;
        authorize_read(&mut savepoint, job, domain_id, mode).await?;
        ensure_live(&mut savepoint, job).await
    }
    .await;
    pool::finish(savepoint, result).await
}

/// Reads a local PR series for an active feed lease, claiming access if needed.
///
/// Commit the short transaction before using the observation in the build.
/// This API does not allocate a revision or consult ancestor domains.
///
/// # Errors
///
/// Returns the authorization errors of [`begin_build_cache`] or a database error.
pub async fn read_build_pr(
    tx: &mut PgTransaction<'_>,
    lease: JobLease,
    domain_id: i64,
    version: &str,
    pkgarch: &str,
) -> Result<Option<(String, i64)>, CacheCommitError> {
    let mut savepoint = tx.begin().await?;
    let result = async {
        let job = lock_build(&mut savepoint, lease, domain_id, BuildCacheMode::Feed).await?;
        authorize_read(&mut savepoint, job, domain_id, BuildCacheMode::Feed).await?;
        let current = pr::current_pr(&mut savepoint, domain_id, version, pkgarch).await?;
        ensure_live(&mut savepoint, job).await?;
        Ok(current)
    }
    .await;
    pool::finish(savepoint, result).await
}

/// Applies one lease's hash and PR delta, with no lasting effects on error.
///
/// Feed commits require the reservation obtained before reading. Identical
/// content can be replayed while the exact lease remains active; changed
/// content conflicts. The caller must commit the transaction to publish the
/// delta and release feed occupancy. Only publish feed outputs after success.
///
/// # Errors
///
/// Rejects invalid leases, missing reservations, conflicting replays, and
/// invalid or stale PR steps. Requires READ COMMITTED.
pub async fn commit_build_cache(
    tx: &mut PgTransaction<'_>,
    lease: JobLease,
    domain_id: i64,
    mode: BuildCacheMode,
    delta: BuildCacheDelta<'_>,
) -> Result<CacheCommitStatus, CacheCommitError> {
    let mut savepoint = tx.begin().await?;
    let result = commit_delta(&mut savepoint, lease, domain_id, mode, delta).await;
    pool::finish(savepoint, result).await
}

type BuildKey = (i64, i32, i64);

async fn lock_build(
    tx: &mut PgTransaction<'_>,
    lease: JobLease,
    domain_id: i64,
    mode: BuildCacheMode,
) -> Result<BuildKey, CacheCommitError> {
    let (job, feed) = lock_scope(tx, lease, domain_id, CachePublishStage::Build).await?;
    ensure_live(tx, job).await?;
    if feed != (mode == BuildCacheMode::Feed) {
        return Err(CacheCommitError::InvalidDelta);
    }
    Ok(job)
}

async fn lock_scope(
    tx: &mut PgTransaction<'_>,
    lease: JobLease,
    domain_id: i64,
    stage: CachePublishStage,
) -> Result<(BuildKey, bool), CacheCommitError> {
    let id = lease.job.id.get();
    let attempt = i32::try_from(lease.job.attempt.get()).map_err(|_| CacheCommitError::Fenced)?;
    let lease_id = i64::try_from(lease.lease_id.get()).map_err(|_| CacheCommitError::Fenced)?;
    if id <= 0 || attempt == 0 || lease_id == 0 || domain_id <= 0 {
        return Err(CacheCommitError::Fenced);
    }
    let read_committed: bool =
        sqlx::query_scalar("SELECT current_setting('transaction_isolation') = 'read committed'")
            .fetch_one(&mut **tx)
            .await?;
    if !read_committed {
        return Err(CacheCommitError::RequiresReadCommitted);
    }

    // Project metadata locks the project before changing the domain or
    // removing repositories (which cascades to jobs). Match that order.
    let project: i64 = sqlx::query_scalar(
        "SELECT p.id FROM build_jobs j JOIN repositories r ON r.id = j.repository_id
         JOIN projects p ON p.id = r.project_id
         WHERE j.id = $1 AND p.deleted_at IS NULL FOR SHARE OF p",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(CacheCommitError::Fenced)?;

    sqlx::query_scalar::<_, i64>(
        "SELECT project_id FROM yocto_projects
         WHERE project_id = $1 AND role = 'composition' AND domain_id = $2 FOR SHARE",
    )
    .bind(project)
    .bind(domain_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(CacheCommitError::Fenced)?;

    let feed = sqlx::query_scalar::<_, bool>(
        "SELECT COALESCE(j.task_spec #> '{execution,feed_enabled}' = 'true'::jsonb, false)
         FROM build_jobs j JOIN repositories r ON r.id = j.repository_id
         WHERE j.id = $1 AND j.attempt = $2 AND j.lease_id = $3 AND r.project_id = $4
           AND j.state IN ('dispatched', 'building') AND j.cancel_requested_at IS NULL
           AND (CASE WHEN $6 = 'build'
                     THEN j.kind = 'yocto_build'
                          AND j.task_spec #> '{execution,domain_chain,0}' = to_jsonb($5::bigint)
                     ELSE j.kind = 'yocto_prepare'
                          AND j.task_spec -> 'domain_id' = to_jsonb($5::bigint)
                          AND EXISTS (SELECT FROM yocto_preparations q
                                      WHERE q.job_id = j.id AND q.kind = $6 AND q.state IS NULL)
                END)
         FOR UPDATE OF j",
    )
    .bind(id)
    .bind(attempt)
    .bind(lease_id)
    .bind(project)
    .bind(domain_id)
    .bind(stage.as_str())
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(CacheCommitError::Fenced)?;
    let job = (id, attempt, lease_id);
    Ok((job, feed))
}

async fn ensure_live(conn: &mut PgConnection, job: BuildKey) -> Result<(), CacheCommitError> {
    active_deadline(conn, job).await.map(|_| ())
}

async fn active_deadline(
    conn: &mut PgConnection,
    (id, attempt, lease): BuildKey,
) -> Result<time::OffsetDateTime, CacheCommitError> {
    sqlx::query_scalar(
        "SELECT lease_expires_at FROM build_jobs
         WHERE id = $1 AND attempt = $2 AND lease_id = $3
           AND lease_expires_at > clock_timestamp()",
    )
    .bind(id)
    .bind(attempt)
    .bind(lease)
    .fetch_optional(conn)
    .await?
    .ok_or(CacheCommitError::Fenced)
}

async fn lock_domain(tx: &mut PgTransaction<'_>, domain_id: i64) -> Result<(), sqlx::Error> {
    // Serialize short batch commits in the same domain, including their hash
    // binding locks. This is separate from the dispatch and durable feed gates.
    advisory::xact_lock(tx, "yocto-build-cache", &domain_id.to_string()).await
}

async fn feed_owner(
    conn: &mut PgConnection,
    domain_id: i64,
) -> Result<Option<BuildKey>, sqlx::Error> {
    sqlx::query_as(
        "SELECT job_id, attempt, lease_id FROM yocto_feed_cache_owners WHERE domain_id = $1",
    )
    .bind(domain_id)
    .fetch_optional(conn)
    .await
}

async fn authorize_read(
    tx: &mut PgTransaction<'_>,
    job: BuildKey,
    domain_id: i64,
    mode: BuildCacheMode,
) -> Result<(), CacheCommitError> {
    if receipt(tx, job).await?.is_some() {
        return Err(CacheCommitError::Conflict);
    }
    if mode == BuildCacheMode::HashOnly {
        return Ok(());
    }

    lock_domain(tx, domain_id).await?;
    if let Some(owner) = feed_owner(tx, domain_id).await? {
        if owner == job {
            return Ok(());
        }
        if still_occupies_domain(tx, owner).await? {
            return Err(CacheCommitError::FeedBusy);
        }
    }

    let (id, attempt, lease) = job;
    sqlx::query(
        "INSERT INTO yocto_feed_cache_owners (domain_id, job_id, attempt, lease_id)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (domain_id) DO UPDATE
         SET job_id = EXCLUDED.job_id, attempt = EXCLUDED.attempt, lease_id = EXCLUDED.lease_id",
    )
    .bind(domain_id)
    .bind(id)
    .bind(attempt)
    .bind(lease)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn still_occupies_domain(
    conn: &mut PgConnection,
    (id, attempt, lease): BuildKey,
) -> Result<bool, sqlx::Error> {
    // A plain snapshot could see the pre-renewal expiry while a valid
    // renewal is in flight. Never wait on another owner while holding the
    // domain gate: a build must take its own job lock before taking the gate.
    sqlx::query_scalar(
        "WITH owner AS MATERIALIZED (
             SELECT kind, attempt, lease_id, state, cancel_mode, lease_expires_at
             FROM build_jobs WHERE id = $1 FOR SHARE SKIP LOCKED
         )
         SELECT COALESCE(
             (SELECT kind = 'yocto_build' AND attempt = $2
                     AND lease_id IS NOT DISTINCT FROM $3
                     AND state IN ('dispatched', 'building') AND cancel_mode IS NULL
                     AND lease_expires_at > clock_timestamp() FROM owner),
             EXISTS (SELECT FROM build_jobs WHERE id = $1)
         )",
    )
    .bind(id)
    .bind(attempt)
    .bind(lease)
    .fetch_one(conn)
    .await
}

async fn receipt(
    conn: &mut PgConnection,
    (id, attempt, lease): BuildKey,
) -> Result<Option<Vec<u8>>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT digest FROM yocto_build_cache_commits
         WHERE job_id = $1 AND attempt = $2 AND lease_id = $3",
    )
    .bind(id)
    .bind(attempt)
    .bind(lease)
    .fetch_optional(conn)
    .await
}

async fn commit_delta(
    tx: &mut PgTransaction<'_>,
    lease: JobLease,
    domain_id: i64,
    mode: BuildCacheMode,
    delta: BuildCacheDelta<'_>,
) -> Result<CacheCommitStatus, CacheCommitError> {
    let job = lock_build(tx, lease, domain_id, mode).await?;
    let is_feed = mode == BuildCacheMode::Feed;
    let digest: Vec<u8> = sqlx::query_scalar(
        "SELECT sha256(convert_to(jsonb_build_array(
             'ubs.yocto_build_cache.v1'::text, $1::bigint, $2::boolean, $3::jsonb
         )::text, 'UTF8'))",
    )
    .bind(domain_id)
    .bind(is_feed)
    .bind(Json(&delta))
    .fetch_one(&mut **tx)
    .await?;
    if let Some(previous) = receipt(tx, job).await? {
        ensure_live(tx, job).await?;
        return if previous == digest {
            Ok(CacheCommitStatus::AlreadyCommitted)
        } else {
            Err(CacheCommitError::Conflict)
        };
    }

    lock_domain(tx, domain_id).await?;
    ensure_live(tx, job).await?;
    let owns_feed = feed_owner(tx, domain_id).await? == Some(job);
    if is_feed && !owns_feed {
        return Err(CacheCommitError::FeedNotStarted);
    }
    if !is_feed && (owns_feed || !delta.pr.is_empty()) {
        return Err(CacheCommitError::InvalidDelta);
    }

    apply_pr(tx, domain_id, delta.pr).await?;
    for change in delta.hashes {
        match *change {
            HashChange::Equivalence {
                method,
                taskhash,
                unihash,
            } => {
                hashequiv::report_equiv(tx, domain_id, method, taskhash, unihash).await?;
            }
            HashChange::Output {
                method,
                taskhash,
                outhash,
                unihash,
                source,
            } => {
                hashequiv::report(
                    tx,
                    domain_id,
                    hashequiv::OutputReport {
                        method,
                        taskhash,
                        outhash,
                        unihash,
                        source,
                    },
                )
                .await?;
            }
        }
    }
    let (id, attempt, lease) = job;
    sqlx::query(
        "INSERT INTO yocto_build_cache_commits (job_id, attempt, lease_id, digest)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(id)
    .bind(attempt)
    .bind(lease)
    .bind(digest)
    .execute(&mut **tx)
    .await?;
    if is_feed {
        sqlx::query("DELETE FROM yocto_feed_cache_owners WHERE domain_id = $1")
            .bind(domain_id)
            .execute(&mut **tx)
            .await?;
    }
    ensure_live(tx, job).await?;
    Ok(CacheCommitStatus::Accepted)
}

async fn apply_pr(
    tx: &mut PgTransaction<'_>,
    domain_id: i64,
    changes: &[PrChange<'_>],
) -> Result<(), CacheCommitError> {
    // Coordinate with legacy live PR allocators, even though feed builds
    // already exclude each other from the first read through this commit.
    let series: BTreeSet<_> = changes
        .iter()
        .map(|change| (change.version, change.pkgarch))
        .collect();
    for (version, pkgarch) in series {
        pr::lock_series(tx, domain_id, version, pkgarch).await?;
    }
    for change in changes {
        let current = pr::current_pr(tx, domain_id, change.version, change.pkgarch).await?;
        let actual = current.as_ref().map(|(checksum, value)| PrRevision {
            checksum,
            value: *value,
        });
        if actual != change.expected {
            return Err(CacheCommitError::PrChanged);
        }
        if let Some(next) = change.append {
            let next_value = match actual {
                Some(previous) if previous.checksum == next.checksum => None,
                Some(previous) => previous.value.checked_add(1),
                None => Some(0),
            };
            if next_value != Some(next.value) {
                return Err(CacheCommitError::InvalidDelta);
            }
            pr::append_pr(
                tx,
                domain_id,
                change.version,
                change.pkgarch,
                next.checksum,
                next.value,
            )
            .await?;
        }
    }
    Ok(())
}
