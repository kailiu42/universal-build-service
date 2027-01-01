//! Repository-side settlement of an exact Yocto preparation attempt.

mod fetch;
mod plan;
mod scm;

use std::collections::BTreeMap;

use serde_json::{Value, json};
use ubs_db::{
    build::BuildError,
    yocto::{
        downloads::{DownloadError, VerifiedDownload},
        planning,
        plans::{PlanError, PlanIndex},
        prepare_commit::{self, Completion, Destination, Error, Outcome, Precheck, Submission},
        tasks::{self, TaskError, TaskKind},
    },
};
use ubs_model::yocto::YoctoResolveOutput;
use ubs_proto::capability::{CapabilityToken, StorageAccess};
use ubs_storage_client::{
    cache::CACHE_CAPABILITY,
    worker::{CacheError, DataPlaneError},
};
use ubs_yocto::{context::ContextInputs, plan::ValidatedPlan};

use super::*;

const REPORT_BYTES: usize = 16 * 1024 * 1024;

pub(super) fn authenticate(
    state: &RepostoreState,
    headers: &HeaderMap,
    lease: JobLease,
) -> Result<CapabilityToken, ApiError> {
    let invalid = || {
        ApiError::new(
            StatusCode::UNAUTHORIZED,
            "invalid_token",
            "missing or invalid preparation capability",
        )
    };
    let WorkerCaller(capability) = state
        .auth
        .cache_publish_caller(headers)
        .map_err(|_| invalid())?;
    let id = u64::try_from(lease.job.id.get()).map_err(|_| fenced())?;
    let attempt = lease.job.attempt.get();
    capability
        .ensure_lease(id, attempt, lease.lease_id.get())
        .and_then(|()| {
            capability.authorize(&StorageAccess::WriteIncoming {
                job_id: id,
                attempt,
            })
        })
        .map_err(|_| fenced())?;
    headers
        .get(CACHE_CAPABILITY)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_ascii_whitespace().nth(1))
        .and_then(|wire| CapabilityToken::try_from(wire.to_owned()).ok())
        .ok_or_else(invalid)
}

pub(super) async fn commit(
    state: RepostoreHandle,
    lease: JobLease,
    request: CommitRequest,
    capability: CapabilityToken,
) -> Result<CommitResponse, ApiError> {
    if request.yocto_output.is_some() || request.telemetry.is_some() || request.resolution.is_some()
    {
        return Err(invalid_yocto_manifest());
    }
    let outcome = match request.outcome {
        BuildOutcome::Succeeded => Outcome::Succeeded,
        BuildOutcome::Failed => Outcome::Failed,
        BuildOutcome::BadHost => Outcome::BadHost,
        _ => return Err(invalid_yocto_manifest()),
    };
    let job = lease.job;
    let lock = state.attempt_lock(job.id, job.attempt);
    let _guard = lock.write().await;
    let mut conn = state.db.pool().acquire().await.map_err(db_error)?;
    let route = tasks::locate_preparation(&mut conn, lease)
        .await
        .map_err(task_error)?
        .ok_or_else(fenced)?;
    check_shard(&state, route.repo_shard_id)?;
    let destination = Destination {
        repo_shard_id: state.shard.id.0,
        target: &route.task.target,
        lease,
    };
    let files: Vec<_> = request
        .files
        .iter()
        .map(|file| ResultFile {
            name: file.name.clone(),
            size: file.size,
            sha256: file.sha256.clone(),
            md5: file.md5.clone(),
        })
        .collect();
    let submission = Submission {
        outcome,
        files: &files,
        report: None, // The exact report bytes are identified by their manifest digest.
    };
    if prepare_commit::precheck(&mut conn, destination, submission)
        .await
        .map_err(settlement_error)?
        == Precheck::AlreadyCommitted
    {
        return Ok(CommitResponse::AlreadyCommitted);
    }
    let assignment = if outcome == Outcome::Succeeded {
        Some(
            tasks::assignment(&mut conn, lease)
                .await
                .map_err(task_error)?
                .ok_or_else(fenced)?,
        )
    } else {
        None
    };
    drop(conn);

    let incoming = RepoLayout::incoming_attempt(job.id, job.attempt).map_err(store_error)?;
    let mismatched = verify_manifest(&state.volume, job, &incoming, &request.files).await?;
    if !mismatched.is_empty() {
        return Ok(CommitResponse::Mismatch { mismatched });
    }
    let staged = Staged {
        state: &state,
        job,
        files: &request.files,
        capability: &capability,
    };
    let verified = verify(&staged, outcome, assignment.as_ref()).await?;

    let audit;
    let completion = match &verified {
        Verified::Resolve {
            output,
            digest,
            inputs,
        } => Completion::Resolve {
            output,
            input: planning::Input { digest, inputs },
        },
        Verified::Plan {
            digest,
            graph,
            stats,
        } => Completion::Plan {
            index: PlanIndex {
                blob_sha256: digest,
                units: &graph.output().units,
            },
            stats,
        },
        Verified::Fetch {
            domain,
            downloads,
            failures,
        } => {
            audit = downloads
                .iter()
                .map(|item| VerifiedDownload {
                    filename: &item.path,
                    sha256: &item.sha256,
                    size: item.size,
                    origin: &item.origin,
                    private: item.private,
                })
                .collect::<Vec<_>>();
            Completion::Fetch {
                domain: *domain,
                downloads: &audit,
                failures,
            }
        }
        Verified::Failed(output) => Completion::Failed(output),
        Verified::BadHost => Completion::BadHost,
    };
    let mut tx = state
        .db
        .pool()
        .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED READ WRITE")
        .await
        .map_err(db_error)?;
    let status = prepare_commit::complete(&mut tx, destination, submission, completion)
        .await
        .map_err(settlement_error)?;
    tx.commit().await.map_err(db_error)?;
    // The committed receipt is authoritative. Interrupted cleanup is swept
    // independently and never makes a replay depend on the staging tree.
    if let Err(error) = state.volume.remove_tree(&incoming).await {
        tracing::warn!(%error, job = %job.id, attempt = %job.attempt, "preparation staging cleanup deferred");
    }
    Ok(match status {
        CommitStatus::Accepted => CommitResponse::Accepted,
        CommitStatus::AlreadyCommitted => CommitResponse::AlreadyCommitted,
        CommitStatus::Requeued => CommitResponse::Requeued,
    })
}

async fn verify(
    staged: &Staged<'_>,
    outcome: Outcome,
    assignment: Option<&tasks::Assignment>,
) -> Result<Verified, ApiError> {
    if let Some(assignment) = assignment {
        let input: ContextInputs =
            serde::Deserialize::deserialize(&assignment.context.inputs).map_err(db_error)?;
        if assignment.task.write_domain != Some(input.domain_id) {
            return Err(fenced());
        }
        return match assignment.task.kind {
            TaskKind::Resolve => resolve(staged, input).await,
            TaskKind::Plan => plan::verify(staged, assignment, input).await,
            TaskKind::Fetch => fetch::verify(staged, assignment, input.domain_id).await,
        };
    }
    staged.only(&["logfile"])?;
    match outcome {
        Outcome::Failed => Ok(Verified::Failed(json!({"code": "worker_failed"}))),
        Outcome::BadHost => Ok(Verified::BadHost),
        Outcome::Succeeded => Err(fenced()),
    }
}

struct Staged<'a> {
    state: &'a RepostoreState,
    job: JobAttempt,
    // Sorted and fully verified while the caller holds the attempt write lock.
    files: &'a [CommitFile],
    capability: &'a CapabilityToken,
}

impl Staged<'_> {
    fn file(&self, name: &str) -> Option<&CommitFile> {
        let index = self
            .files
            .binary_search_by(|file| file.name.as_str().cmp(name))
            .ok()?;
        self.files.get(index)
    }

    fn path(&self, name: &str) -> Result<VolumePath, ApiError> {
        RepoLayout::incoming_file(self.job.id, self.job.attempt, name).map_err(store_error)
    }

    fn only(&self, allowed: &[&str]) -> Result<(), ApiError> {
        if self
            .files
            .iter()
            .all(|file| allowed.contains(&file.name.as_str()))
        {
            Ok(())
        } else {
            Err(invalid_yocto_manifest())
        }
    }

    async fn read(&self, name: &str, limit: usize) -> Result<Vec<u8>, ApiError> {
        let file = self.file(name).ok_or_else(invalid_yocto_manifest)?;
        let size = usize::try_from(file.size)
            .ok()
            .filter(|size| *size <= limit)
            .ok_or_else(invalid_yocto_manifest)?;
        let reader = self
            .state
            .volume
            .open_object(&self.path(name)?)
            .await
            .map_err(store_error)?;
        if reader.len() != file.size {
            return Err(invalid_yocto_manifest());
        }
        let mut stream = reader.range(0, file.size).await.map_err(store_error)?;
        let mut bytes = Vec::with_capacity(size);
        while let Some(chunk) = stream.next().await {
            bytes.extend_from_slice(&chunk.map_err(StoreError::from).map_err(store_error)?);
        }
        if bytes.len() != size {
            return Err(invalid_yocto_manifest());
        }
        Ok(bytes)
    }

    async fn optional(&self, name: &str, limit: usize) -> Result<Option<Vec<u8>>, ApiError> {
        if self.file(name).is_some() {
            self.read(name, limit).await.map(Some)
        } else {
            Ok(None)
        }
    }
}

enum Verified {
    Resolve {
        output: Value,
        digest: ubs_model::types::Sha256,
        inputs: Value,
    },
    Plan {
        digest: ubs_model::types::Sha256,
        graph: ValidatedPlan,
        stats: Value,
    },
    Fetch {
        domain: i64,
        downloads: Vec<fetch::Download>,
        failures: BTreeMap<String, String>,
    },
    Failed(Value),
    BadHost,
}

async fn resolve(staged: &Staged<'_>, mut input: ContextInputs) -> Result<Verified, ApiError> {
    staged.only(&["logfile", "result.json"])?;
    let bytes = staged.read("result.json", REPORT_BYTES).await?;
    let resolved: YoctoResolveOutput =
        serde_json::from_slice(&bytes).map_err(|_| invalid_yocto_manifest())?;
    if resolved.revisions.len() > 16_384 || !resolved.revisions.keys().all(|pn| recipe_name(pn)) {
        return Err(invalid_yocto_manifest());
    }
    let output = serde_json::to_value(&resolved).map_err(manifest_storage_error)?;
    input.revisions = resolved.revisions;
    let digest = input.digest().map_err(manifest_storage_error)?;
    let inputs = serde_json::to_value(input).map_err(manifest_storage_error)?;
    Ok(Verified::Resolve {
        output,
        digest,
        inputs,
    })
}

fn recipe_name(pn: &str) -> bool {
    pn.len() <= 255
        && pn
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric() || b"_+".contains(&b))
        && pn
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.+-".contains(&b))
}

pub(super) fn task_error(error: TaskError) -> ApiError {
    match error {
        TaskError::LeaseLost | TaskError::TargetNotFound => fenced(),
        TaskError::Conflict => conflict("conflict", "attempt has a different result"),
        TaskError::InvalidKind | TaskError::ExpectedObject => invalid_yocto_manifest(),
        error => db_error(error),
    }
}

fn settlement_error(error: Error) -> ApiError {
    match error {
        Error::Task(error)
        | Error::Plan(PlanError::Task(error))
        | Error::Fetch(DownloadError::Task(error)) => task_error(error),
        Error::Plan(
            PlanError::Superseded
            | PlanError::WrongContext
            | PlanError::Scheduler(BuildError::Fenced),
        )
        | Error::Fetch(DownloadError::Scope) => fenced(),
        Error::Plan(PlanError::ArtifactMismatch) => {
            conflict("conflict", "attempt has a different result")
        }
        Error::DuplicatePath(_)
        | Error::OutcomeMismatch
        | Error::Fetch(DownloadError::InvalidFailure) => invalid_yocto_manifest(),
        error => db_error(error),
    }
}

fn cache_error(error: CacheError) -> ApiError {
    match error {
        CacheError::Transfer(
            DataPlaneError::Forbidden | DataPlaneError::Unauthorized | DataPlaneError::Conflict(_),
        ) => fenced(),
        CacheError::Conflict => conflict("conflict", "cache contains a different object"),
        error => {
            tracing::warn!(%error, "preparation cache operation failed");
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "cache_unavailable",
                "preparation cache operation failed",
            )
        }
    }
}

fn unavailable() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "prepare_unavailable",
        "Yocto preparation service unavailable",
    )
}
