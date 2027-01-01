#![cfg(feature = "testing")]

use std::{collections::BTreeMap, num::NonZeroU16};

use serde_json::{Value, json};
use ubs_db::{
    build::{
        SchedulerEpoch, Target,
        jobs::{CommitStatus, JobLease, ResultFile},
    },
    testing::TestDb,
    yocto::{
        downloads::{DownloadError, VerifiedDownload},
        plans,
        prepare_commit::{self, Completion, Destination, Error, Outcome, Precheck, Submission},
        projects,
        tasks::{self, LeasedTask, TaskError, TaskKind},
    },
};
use ubs_model::{egress::EgressOrigin, types::Attempt, yocto::YoctoRole};

#[path = "common/yocto_preparations.rs"]
mod preparations;

use preparations::lease_preparation;

#[tokio::test]
async fn committed_receipt_matches_exact_files_regardless_of_order() {
    let fixture = Fixture::new().await;
    let task = fixture.fetch(attempts(1)).await;
    let destination = fixture.destination(task.lease);
    let pool = fixture.db.db().pool();
    let files = [file("runner.log"), file("diagnostics.json")];
    let failure = json!({"error": "fetch did not start"});
    let submission = Submission {
        outcome: Outcome::Failed,
        files: &files,
        report: Some(&failure),
    };
    assert_eq!(
        fixture.precheck(destination, submission).await.unwrap(),
        Precheck::Pending
    );

    let mut tx = pool.begin().await.unwrap();
    assert_eq!(
        prepare_commit::complete(
            &mut tx,
            destination,
            submission,
            Completion::Failed(&failure)
        )
        .await
        .unwrap(),
        CommitStatus::Accepted
    );
    tx.commit().await.unwrap();

    let reversed = [files[1].clone(), files[0].clone()];
    let saved: Value = sqlx::query_scalar("SELECT manifest FROM build_jobs WHERE id = $1")
        .bind(task.lease.job.id.get())
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(saved, serde_json::to_value(&reversed).unwrap());

    let replay = Submission {
        files: &reversed,
        ..submission
    };
    assert_eq!(
        fixture.precheck(destination, replay).await.unwrap(),
        Precheck::AlreadyCommitted
    );
    let mut tx = pool.begin().await.unwrap();
    assert_eq!(
        prepare_commit::complete(&mut tx, destination, replay, Completion::Failed(&failure))
            .await
            .unwrap(),
        CommitStatus::AlreadyCommitted
    );

    let mut changed = reversed.clone();
    changed[0].size += 1;
    let different_file = Submission {
        files: &changed,
        ..submission
    };
    assert!(matches!(
        prepare_commit::complete(
            &mut tx,
            destination,
            different_file,
            Completion::Failed(&failure),
        )
        .await,
        Err(Error::Task(TaskError::Conflict))
    ));
    tx.commit().await.unwrap();
    assert!(matches!(
        fixture.precheck(destination, different_file).await,
        Err(Error::Task(TaskError::Conflict))
    ));

    let different_report = json!({"error": "a different reason"});
    for different in [
        Submission {
            report: Some(&different_report),
            ..replay
        },
        Submission {
            outcome: Outcome::BadHost,
            ..replay
        },
    ] {
        assert!(matches!(
            fixture.precheck(destination, different).await,
            Err(Error::Task(TaskError::Conflict))
        ));
    }

    let duplicate = [files[0].clone(), files[1].clone(), files[0].clone()];
    assert!(matches!(
        fixture
            .precheck(
                destination,
                Submission {
                    files: &duplicate,
                    ..replay
                },
            )
            .await,
        Err(Error::DuplicatePath(path)) if path == "runner.log"
    ));
    fixture.db.close().await;
}

#[tokio::test]
async fn badhost_receipt_is_fenced_by_attempt_route_and_live_lease() {
    let fixture = Fixture::new().await;
    let task = fixture.fetch(attempts(2)).await;
    let destination = fixture.destination(task.lease);
    let pool = fixture.db.db().pool();
    let submission = Submission {
        outcome: Outcome::BadHost,
        files: &[file("worker.log")],
        report: None,
    };
    let mut wrong_attempt = destination;
    wrong_attempt.lease.job.attempt = Attempt::new(task.lease.job.attempt.get() + 1);
    let wrong_shard = Destination {
        repo_shard_id: destination.repo_shard_id + 1,
        ..destination
    };
    let other_target = Target {
        repository_id: destination.target.repository_id + 1,
        arch: destination.target.arch.clone(),
    };
    let wrong_target = Destination {
        target: &other_target,
        ..destination
    };
    let mut tx = pool.begin().await.unwrap();
    for wrong in [wrong_attempt, wrong_shard, wrong_target] {
        assert!(matches!(
            prepare_commit::precheck(&mut tx, wrong, submission).await,
            Err(Error::Task(TaskError::LeaseLost))
        ));
        assert!(matches!(
            prepare_commit::complete(&mut tx, wrong, submission, Completion::BadHost).await,
            Err(Error::Task(TaskError::LeaseLost))
        ));
    }
    assert_eq!(
        prepare_commit::complete(&mut tx, destination, submission, Completion::BadHost)
            .await
            .unwrap(),
        CommitStatus::Requeued
    );
    tx.commit().await.unwrap();
    assert_eq!(
        fixture.precheck(destination, submission).await.unwrap(),
        Precheck::AlreadyCommitted
    );

    let mut tx = pool.begin().await.unwrap();
    let replacement = lease_preparation(&mut tx, task.id).await;
    sqlx::query(
        "UPDATE build_jobs SET lease_expires_at = clock_timestamp() - interval '1 second'
         WHERE id = $1",
    )
    .bind(replacement.lease.job.id.get())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let mut tx = pool.begin().await.unwrap();
    for lost in [destination, fixture.destination(replacement.lease)] {
        assert!(matches!(
            prepare_commit::precheck(&mut tx, lost, submission).await,
            Err(Error::Task(TaskError::LeaseLost))
        ));
        assert!(matches!(
            prepare_commit::complete(&mut tx, lost, submission, Completion::BadHost).await,
            Err(Error::Task(TaskError::LeaseLost))
        ));
    }
    tx.rollback().await.unwrap();
    fixture.db.close().await;
}

#[tokio::test]
async fn empty_legacy_receipt_does_not_prove_an_empty_manifest() {
    let fixture = Fixture::new().await;
    let task = fixture.fetch(attempts(1)).await;
    let destination = fixture.destination(task.lease);
    let pool = fixture.db.db().pool();
    let failure = json!({"error": "legacy failure"});
    let submission = Submission {
        outcome: Outcome::Failed,
        files: &[],
        report: Some(&failure),
    };
    let mut tx = pool.begin().await.unwrap();
    tasks::complete(&mut tx, task.lease, tasks::Completion::Failed(&failure))
        .await
        .unwrap();
    tx.commit().await.unwrap();

    assert!(matches!(
        fixture.precheck(destination, submission).await,
        Err(Error::Task(TaskError::Conflict))
    ));
    let mut tx = pool.begin().await.unwrap();
    assert!(matches!(
        prepare_commit::complete(
            &mut tx,
            destination,
            submission,
            Completion::Failed(&failure)
        )
        .await,
        Err(Error::Task(TaskError::Conflict))
    ));
    tx.rollback().await.unwrap();
    fixture.db.close().await;
}

#[tokio::test]
async fn plan_failure_and_staging_receipt_commit_together_under_current_epoch() {
    let fixture = Fixture::new().await;
    let pool = fixture.db.db().pool();
    let epoch = SchedulerEpoch {
        arch: fixture.target.arch.clone(),
        epoch: 1,
    };
    let mut tx = pool.begin().await.unwrap();
    let election = SchedulerEpoch::election_name(&epoch.arch);
    sqlx::query(
        "INSERT INTO leader_epochs (name, epoch, holder, acquired_at)
         VALUES ($1, 1, 'before-lease', clock_timestamp())",
    )
    .bind(&election)
    .execute(&mut *tx)
    .await
    .unwrap();
    let generation = plans::request(&mut tx, &fixture.target).await.unwrap();
    let task_id = plans::start_plan(
        &mut tx,
        &epoch,
        &fixture.target,
        generation,
        fixture.context_id,
        attempts(1),
    )
    .await
    .unwrap()
    .unwrap();
    let task = lease_preparation(&mut tx, task_id).await;
    tx.commit().await.unwrap();
    sqlx::query("UPDATE leader_epochs SET epoch = 2, holder = 'after-lease' WHERE name = $1")
        .bind(&election)
        .execute(pool)
        .await
        .unwrap();

    let destination = fixture.destination(task.lease);
    let failure = json!({"error": "BitBake did not produce a plan"});
    let submission = Submission {
        outcome: Outcome::Failed,
        files: &[file("bitbake.log")],
        report: Some(&failure),
    };
    let mut tx = pool.begin().await.unwrap();
    prepare_commit::complete(
        &mut tx,
        destination,
        submission,
        Completion::Failed(&failure),
    )
    .await
    .unwrap();
    assert!(
        plans::state(&mut tx, &fixture.target)
            .await
            .unwrap()
            .unwrap()
            .current_plan_id
            .is_some()
    );
    tx.rollback().await.unwrap();
    assert_eq!(
        fixture.precheck(destination, submission).await.unwrap(),
        Precheck::Pending,
    );
    let mut tx = pool.begin().await.unwrap();
    assert_eq!(
        plans::state(&mut tx, &fixture.target)
            .await
            .unwrap()
            .unwrap()
            .current_plan_id,
        None,
    );
    prepare_commit::complete(
        &mut tx,
        destination,
        submission,
        Completion::Failed(&failure),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let installed: (Value, i64) = sqlx::query_as(
        "SELECT p.failure, p.epoch FROM yocto_targets t
         JOIN yocto_plans p ON p.id = t.current_plan_id
         WHERE p.task_id = $1",
    )
    .bind(task.id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(&installed.0, &failure);
    assert_eq!(installed.1, 2);
    assert_eq!(
        fixture.precheck(destination, submission).await.unwrap(),
        Precheck::AlreadyCommitted,
    );
    fixture.db.close().await;
}

#[tokio::test]
async fn failed_fetch_audit_leaves_the_manifest_uncommitted() {
    let fixture = Fixture::new().await;
    let task = fixture.fetch(attempts(1)).await;
    let pool = fixture.db.db().pool();
    let destination = fixture.destination(task.lease);
    let manifest = [file("fetch.json")];
    let submission = Submission {
        outcome: Outcome::Succeeded,
        files: &manifest,
        report: None,
    };
    let filename = "mirror/object.tar".parse().unwrap();
    let origin = EgressOrigin::new("mirror.invalid".to_owned(), 443).unwrap();
    let download = VerifiedDownload {
        filename: &filename,
        sha256: &manifest[0].sha256,
        size: 7,
        origin: &origin,
        private: false,
    };
    let failures = BTreeMap::new();
    let mut tx = pool.begin().await.unwrap();
    assert!(matches!(
        prepare_commit::complete(
            &mut tx,
            destination,
            submission,
            Completion::Fetch {
                domain: fixture.domain_id,
                downloads: &[download, download],
                failures: &failures,
            },
        )
        .await,
        Err(Error::Fetch(DownloadError::Database(_)))
    ));
    assert_eq!(
        prepare_commit::precheck(&mut tx, destination, submission)
            .await
            .unwrap(),
        Precheck::Pending,
    );
    assert_eq!(
        prepare_commit::complete(
            &mut tx,
            destination,
            submission,
            Completion::Fetch {
                domain: fixture.domain_id,
                downloads: &[download],
                failures: &failures,
            },
        )
        .await
        .unwrap(),
        CommitStatus::Accepted,
    );
    tx.commit().await.unwrap();

    let audited: Vec<String> =
        sqlx::query_scalar("SELECT filename FROM yocto_downloads WHERE task_id = $1")
            .bind(task.id)
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(audited, ["mirror/object.tar"]);
    assert_eq!(
        fixture.precheck(destination, submission).await.unwrap(),
        Precheck::AlreadyCommitted,
    );
    fixture.db.close().await;
}

struct Fixture {
    db: TestDb,
    target: Target,
    repo_shard_id: i64,
    context_id: i64,
    domain_id: i64,
}

impl Fixture {
    async fn new() -> Self {
        let db = TestDb::start().await;
        let mut tx = db.db().pool().begin().await.expect("begin fixture setup");
        sqlx::query(
            "INSERT INTO storage_shards (kind, name, internal_url, external_url) VALUES
             ('src', 'source', 'https://src.invalid', 'https://src.invalid'),
             ('repo', 'repo', 'https://repo.invalid', 'https://repo.invalid')",
        )
        .execute(&mut *tx)
        .await
        .expect("create source and result shards");
        let (project_id, repo_shard_id): (i64, i64) = sqlx::query_as(
            "INSERT INTO projects (name, src_shard_id, repo_shard_id)
             VALUES ('Composition', (SELECT id FROM storage_shards WHERE kind = 'src'),
                     (SELECT id FROM storage_shards WHERE kind = 'repo'))
             RETURNING id, repo_shard_id",
        )
        .fetch_one(&mut *tx)
        .await
        .expect("create composition project");
        projects::install_role(&mut tx, project_id, YoctoRole::Composition)
            .await
            .expect("install composition role");
        let domain_id: i64 = sqlx::query_scalar(
            "INSERT INTO yocto_domains (name) VALUES ('downloads') RETURNING id",
        )
        .fetch_one(&mut *tx)
        .await
        .expect("create write domain");
        projects::set_domain(&mut tx, project_id, Some(domain_id))
            .await
            .expect("assign write domain");
        let repository_id: i64 = sqlx::query_scalar(
            "INSERT INTO repositories (project_id, name) VALUES ($1, 'machine') RETURNING id",
        )
        .bind(project_id)
        .fetch_one(&mut *tx)
        .await
        .expect("create repository");
        sqlx::query(
            "INSERT INTO repository_architectures (repository_id, arch, position)
             VALUES ($1, 'x86_64', 0)",
        )
        .bind(repository_id)
        .execute(&mut *tx)
        .await
        .expect("configure repository architecture");
        let target = Target {
            repository_id,
            arch: "x86_64".parse().expect("valid architecture"),
        };
        let context_id = tasks::store_context(
            &mut tx,
            &target,
            &"a".repeat(64).parse().expect("valid context digest"),
            &json!({"config": "test", "domain_id": domain_id}),
        )
        .await
        .expect("store context");
        tx.commit().await.expect("commit fixture");
        Self {
            db,
            target,
            repo_shard_id,
            context_id,
            domain_id,
        }
    }

    async fn fetch(&self, max_attempts: NonZeroU16) -> LeasedTask {
        let mut tx = self
            .db
            .db()
            .pool()
            .begin()
            .await
            .expect("begin fetch setup");
        let id = tasks::enqueue(&mut tx, TaskKind::Fetch, self.context_id, max_attempts)
            .await
            .expect("enqueue fetch");
        let task = lease_preparation(&mut tx, id).await;
        tx.commit().await.expect("commit fetch setup");
        task
    }

    fn destination(&self, lease: JobLease) -> Destination<'_> {
        Destination {
            repo_shard_id: self.repo_shard_id,
            target: &self.target,
            lease,
        }
    }

    async fn precheck(
        &self,
        destination: Destination<'_>,
        submission: Submission<'_>,
    ) -> Result<Precheck, Error> {
        let mut conn = self
            .db
            .db()
            .pool()
            .acquire()
            .await
            .expect("load receipt connection");
        prepare_commit::precheck(&mut conn, destination, submission).await
    }
}

fn attempts(value: u16) -> NonZeroU16 {
    NonZeroU16::new(value).expect("positive fixture attempt budget")
}

fn file(name: &str) -> ResultFile {
    ResultFile {
        name: name.to_owned(),
        size: 7,
        md5: "c4ca4238a0b923820dcc509a6f75849b"
            .parse()
            .expect("valid fixture md5"),
        sha256: "b".repeat(64).parse().expect("valid fixture sha256"),
    }
}
