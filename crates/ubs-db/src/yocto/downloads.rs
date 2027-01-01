//! Audit of verified fetch artifacts, without persisting source credentials.

use std::collections::BTreeMap;

use sqlx::{Acquire, PgTransaction};
use ubs_model::{egress::EgressOrigin, types::Sha256, yocto::LayerPath};

use super::tasks::{self, Completion, TaskError, TaskKind};
use crate::build::{Target, jobs::JobLease};

/// Maximum number of per-recipe failures recorded for one fetch.
pub const MAX_FETCH_FAILURES: usize = 4096;
/// Maximum UTF-8 byte length of a BitBake recipe name (`PN`) in a failure.
pub const MAX_FAILURE_PN_BYTES: usize = 255;
/// Maximum UTF-8 byte length of a per-recipe failure message.
pub const MAX_FAILURE_MESSAGE_BYTES: usize = 1024;

/// An artifact verified by the trusted fetch supervisor.
#[derive(Debug, Clone, Copy)]
pub struct VerifiedDownload<'a> {
    /// Cache object path of the verified download, including the versioned SCM
    /// prefix when applicable; not the filename in BitBake's local `DL_DIR`.
    pub filename: &'a LayerPath,
    /// Digest verified against the file's bytes.
    pub sha256: &'a Sha256,
    /// Verified size in bytes.
    pub size: i64,
    /// Source origin observed by the proxy; never a raw runner URI.
    pub origin: &'a EgressOrigin,
    /// Whether the proxy used private-source credentials.
    pub private: bool,
}

/// A fetch result could not be recorded.
#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    /// The attempt does not own a live fetch lease.
    #[error(transparent)]
    Task(#[from] TaskError),
    /// The task kind or current composition domain differs from the authorized fetch.
    #[error("fetch task does not belong to the authorized domain")]
    Scope,
    /// The per-recipe failures exceed the bounds or contain invalid text.
    #[error("invalid per-recipe fetch failures")]
    InvalidFailure,
    /// PostgreSQL rejected the audit or the enclosing savepoint.
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

pub(super) async fn lock_domain(
    tx: &mut PgTransaction<'_>,
    target: &Target,
) -> Result<Option<i64>, sqlx::Error> {
    // Metadata writers lock project rows before cascading to the job. Hold
    // both domain authority rows before taking the target and job locks.
    sqlx::query_scalar(
        "SELECT y.domain_id FROM repositories r
         JOIN projects p ON p.id = r.project_id AND p.deleted_at IS NULL
         JOIN yocto_projects y ON y.project_id = p.id
         WHERE r.id = $1 AND y.role = 'composition' AND y.domain_id IS NOT NULL
         FOR SHARE OF p, y",
    )
    .bind(target.repository_id)
    .fetch_optional(&mut **tx)
    .await
}

/// Atomically records the download audit and completes a live fetch.
///
/// `authorized_domain` must be the domain granted by the supervisor at launch,
/// not a value supplied by the runner. The current assignment is checked under
/// the project row lock. Only the trusted HTTPS origin, not the request path,
/// userinfo, query, or fragment, is written to the audit.
///
/// The caller must redact credentials and other sensitive content from
/// `failures`, which maps BitBake recipe names (`PN`) to diagnostic messages.
/// Nonempty failures are recorded in the output without failing the fetch task.
/// Missing files are left to native BitBake at build time (RFC-0005 §7.5 #15).
///
/// # Errors
///
/// Rejects non-fetch tasks, stale leases, domain changes and invalid or
/// duplicate audit entries. Returns [`DownloadError::InvalidFailure`] for too
/// many failures, empty recipe names, overlong fields, or NUL in either field.
pub async fn complete_fetch(
    tx: &mut PgTransaction<'_>,
    lease: JobLease,
    authorized_domain: i64,
    downloads: &[VerifiedDownload<'_>],
    failures: &BTreeMap<String, String>,
) -> Result<(), DownloadError> {
    if failures.len() > MAX_FETCH_FAILURES
        || failures.iter().any(|(pn, message)| {
            pn.is_empty()
                || pn.len() > MAX_FAILURE_PN_BYTES
                || message.len() > MAX_FAILURE_MESSAGE_BYTES
                || pn.contains('\0')
                || message.contains('\0')
        })
    {
        return Err(DownloadError::InvalidFailure);
    }

    let mut savepoint = tx.begin().await?;
    let task = tasks::read_preparation(&mut savepoint, None, lease, true)
        .await?
        .ok_or(TaskError::LeaseLost)?;
    if task.kind != TaskKind::Fetch {
        return Err(TaskError::InvalidKind.into());
    }
    if task.write_domain != Some(authorized_domain) {
        return Err(DownloadError::Scope);
    }
    let domain = lock_domain(&mut savepoint, &task.target).await?;
    super::plans::lock_target(&mut savepoint, &task.target).await?;
    let locked = tasks::lock_for_target(&mut savepoint, &task.target, lease).await?;
    if !locked.replay {
        locked.require_live(false)?;
        if domain != Some(authorized_domain) {
            return Err(DownloadError::Scope);
        }
        let current: bool = sqlx::query_scalar(
            "SELECT NOT EXISTS (
                 SELECT 1 FROM yocto_planning_cursors c
                 WHERE c.repository_id = $1 AND c.arch = $2
                   AND (c.effective_round IS DISTINCT FROM c.input_round
                        OR c.effective_context_id IS DISTINCT FROM $3)
             )",
        )
        .bind(task.target.repository_id)
        .bind(task.target.arch.as_str())
        .bind(task.context_id)
        .fetch_one(&mut *savepoint)
        .await?;
        if !current {
            return Err(DownloadError::Scope);
        }
    }

    let filenames: Vec<_> = downloads
        .iter()
        .map(|item| item.filename.as_str())
        .collect();
    let hashes: Vec<_> = downloads.iter().map(|item| item.sha256.as_str()).collect();
    let sizes: Vec<_> = downloads.iter().map(|item| item.size).collect();
    let hosts: Vec<_> = downloads.iter().map(|item| item.origin.host()).collect();
    let ports: Vec<_> = downloads
        .iter()
        .map(|item| i32::from(item.origin.port()))
        .collect();
    let flags: Vec<_> = downloads.iter().map(|item| item.private).collect();
    let matches = sqlx::query_scalar::<_, bool>(
        "WITH expected AS (
             SELECT $2::bigint AS domain_id, d.* FROM unnest(
                 $3::text[], $4::text[], $5::bigint[], $6::text[], $7::integer[], $8::boolean[]
             ) AS d
         ), actual AS (
             SELECT domain_id, filename, sha256, size, source_host, source_port, private
             FROM yocto_downloads WHERE task_id = $1 AND $9
         ), inserted AS (
             INSERT INTO yocto_downloads
                 (task_id, domain_id, filename, sha256, size, source_host, source_port, private)
             SELECT $1, expected.* FROM expected WHERE NOT $9
         )
         SELECT CASE WHEN $9 THEN NOT EXISTS (
             (SELECT * FROM expected EXCEPT ALL SELECT * FROM actual)
             UNION ALL
             (SELECT * FROM actual EXCEPT ALL SELECT * FROM expected)
         ) ELSE true END",
    )
    .bind(task.id)
    .bind(authorized_domain)
    .bind(filenames)
    .bind(hashes)
    .bind(sizes)
    .bind(hosts)
    .bind(ports)
    .bind(flags)
    .bind(locked.replay)
    .fetch_one(&mut *savepoint)
    .await?;
    if !matches {
        return Err(TaskError::Conflict.into());
    }
    let output = if failures.is_empty() {
        serde_json::json!({ "downloads": downloads.len() })
    } else {
        serde_json::json!({ "downloads": downloads.len(), "failures": failures })
    };
    tasks::complete_locked(&mut savepoint, &locked, Completion::Succeeded(&output)).await?;
    savepoint.commit().await?;
    Ok(())
}
