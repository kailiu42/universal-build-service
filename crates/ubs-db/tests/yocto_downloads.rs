#![cfg(feature = "testing")]

use std::{collections::BTreeMap, num::NonZeroU16};

use serde_json::{Value, json};
use sqlx::PgPool;
use time::OffsetDateTime;
use ubs_db::{
    build::jobs::{BuildJobState, CancelMode, CommitStatus, JobAttempt, JobLease},
    testing::TestDb,
    yocto::{
        downloads::{
            self, DownloadError, MAX_FAILURE_MESSAGE_BYTES, MAX_FAILURE_PN_BYTES,
            MAX_FETCH_FAILURES, VerifiedDownload,
        },
        tasks::{self, LeasedTask, TaskError, TaskKind},
    },
};
use ubs_model::{egress::EgressOrigin, types::Attempt};

#[path = "common/yocto_preparations.rs"]
mod preparations;

use preparations::lease_preparation;

async fn leased_fetch(pool: &PgPool) -> (LeasedTask, i64, OffsetDateTime) {
    let mut tx = pool.begin().await.expect("begin fetch fixture");
    let (context, domain): (i64, i64) = sqlx::query_as(
        "WITH domain AS (
             INSERT INTO yocto_domains (name) VALUES ('downloads') RETURNING id
         ), source AS (
             INSERT INTO storage_shards (kind, name, internal_url, external_url)
             VALUES ('src', 'source', 'https://src.test', 'https://src.test') RETURNING id
         ), results AS (
             INSERT INTO storage_shards (kind, name, internal_url, external_url)
             VALUES ('repo', 'results', 'https://repo.test', 'https://repo.test') RETURNING id
         ), project AS (
             INSERT INTO projects (name, src_shard_id, repo_shard_id)
             SELECT 'Download', source.id, results.id FROM source, results RETURNING id
         ), composition AS (
             INSERT INTO yocto_projects (project_id, role, domain_id)
             SELECT project.id, 'composition', domain.id FROM project, domain
         ), repository AS (
             INSERT INTO repositories (project_id, name)
             SELECT id, 'standard' FROM project RETURNING id
         ), architecture AS (
             INSERT INTO repository_architectures (repository_id, arch, position)
             SELECT id, 'x86_64', 0 FROM repository
         ), target AS (
             INSERT INTO yocto_targets (repository_id, arch)
             SELECT id, 'x86_64' FROM repository RETURNING repository_id, arch
         ), context AS (
             INSERT INTO yocto_contexts (repository_id, arch, digest, inputs)
             SELECT repository_id, arch, repeat('a', 64), jsonb_build_object('domain_id', domain.id)
             FROM target, domain RETURNING id
         )
         SELECT context.id, domain.id FROM context, domain",
    )
    .fetch_one(&mut *tx)
    .await
    .expect("configure the fetch's context and write domain");
    let id = tasks::enqueue(&mut tx, TaskKind::Fetch, context, NonZeroU16::MIN)
        .await
        .expect("enqueue fetch");
    let task = lease_preparation(&mut tx, id).await;
    let expires_at = sqlx::query_scalar("SELECT lease_expires_at FROM build_jobs WHERE id = $1")
        .bind(task.lease.job.id.get())
        .fetch_one(&mut *tx)
        .await
        .expect("read the leased job's expiration");
    tx.commit().await.expect("commit fetch fixture");
    (task, domain, expires_at)
}

#[tokio::test]
async fn gateway_reads_exact_route_cancellation_and_current_scheduler_epoch() {
    let db = TestDb::start().await;
    let pool = db.db().pool();
    let (task, _, expires_at) = leased_fetch(pool).await;
    let mut tx = pool.begin().await.expect("begin route query");
    let (shard, name): (i64, String) =
        sqlx::query_as("SELECT repo_shard_id, job_name FROM build_jobs WHERE id = $1")
            .bind(task.lease.job.id.get())
            .fetch_one(&mut *tx)
            .await
            .expect("read trusted route");
    let route = tasks::locate_preparation(&mut tx, task.lease)
        .await
        .expect("read exact preparation assignment")
        .expect("lease is live");
    assert_eq!(route.task, task);
    assert_eq!(route.repo_shard_id, shard);
    assert_eq!(route.job_name, name);
    assert_eq!(route.state, BuildJobState::Dispatched);
    assert_eq!(route.lease_expires_at, Some(expires_at));
    assert_eq!(route.cancel_mode, None);
    assert!(!route.committed);
    assert_eq!(route.max_attempts, NonZeroU16::MIN);

    assert!(matches!(
        tasks::completion_epoch(&mut tx, &task.target).await,
        Err(TaskError::EpochUnavailable)
    ));
    sqlx::query(
        "INSERT INTO leader_epochs (name, epoch, holder, acquired_at)
         VALUES ('scheduler:x86_64', 3, 'replacement', clock_timestamp())",
    )
    .execute(&mut *tx)
    .await
    .expect("set successor epoch");
    assert_eq!(
        tasks::completion_epoch(&mut tx, &task.target)
            .await
            .expect("fence the successor epoch")
            .epoch,
        3
    );
    sqlx::query(
        "UPDATE build_jobs SET cancel_mode = 'discard', cancel_requested_at = clock_timestamp()
         WHERE id = $1",
    )
    .bind(task.lease.job.id.get())
    .execute(&mut *tx)
    .await
    .expect("request cancellation");
    assert_eq!(
        tasks::locate_preparation(&mut tx, task.lease)
            .await
            .expect("load cancelled route")
            .expect("Gateway can still locate the active lease")
            .cancel_mode,
        Some(CancelMode::Discard)
    );
    let wrong_attempt = JobLease {
        job: JobAttempt {
            attempt: Attempt::new(2),
            ..task.lease.job
        },
        ..task.lease
    };
    assert!(
        tasks::locate_preparation(&mut tx, wrong_attempt)
            .await
            .expect("check replaced attempt")
            .is_none()
    );
    sqlx::query("UPDATE build_jobs SET lease_expires_at = clock_timestamp() WHERE id = $1")
        .bind(task.lease.job.id.get())
        .execute(&mut *tx)
        .await
        .expect("expire the lease");
    assert!(
        tasks::locate_preparation(&mut tx, task.lease)
            .await
            .expect("check expired lease")
            .is_none()
    );
    tx.rollback().await.expect("release route fixture locks");
    db.close().await;
}

#[tokio::test]
async fn badhost_requeues_then_exhausts_with_shard_bound_replay() {
    let db = TestDb::start().await;
    let pool = db.db().pool();
    let (task, _, _) = leased_fetch(pool).await;
    let job_id = task.lease.job.id.get();
    let shard: i64 = sqlx::query_scalar("SELECT repo_shard_id FROM build_jobs WHERE id = $1")
        .bind(job_id)
        .fetch_one(pool)
        .await
        .expect("read preparation route");
    let mut tx = pool.begin().await.expect("begin badhost result");
    sqlx::query("UPDATE build_jobs SET max_attempts = 2 WHERE id = $1")
        .bind(job_id)
        .execute(&mut *tx)
        .await
        .expect("allow one replacement attempt");
    assert!(
        tasks::lookup(&mut tx, shard + 1, task.lease)
            .await
            .expect("check wrong route")
            .is_none()
    );
    assert!(matches!(
        tasks::bad_host(&mut tx, shard + 1, task.lease).await,
        Err(TaskError::LeaseLost)
    ));
    assert_eq!(
        tasks::bad_host(&mut tx, shard, task.lease)
            .await
            .expect("accept badhost"),
        CommitStatus::Requeued
    );
    tx.commit().await.expect("commit requeued preparation");

    let mut tx = pool.begin().await.expect("begin badhost replay");
    assert_eq!(
        tasks::lookup(&mut tx, shard, task.lease)
            .await
            .expect("locate committed lease"),
        Some(task.clone())
    );
    assert_eq!(
        tasks::bad_host(&mut tx, shard, task.lease)
            .await
            .expect("replay badhost"),
        CommitStatus::AlreadyCommitted
    );
    let retry = lease_preparation(&mut tx, task.id).await;
    assert_ne!(retry.lease, task.lease);
    assert!(matches!(
        tasks::bad_host(&mut tx, shard, task.lease).await,
        Err(TaskError::LeaseLost)
    ));
    assert_eq!(
        tasks::bad_host(&mut tx, shard, retry.lease)
            .await
            .expect("exhaust retry"),
        CommitStatus::Accepted
    );
    let state: String =
        sqlx::query_scalar("SELECT state FROM yocto_preparation_state WHERE id = $1")
            .bind(task.id)
            .fetch_one(&mut *tx)
            .await
            .expect("read terminal preparation");
    assert_eq!(state, "cancelled");
    assert!(matches!(
        tasks::lock_lease(&mut tx, retry.lease).await,
        Err(TaskError::LeaseLost)
    ));
    tx.rollback().await.expect("release replay locks");
    db.close().await;
}

#[tokio::test]
async fn audit_and_fetch_completion_share_the_lease_and_domain_fence() {
    let db = TestDb::start().await;
    let pool = db.db().pool();
    let (task, domain, _) = leased_fetch(pool).await;
    let LeasedTask {
        id: task_id, lease, ..
    } = task;
    let filename = "uninative/v1/x86_64.tar.xz".parse().expect("relative path");
    let digest = "a".repeat(64).parse().expect("digest");
    let origin = EgressOrigin::new("cdn.example.test".to_owned(), 443).expect("HTTPS origin");
    let download = VerifiedDownload {
        filename: &filename,
        sha256: &digest,
        size: 1024,
        origin: &origin,
        private: true,
    };
    let failures = BTreeMap::new();

    let mut tx = pool.begin().await.expect("begin audit");
    assert!(matches!(
        downloads::complete_fetch(
            &mut tx,
            JobLease {
                job: JobAttempt {
                    attempt: Attempt::new(2),
                    ..lease.job
                },
                ..lease
            },
            domain,
            &[download],
            &failures,
        )
        .await,
        Err(DownloadError::Task(_)),
    ));
    assert!(matches!(
        downloads::complete_fetch(&mut tx, lease, domain + 1, &[download], &failures).await,
        Err(DownloadError::Scope),
    ));
    assert!(matches!(
        downloads::complete_fetch(&mut tx, lease, domain, &[download, download], &failures).await,
        Err(DownloadError::Database(_)),
    ));
    tx.commit().await.expect("rejected batches leave no audit");
    let before: (String, i64) = sqlx::query_as(
        "SELECT state, (SELECT count(*) FROM yocto_downloads WHERE task_id = t.id)
         FROM yocto_preparation_state t WHERE id = $1",
    )
    .bind(task_id)
    .fetch_one(pool)
    .await
    .expect("read unchanged task");
    assert_eq!(before, ("running".to_owned(), 0));

    let mut tx = pool.begin().await.expect("begin valid audit");
    downloads::complete_fetch(&mut tx, lease, domain, &[download], &failures)
        .await
        .expect("complete current fetch");
    tx.commit().await.expect("commit fetch");
    let audit: (String, Value, String, i32, bool, i64) = sqlx::query_as(
        "SELECT t.state, t.output, d.source_host, d.source_port, d.private, d.size
         FROM yocto_preparations t JOIN yocto_downloads d ON d.task_id = t.id
         WHERE t.id = $1 AND d.domain_id = $2",
    )
    .bind(task_id)
    .bind(domain)
    .fetch_one(pool)
    .await
    .expect("audit committed with the task");
    assert_eq!(
        audit,
        (
            "succeeded".into(),
            json!({ "downloads": 1 }),
            "cdn.example.test".into(),
            443,
            true,
            1024
        )
    );
    db.close().await;
}

#[tokio::test]
async fn invalid_failures_leave_the_lease_usable_for_a_partial_fetch() {
    let db = TestDb::start().await;
    let pool = db.db().pool();
    let (task, domain, expires_at) = leased_fetch(pool).await;
    let LeasedTask {
        id: task_id, lease, ..
    } = task;
    let filename = "verified.tar.xz".parse().expect("relative path");
    let digest = "a".repeat(64).parse().expect("digest");
    let origin = EgressOrigin::new("cdn.example.test".to_owned(), 443).expect("HTTPS origin");
    let download = VerifiedDownload {
        filename: &filename,
        sha256: &digest,
        size: 1024,
        origin: &origin,
        private: false,
    };

    let invalid = [
        (
            "too many failures",
            (0..=MAX_FETCH_FAILURES)
                .map(|i| (format!("recipe-{i}"), "not found".into()))
                .collect(),
        ),
        (
            "empty recipe name",
            BTreeMap::from([(String::new(), "not found".into())]),
        ),
        (
            "recipe name one byte over limit",
            BTreeMap::from([(
                format!("é{}", "p".repeat(MAX_FAILURE_PN_BYTES - 1)),
                "not found".into(),
            )]),
        ),
        (
            "message one byte over limit",
            BTreeMap::from([(
                "recipe".into(),
                format!("{}!", "é".repeat(MAX_FAILURE_MESSAGE_BYTES / 2)),
            )]),
        ),
        (
            "NUL in recipe name",
            BTreeMap::from([("recipe\0".into(), "not found".into())]),
        ),
        (
            "NUL in message",
            BTreeMap::from([("recipe".into(), "not\0found".into())]),
        ),
    ];
    let mut tx = pool.begin().await.expect("begin invalid completions");
    for (case, failures) in &invalid {
        assert!(
            matches!(
                downloads::complete_fetch(&mut tx, lease, domain, &[download], failures).await,
                Err(DownloadError::InvalidFailure)
            ),
            "{case}"
        );
    }
    tx.commit().await.expect("commit after invalid completions");

    let unchanged: (
        String,
        i32,
        Option<i64>,
        Option<OffsetDateTime>,
        Option<Value>,
        i64,
    ) = sqlx::query_as(
        "SELECT t.state, t.attempt, j.lease_id, j.lease_expires_at, t.output,
                    (SELECT count(*) FROM yocto_downloads WHERE task_id = t.id)
             FROM yocto_preparation_state t JOIN build_jobs j ON j.id = t.job_id
             WHERE t.id = $1",
    )
    .bind(task_id)
    .fetch_one(pool)
    .await
    .expect("read task after invalid completions");
    assert_eq!(
        unchanged,
        (
            "running".into(),
            i32::try_from(lease.job.attempt.get()).unwrap(),
            Some(i64::try_from(lease.lease_id.get()).unwrap()),
            Some(expires_at),
            None,
            0,
        )
    );

    let failures = BTreeMap::from([
        (
            format!("é{}", "p".repeat(MAX_FAILURE_PN_BYTES - 2)),
            "é".repeat(MAX_FAILURE_MESSAGE_BYTES / 2),
        ),
        ("another-recipe".into(), "not found".into()),
    ]);
    let mut tx = pool.begin().await.expect("begin partial completion");
    downloads::complete_fetch(&mut tx, lease, domain, &[download], &failures)
        .await
        .expect("complete with the same lease");
    tx.commit().await.expect("commit partial completion");

    let completed: (String, Value, i64) = sqlx::query_as(
        "SELECT state, output, (SELECT count(*) FROM yocto_downloads WHERE task_id = t.id)
         FROM yocto_preparations t WHERE id = $1",
    )
    .bind(task_id)
    .fetch_one(pool)
    .await
    .expect("read task and audit after partial completion");
    assert_eq!(
        completed,
        (
            "succeeded".into(),
            json!({ "downloads": 1, "failures": failures }),
            1,
        )
    );
    db.close().await;
}
