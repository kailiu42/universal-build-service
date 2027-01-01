use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderValue, StatusCode, header::RETRY_AFTER},
    response::{IntoResponse, Response},
};
use sqlx::{PgPool, PgTransaction};
use ubs_bbserv::{LookupError, ReadMappings};
use ubs_db::{
    build::jobs::{JobLease, PgBuildJobs, YoctoBuildJob},
    yocto::{
        cache_commit::{
            self, BuildCacheDelta, BuildCacheMode, CacheCommitError, CachePublishStage, HashChange,
            PrChange, PrRevision,
        },
        tasks::{self, TaskError, TaskKind},
    },
};
use ubs_model::yocto::YoctoInputKind;
use ubs_proto::capability::StorageAccess;
use ubs_storage_client::{
    cache::{
        AttributionKind, CacheClass, CacheCommitStatus, CacheDelta, CacheHashChange, CacheKey,
        CachePrRevision, CacheQuery, CacheQueryResult, MAX_CACHE_TASKS,
    },
    server::{
        auth::{AuthError, WorkerCaller},
        response::ApiError,
    },
};

use crate::routes::CacheState;

pub(super) const MAX_DELTA_BYTES: usize = 32 * 1024 * 1024;

pub(super) async fn query(
    State(state): State<CacheState>,
    caller: WorkerCaller,
    Path(domain): Path<i64>,
    Json(query): Json<CacheQuery>,
) -> Result<Json<CacheQueryResult>, Response> {
    let lease = authorize(&caller, domain, false)?;
    validate_query(&query)?;
    let pool = &state.pool;
    let result = match query {
        CacheQuery::Begin => {
            let mut tx = pool.begin().await.map_err(unavailable)?;
            let mode = build_mode(&mut tx, lease, domain, &caller).await?;
            cache_commit::begin_build_cache(&mut tx, lease, domain, mode)
                .await
                .map_err(commit_error)?;
            tx.commit().await.map_err(unavailable)?;
            CacheQueryResult::Begun
        }
        CacheQuery::Pr { version, pkgarch } => {
            let mut tx = pool.begin().await.map_err(unavailable)?;
            if build_mode(&mut tx, lease, domain, &caller).await? != BuildCacheMode::Feed {
                return Err(AuthError::Forbidden.into_response());
            }
            let revision = cache_commit::read_build_pr(&mut tx, lease, domain, &version, &pkgarch)
                .await
                .map_err(commit_error)?;
            tx.commit().await.map_err(unavailable)?;
            CacheQueryResult::Pr(
                revision.map(|(checksum, value)| CachePrRevision { checksum, value }),
            )
        }
        hash_query => {
            // The recursive lookup must share the ancestry snapshot. The DB lease
            // fence uses READ COMMITTED; run it separately before releasing any data.
            let result = lookup(pool, &caller, domain, hash_query).await?;
            let mut tx = pool.begin().await.map_err(unavailable)?;
            match PgBuildJobs
                .yocto_job(&mut tx, lease.job.id)
                .await
                .map_err(unavailable)?
            {
                Some(job) => {
                    let mode = mode(&job, lease, domain, &caller)?;
                    cache_commit::begin_build_cache(&mut tx, lease, domain, mode)
                        .await
                        .map_err(commit_error)?;
                }
                None => {
                    let task = tasks::lock_lease(&mut tx, lease)
                        .await
                        .map_err(prep_error)?;
                    if task.kind != TaskKind::Plan || task.write_domain != Some(domain) {
                        return Err(AuthError::Forbidden.into_response());
                    }
                }
            }
            tx.commit().await.map_err(unavailable)?;
            result
        }
    };
    Ok(Json(result))
}

async fn lookup(
    pool: &PgPool,
    caller: &WorkerCaller,
    domain: i64,
    query: CacheQuery,
) -> Result<CacheQueryResult, Response> {
    let mut mappings = ReadMappings::begin(pool, domain, |domain| {
        caller
            .0
            .authorize(&StorageAccess::ReadCache { domain })
            .is_ok()
    })
    .await
    .map_err(lookup_error)?;
    let result = match query {
        CacheQuery::Task { method, taskhash } => CacheQueryResult::Task(
            mappings
                .task(&method, &taskhash)
                .await
                .map_err(lookup_error)?,
        ),
        CacheQuery::Tasks(keys) => {
            let mut found = Vec::with_capacity(keys.len());
            for key in &keys {
                found.push(
                    mappings
                        .task(&key.method, &key.taskhash)
                        .await
                        .map_err(lookup_error)?,
                );
            }
            CacheQueryResult::Tasks(found)
        }
        CacheQuery::Output { method, outhash } => CacheQueryResult::Output(
            mappings
                .output(&method, &outhash)
                .await
                .map_err(lookup_error)?,
        ),
        CacheQuery::Begin | CacheQuery::Pr { .. } => return Err(invalid()),
    };
    mappings.finish().await.map_err(lookup_error)?;
    Ok(result)
}

pub(super) async fn commit(
    State(state): State<CacheState>,
    caller: WorkerCaller,
    Path(domain): Path<i64>,
    Json(delta): Json<CacheDelta>,
) -> Result<Json<CacheCommitStatus>, Response> {
    let lease = authorize(&caller, domain, true)?;
    validate_delta(&delta)?;
    let hashes: Vec<_> = delta.hashes.iter().map(borrow_hash).collect();
    let pr: Vec<_> = delta
        .pr
        .iter()
        .map(|change| PrChange {
            version: &change.version,
            pkgarch: &change.pkgarch,
            expected: change.expected.as_ref().map(borrow_revision),
            append: change.append.as_ref().map(borrow_revision),
        })
        .collect();
    let mut tx = state.pool.begin().await.map_err(unavailable)?;
    let mode = build_mode(&mut tx, lease, domain, &caller).await?;
    let status = cache_commit::commit_build_cache(
        &mut tx,
        lease,
        domain,
        mode,
        BuildCacheDelta {
            hashes: &hashes,
            pr: &pr,
        },
    )
    .await
    .map_err(commit_error)?;
    tx.commit().await.map_err(unavailable)?;
    Ok(Json(match status {
        cache_commit::CacheCommitStatus::Accepted => CacheCommitStatus::Accepted,
        cache_commit::CacheCommitStatus::AlreadyCommitted => CacheCommitStatus::AlreadyCommitted,
    }))
}

pub(super) async fn authorize_artifact_read(
    pool: &PgPool,
    caller: &WorkerCaller,
    key: &CacheKey,
) -> Result<(), Response> {
    let lease = authorize(caller, key.domain(), false)?;
    let mut tx = pool.begin().await.map_err(unavailable)?;
    if let Some(job) = PgBuildJobs
        .yocto_job(&mut tx, lease.job.id)
        .await
        .map_err(unavailable)?
    {
        if key.class() != CacheClass::Plan
            || !job.task_spec.inputs.iter().any(|input| {
                input.kind == YoctoInputKind::Plan
                    && input.domain == key.domain()
                    && input.path == key.path().as_str()
            })
        {
            return Err(AuthError::Forbidden.into_response());
        }
        let domain = job
            .task_spec
            .execution
            .as_ref()
            .and_then(|execution| execution.domain_chain.first().copied())
            .ok_or_else(fenced)?;
        cache_commit::authorize_cache_publish(&mut tx, lease, domain, CachePublishStage::Build)
            .await
            .map_err(commit_error)?;
    } else {
        let task = tasks::lock_lease(&mut tx, lease)
            .await
            .map_err(prep_error)?;
        if task.write_domain != Some(key.domain())
            || !matches!(
                (task.kind, key.class()),
                (TaskKind::Fetch | TaskKind::Plan, CacheClass::Plan)
                    | (TaskKind::Plan, CacheClass::Attribution)
            )
        {
            return Err(AuthError::Forbidden.into_response());
        }
        let assignment = tasks::assignment(&mut tx, lease)
            .await
            .map_err(prep_error)?
            .ok_or_else(fenced)?;
        let allowed = assignment
            .baseline
            .is_some_and(|baseline| match key.class() {
                CacheClass::Plan => {
                    key.path().as_str().strip_suffix(".json.zst")
                        == Some(baseline.blob_sha256.as_str())
                }
                CacheClass::Attribution => baseline.sigdata_sha256.is_some_and(|sigdata| {
                    CacheKey::attribution(
                        key.domain(),
                        &baseline.blob_sha256,
                        AttributionKind::Sigdata,
                        &sigdata,
                    )
                    .is_ok_and(|assigned| assigned == *key)
                }),
                CacheClass::Download | CacheClass::Sstate => false,
            });
        if !allowed {
            return Err(AuthError::Forbidden.into_response());
        }
    }
    tx.commit().await.map_err(unavailable)
}

pub(super) fn authorize(
    caller: &WorkerCaller,
    domain: i64,
    write: bool,
) -> Result<JobLease, Response> {
    if domain <= 0 {
        return Err(invalid());
    }
    let grant = if write {
        StorageAccess::WriteCache { domain }
    } else {
        StorageAccess::ReadCache { domain }
    };
    caller
        .0
        .authorize(&grant)
        .map_err(|_| AuthError::Forbidden.into_response())?;
    let (job, attempt, lease) = caller.0.lease();
    JobLease::from_wire(job, attempt, lease).map_err(|_| fenced())
}

async fn build_mode(
    tx: &mut PgTransaction<'_>,
    lease: JobLease,
    domain: i64,
    caller: &WorkerCaller,
) -> Result<BuildCacheMode, Response> {
    let job = PgBuildJobs
        .yocto_job(tx, lease.job.id)
        .await
        .map_err(unavailable)?
        .ok_or_else(fenced)?;
    mode(&job, lease, domain, caller)
}

fn mode(
    job: &YoctoBuildJob,
    lease: JobLease,
    domain: i64,
    caller: &WorkerCaller,
) -> Result<BuildCacheMode, Response> {
    let execution = job.task_spec.execution.as_ref().ok_or_else(fenced)?;
    if job.job != lease.job
        || job.lease_id != Some(lease.lease_id)
        || execution.domain_chain.first() != Some(&domain)
    {
        return Err(fenced());
    }
    if !execution.feed_enabled {
        return Ok(BuildCacheMode::HashOnly);
    }
    caller
        .0
        .authorize(&StorageAccess::WriteCache { domain })
        .map_err(|_| AuthError::Forbidden.into_response())?;
    Ok(BuildCacheMode::Feed)
}

fn borrow_hash(change: &CacheHashChange) -> HashChange<'_> {
    match change {
        CacheHashChange::Equivalence {
            method,
            taskhash,
            unihash,
        } => HashChange::Equivalence {
            method,
            taskhash,
            unihash,
        },
        CacheHashChange::Output {
            method,
            taskhash,
            outhash,
            unihash,
            source,
        } => HashChange::Output {
            method,
            taskhash,
            outhash,
            unihash,
            source: source.as_ref(),
        },
    }
}

fn borrow_revision(revision: &CachePrRevision) -> PrRevision<'_> {
    PrRevision {
        checksum: &revision.checksum,
        value: revision.value,
    }
}

fn token(value: &str) -> bool {
    !value.is_empty() && value.len() <= 255 && value.bytes().all(|byte| byte.is_ascii_graphic())
}

fn validate_query(query: &CacheQuery) -> Result<(), Response> {
    let valid = match query {
        CacheQuery::Begin => true,
        CacheQuery::Task { method, taskhash } => token(method) && token(taskhash),
        CacheQuery::Tasks(keys) => {
            keys.len() <= MAX_CACHE_TASKS
                && keys
                    .iter()
                    .all(|key| token(&key.method) && token(&key.taskhash))
        }
        CacheQuery::Output { method, outhash } => token(method) && token(outhash),
        CacheQuery::Pr { version, pkgarch } => token(version) && token(pkgarch),
    };
    valid.then_some(()).ok_or_else(invalid)
}

fn validate_delta(delta: &CacheDelta) -> Result<(), Response> {
    let hashes_valid = delta.hashes.iter().all(|change| match change {
        CacheHashChange::Equivalence {
            method,
            taskhash,
            unihash,
        } => token(method) && token(taskhash) && token(unihash),
        CacheHashChange::Output {
            method,
            taskhash,
            outhash,
            unihash,
            ..
        } => token(method) && token(taskhash) && token(outhash) && token(unihash),
    });
    let revisions_valid = delta.pr.iter().all(|change| {
        token(&change.version)
            && token(&change.pkgarch)
            && change
                .expected
                .iter()
                .chain(change.append.iter())
                .all(|revision| token(&revision.checksum))
    });
    (hashes_valid && revisions_valid)
        .then_some(())
        .ok_or_else(invalid)
}

fn prep_error(error: TaskError) -> Response {
    match error {
        TaskError::LeaseLost => fenced(),
        _ => unavailable(error),
    }
}

pub(super) fn commit_error(error: CacheCommitError) -> Response {
    match error {
        CacheCommitError::Fenced => fenced(),
        CacheCommitError::FeedBusy => {
            let mut response = ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "feed_busy",
                "another live build owns the feed cache",
            )
            .into_response();
            response
                .headers_mut()
                .insert(RETRY_AFTER, HeaderValue::from_static("5"));
            response
        }
        CacheCommitError::Conflict => ApiError::new(
            StatusCode::CONFLICT,
            "already_committed",
            "the cache delta was already committed",
        )
        .into_response(),
        CacheCommitError::PrChanged => ApiError::new(
            StatusCode::CONFLICT,
            "pr_changed",
            "the package revision changed during this build",
        )
        .into_response(),
        CacheCommitError::FeedNotStarted => ApiError::new(
            StatusCode::CONFLICT,
            "feed_not_started",
            "this build has not reserved its feed cache",
        )
        .into_response(),
        CacheCommitError::InvalidDelta => invalid(),
        _ => unavailable(error),
    }
}

fn lookup_error(error: LookupError) -> Response {
    match error {
        LookupError::Forbidden => AuthError::Forbidden.into_response(),
        LookupError::Domains(ubs_db::yocto::domains::DomainError::NotFound) => {
            StatusCode::NOT_FOUND.into_response()
        }
        _ => unavailable(error),
    }
}

fn fenced() -> Response {
    ApiError::new(
        StatusCode::CONFLICT,
        "fenced",
        "the Yocto cache lease is stale",
    )
    .into_response()
}

fn invalid() -> Response {
    ApiError::new(
        StatusCode::BAD_REQUEST,
        "invalid_cache_request",
        "invalid staged cache request",
    )
    .into_response()
}

pub(super) fn unavailable(error: impl std::fmt::Display) -> Response {
    tracing::warn!(%error, "staged cache operation failed");
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "cache_unavailable",
        "staged cache is unavailable",
    )
    .into_response()
}
