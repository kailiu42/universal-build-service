#![cfg(feature = "testing")]

use std::collections::BTreeMap;
use std::error::Error;
use std::time::Duration;

use sqlx::migrate::Migrator;
use sqlx::{Acquire, PgConnection, PgPool, PgTransaction};
use tokio::time::timeout;
use ubs_db::build::diagnostics::{
    DecisionEvidence, DecisionInput, SchedulerReason, store_decisions, store_decisions_with_reasons,
};
use ubs_db::build::jobs::{
    BuildJobRepository, CancelMode, CancelOutcome, JobAttempt, NewBuildJob, PgBuildJobs,
};
use ubs_db::build::meta::meta_md5;
use ubs_db::build::prpa_state::{
    DecisionGeneration, PackStatusSnapshot, PackageStatus, PgPrpaState, PrpaState,
    PrpaStateRepository, PrpaStateUpdate,
};
use ubs_db::build::reasons::{BuildReason, PackageChange, ReasonWrite, current_build_reason};
use ubs_db::build::{BuildError, SchedulerEpoch, Target};
use ubs_db::leader::{LeaderElector, Leadership};
use ubs_db::testing::TestDb;
use ubs_model::types::{Attempt, JobId, MultibuildName, PackageCode, RepoStateCode, Rev, SrcMd5};

type TestResult = Result<(), Box<dyn Error>>;

const INITIAL_SRC: &str = "900150983cd24fb0d6963f7d28e17f72";
const NEXT_SRC: &str = "fedcba9876543210fedcba9876543210";

struct Catalog {
    target: Target,
    other_repo: Target,
    other_arch: Target,
    source_project: i64,
    source_id: i64,
    local_id: i64,
}

impl Catalog {
    async fn seed(pool: &PgPool) -> Result<Self, sqlx::Error> {
        let (local_project, source_project, standard, alternate) = sqlx::query_as(
            "WITH shards AS (
                 INSERT INTO storage_shards (kind, name, internal_url, external_url)
                 VALUES ('src', 'source', 'https://src.test', 'https://src.test'),
                        ('repo', 'results', 'https://repo.test', 'https://repo.test')
                 RETURNING id, kind
             ), projects AS (
                 INSERT INTO projects (name, src_shard_id, repo_shard_id)
                 SELECT p.name, src.id, repo.id FROM (VALUES ('Build'), ('Source')) p(name),
                     shards src, shards repo WHERE src.kind = 'src' AND repo.kind = 'repo'
                 RETURNING id, name
             ), repos AS (
                 INSERT INTO repositories (project_id, name)
                 SELECT p.id, r.name FROM projects p, (VALUES ('standard'), ('alternate')) r(name)
                 WHERE p.name = 'Build' RETURNING id, name
             )
             SELECT dst.id, src.id, standard.id, alternate.id
             FROM projects dst, projects src, repos standard, repos alternate
             WHERE dst.name = 'Build' AND src.name = 'Source'
               AND standard.name = 'standard' AND alternate.name = 'alternate'",
        )
        .fetch_one(pool)
        .await?;
        sqlx::query(
            "INSERT INTO repository_architectures (repository_id, arch, position)
             VALUES ($1, 'x86_64', 0), ($1, 'aarch64', 1), ($2, 'x86_64', 0)",
        )
        .bind(standard)
        .bind(alternate)
        .execute(pool)
        .await?;
        sqlx::query(
            "INSERT INTO project_links (project_id, position, linked_project_id) VALUES ($1, 0, $2)",
        )
        .bind(local_project)
        .bind(source_project)
        .execute(pool)
        .await?;
        Ok(Self {
            target: target(standard, "x86_64"),
            other_repo: target(alternate, "x86_64"),
            other_arch: target(standard, "aarch64"),
            source_project,
            source_id: insert_package(pool, source_project).await?,
            local_id: insert_package(pool, local_project).await?,
        })
    }
}

fn target(repository_id: i64, arch: &str) -> Target {
    Target {
        repository_id,
        arch: arch.parse().expect("valid fixture architecture"),
    }
}

async fn insert_package(pool: &PgPool, project: i64) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("INSERT INTO packages (project_id, name) VALUES ($1, 'tool') RETURNING id")
        .bind(project)
        .fetch_one(pool)
        .await
}

async fn elect(test: &TestDb, target: &Target, owner: &str) -> (Leadership, SchedulerEpoch) {
    let elector = LeaderElector::new(test.db());
    let election = SchedulerEpoch::election_name(&target.arch);
    let leader = timeout(Duration::from_secs(5), async {
        loop {
            if let Some(leader) = elector
                .acquire(&election, owner)
                .await
                .expect("elect scheduler")
            {
                break leader;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("scheduler election completes");
    let epoch = SchedulerEpoch {
        arch: target.arch.clone(),
        epoch: leader.epoch(),
    };
    (leader, epoch)
}

#[derive(Clone, Copy)]
struct Scope<'a> {
    target: &'a Target,
    package_id: i64,
    name: &'a MultibuildName,
}

impl<'scope> Scope<'scope> {
    async fn enqueue(
        self,
        tx: &mut PgTransaction<'_>,
        epoch: &SchedulerEpoch,
        source: &SrcMd5,
    ) -> Result<JobId, BuildError> {
        PgBuildJobs
            .create_with_producer(
                tx,
                epoch,
                NewBuildJob {
                    target: self.target,
                    package_name: self.name,
                    job_name: self.name.as_str(),
                    srcmd5: source,
                    verifymd5: None,
                    rev: None,
                    versrel: "1-1",
                    recipe_type: None,
                    recipe_max_jobs: None,
                    bcnt: 1,
                    reason: None,
                    buildinfo: "<buildinfo/>",
                    meta: "",
                    meta_md5: &meta_md5(""),
                    sign: false,
                    dispatch_score: 0.0,
                },
                self.package_id,
            )
            .await
    }

    fn write<'a>(self, job_id: JobId, reason: &'a BuildReason) -> ReasonWrite<'a>
    where
        'scope: 'a,
    {
        ReasonWrite {
            package_id: self.package_id,
            package_name: self.name,
            job_id,
            reason,
        }
    }

    async fn reason(self, conn: &mut PgConnection) -> Result<Option<BuildReason>, BuildError> {
        current_build_reason(conn, self.target, self.package_id, self.name).await
    }
}

fn update(details: &str, names: &[&MultibuildName]) -> PrpaStateUpdate {
    PrpaStateUpdate {
        state: RepoStateCode::Building,
        details: Some(details.into()),
        dirty: false,
        packstatus: PackStatusSnapshot {
            format: 1,
            packages: names
                .iter()
                .map(|&name| {
                    (
                        name.clone(),
                        PackageStatus {
                            code: PackageCode::Scheduled,
                            details: None,
                        },
                    )
                })
                .collect(),
        },
        lastcheck: None,
    }
}

fn reason(explain: &str, time: i64) -> BuildReason {
    BuildReason {
        explain: explain.into(),
        time,
        oldsource: None,
        packagechange: Vec::new(),
    }
}

fn replacement(oldsource: SrcMd5) -> BuildReason {
    let repeated = PackageChange {
        change: "md5sum".into(),
        key: "libz".into(),
    };
    BuildReason {
        explain: "dependency and source changes".into(),
        time: 3_800_000_000,
        oldsource: Some(oldsource),
        packagechange: vec![
            repeated.clone(),
            PackageChange {
                change: "added".into(),
                key: "liba".into(),
            },
            repeated,
        ],
    }
}

async fn publish(
    tx: &mut PgTransaction<'_>,
    epoch: &SchedulerEpoch,
    target: &Target,
    base: Option<DecisionGeneration>,
    update: &PrpaStateUpdate,
    reasons: &[ReasonWrite<'_>],
) -> Result<bool, BuildError> {
    store_decisions_with_reasons(tx, epoch, target, base, update, &BTreeMap::new(), reasons).await
}

async fn snapshot(conn: &mut PgConnection, target: &Target) -> Result<PrpaState, BuildError> {
    Ok(PgPrpaState
        .load(conn, target)
        .await?
        .expect("existing snapshot"))
}

async fn cancel(
    tx: &mut PgTransaction<'_>,
    epoch: &SchedulerEpoch,
    id: JobId,
) -> Result<(), BuildError> {
    assert!(matches!(
        PgBuildJobs
            .cancel(
                tx,
                epoch,
                JobAttempt {
                    id,
                    attempt: Attempt::new(0),
                },
                CancelMode::Discard,
            )
            .await?,
        CancelOutcome::Cancelled
    ));
    Ok(())
}

async fn job_exists(conn: &mut PgConnection, id: JobId) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT EXISTS (SELECT FROM build_jobs WHERE id = $1)")
        .bind(id.get())
        .fetch_one(conn)
        .await
}

#[tokio::test]
async fn migration_preserves_existing_snapshot_and_job_without_inventing_a_reason() -> TestResult {
    static MIGRATOR: Migrator = sqlx::migrate!("./migrations");
    let test = TestDb::empty().await;
    let pool = test.db().pool();
    MIGRATOR.run_to(20261229000800, pool).await?;
    let catalog = Catalog::seed(pool).await?;
    let (leader, epoch) = elect(&test, &catalog.target, "legacy").await;
    let name = "tool:debug".parse()?;
    let scope = Scope {
        target: &catalog.target,
        package_id: catalog.source_id,
        name: &name,
    };
    let initial = update("legacy snapshot", &[&name]);
    let mut tx = pool.begin().await?;
    let job = scope
        .enqueue(&mut tx, &epoch, &INITIAL_SRC.parse()?)
        .await?;
    assert!(
        PgPrpaState
            .store_if_changed(&mut tx, &epoch, scope.target, &initial)
            .await?
    );
    let before = snapshot(&mut tx, scope.target).await?;
    tx.commit().await?;

    MIGRATOR.run_to(20261229000900, pool).await?;
    let mut conn = pool.acquire().await?;
    assert_eq!(snapshot(&mut conn, scope.target).await?, before);
    assert!(job_exists(&mut conn, job).await?);
    assert_eq!(scope.reason(&mut conn).await?, None);

    let mut tx = conn.begin().await?;
    assert!(matches!(
        publish(
            &mut tx,
            &epoch,
            scope.target,
            Some(before.generation),
            &initial,
            &[scope.write(job, &reason("not a new enqueue", 1))],
        )
        .await,
        Err(BuildError::InvalidInput)
    ));
    tx.rollback().await?;
    assert_eq!(scope.reason(&mut conn).await?, None);
    drop((conn, leader));
    test.close().await;
    Ok(())
}

#[tokio::test]
async fn reasons_are_scoped_by_package_instance_flavor_repository_and_arch() -> TestResult {
    let test = TestDb::start().await;
    let pool = test.db().pool();
    let catalog = Catalog::seed(pool).await?;
    let (leader, epoch) = elect(&test, &catalog.target, "primary").await;
    let (arm_leader, arm_epoch) = elect(&test, &catalog.other_arch, "arm").await;
    let name = "tool:debug".parse()?;
    let base = "tool".parse()?;
    let sibling = "tool:tests".parse()?;
    let scope = Scope {
        target: &catalog.target,
        package_id: catalog.source_id,
        name: &name,
    };
    let local = Scope {
        package_id: catalog.local_id,
        ..scope
    };
    let base_scope = Scope {
        name: &base,
        ..scope
    };
    let repo_scope = Scope {
        target: &catalog.other_repo,
        ..scope
    };
    let arm_scope = Scope {
        target: &catalog.other_arch,
        ..scope
    };
    let source = INITIAL_SRC.parse()?;
    let mut conn = pool.acquire().await?;

    let first = reason("first linked flavor", 1);
    let state = update("linked flavor", &[&name]);
    let mut tx = conn.begin().await?;
    let first_job = scope.enqueue(&mut tx, &epoch, &source).await?;
    assert!(
        publish(
            &mut tx,
            &epoch,
            scope.target,
            None,
            &state,
            &[scope.write(first_job, &first)],
        )
        .await?
    );
    tx.commit().await?;
    for absent in [
        local,
        base_scope,
        repo_scope,
        arm_scope,
        Scope {
            name: &sibling,
            ..scope
        },
    ] {
        assert_eq!(absent.reason(&mut conn).await?, None);
    }

    let together = [&name, &base];
    let flavored = [&name];
    let mut expected = Vec::new();
    for (other, other_epoch, explain) in [
        (repo_scope, &epoch, "alternate repository"),
        (arm_scope, &arm_epoch, "other architecture"),
        (base_scope, &epoch, "non-flavored build"),
    ] {
        let (generation, names) = if other.target == scope.target {
            (
                Some(snapshot(&mut conn, other.target).await?.generation),
                together.as_slice(),
            )
        } else {
            (None, flavored.as_slice())
        };
        let new_reason = reason(explain, 2);
        let mut tx = conn.begin().await?;
        let job = other.enqueue(&mut tx, other_epoch, &source).await?;
        assert!(
            publish(
                &mut tx,
                other_epoch,
                other.target,
                generation,
                &update(explain, names),
                &[other.write(job, &new_reason)],
            )
            .await?
        );
        tx.commit().await?;
        expected.push((other, new_reason));
    }
    for (other, wanted) in expected {
        assert_eq!(other.reason(&mut conn).await?.as_ref(), Some(&wanted));
    }
    assert_eq!(scope.reason(&mut conn).await?.as_ref(), Some(&first));
    assert_eq!(local.reason(&mut conn).await?, None);

    sqlx::query("UPDATE packages SET deleted_at = now() WHERE id = $1")
        .bind(scope.package_id)
        .execute(&mut *conn)
        .await?;
    assert_eq!(scope.reason(&mut conn).await?, None);
    let recreated = Scope {
        package_id: insert_package(pool, catalog.source_project).await?,
        ..scope
    };
    assert_ne!(scope.package_id, recreated.package_id);
    assert_eq!(recreated.reason(&mut conn).await?, None);
    let new_reason = reason("recreated source", 3);
    let generation = snapshot(&mut conn, scope.target).await?.generation;
    let mut tx = conn.begin().await?;
    cancel(&mut tx, &epoch, first_job).await?;
    let job = recreated.enqueue(&mut tx, &epoch, &source).await?;
    assert!(
        publish(
            &mut tx,
            &epoch,
            recreated.target,
            Some(generation),
            &update("recreated", &[&name]),
            &[recreated.write(job, &new_reason)],
        )
        .await?
    );
    tx.commit().await?;
    assert_eq!(recreated.reason(&mut conn).await?, Some(new_reason));
    assert_eq!(scope.reason(&mut conn).await?, None);
    assert_eq!(local.reason(&mut conn).await?, None);
    drop((conn, leader, arm_leader));
    test.close().await;
    Ok(())
}

#[tokio::test]
async fn ineligible_jobs_cannot_publish_a_reason() -> TestResult {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Case {
        PriorEnqueue,
        Repository,
        SourceId,
        Flavor,
        MissingJob,
        Epoch,
        SccCandidate,
        Cancelled,
        CancelRequested,
        Retried,
        AbsentPackage,
        Duplicate,
    }
    use Case::*;

    let test = TestDb::start().await;
    let pool = test.db().pool();
    let catalog = Catalog::seed(pool).await?;
    let (leader, epoch) = elect(&test, &catalog.target, "primary").await;
    let name = "tool:debug".parse()?;
    let sibling = "tool:tests".parse()?;
    let scope = Scope {
        target: &catalog.target,
        package_id: catalog.source_id,
        name: &name,
    };
    let source = INITIAL_SRC.parse()?;
    let mut writer = pool.acquire().await?;
    let mut reader = pool.acquire().await?;
    let base = update("before", &[&name, &sibling]);
    let original = reason("first build", 1);
    let mut tx = writer.begin().await?;
    let reused_job = scope.enqueue(&mut tx, &epoch, &source).await?;
    assert!(
        publish(
            &mut tx,
            &epoch,
            scope.target,
            None,
            &base,
            &[scope.write(reused_job, &original)],
        )
        .await?
    );
    tx.commit().await?;
    let before = snapshot(&mut reader, scope.target).await?;
    let replacement = reason("must not be written", 2);

    let cases = [
        PriorEnqueue,
        Repository,
        SourceId,
        Flavor,
        MissingJob,
        Epoch,
        SccCandidate,
        Cancelled,
        CancelRequested,
        Retried,
        AbsentPackage,
        Duplicate,
    ];
    for (dirty, case) in [false, true]
        .into_iter()
        .flat_map(|dirty| cases.into_iter().map(move |case| (dirty, case)))
    {
        let mut tx = writer.begin().await?;
        let mut proposed = update("proposed", &[&name, &sibling]);
        proposed.dirty = dirty;
        let mut claimed = scope;
        let job = if case == PriorEnqueue {
            reused_job
        } else {
            cancel(&mut tx, &epoch, reused_job).await?;
            let enqueue_scope = if case == Repository {
                Scope {
                    target: &catalog.other_repo,
                    ..scope
                }
            } else {
                scope
            };
            enqueue_scope.enqueue(&mut tx, &epoch, &source).await?
        };
        let mut job_id = job;
        match case {
            SourceId => claimed.package_id = catalog.local_id,
            Flavor => claimed.name = &sibling,
            MissingJob => job_id = JobId::new(i64::MAX),
            AbsentPackage => {
                proposed.packstatus.packages.remove(&name);
            }
            Cancelled => cancel(&mut tx, &epoch, job).await?,
            Epoch | SccCandidate | CancelRequested | Retried => {
                // Isolate the disqualifying field while keeping the real producer binding.
                sqlx::query(match case {
                    Epoch => "UPDATE build_jobs SET epoch = epoch + 1 WHERE id = $1",
                    SccCandidate => "UPDATE build_jobs SET scc_generation = 1 WHERE id = $1",
                    CancelRequested => {
                        "UPDATE build_jobs SET cancel_requested_at = now(), cancel_mode = 'discard'
                         WHERE id = $1"
                    }
                    Retried => "UPDATE build_jobs SET attempt = 1 WHERE id = $1",
                    _ => unreachable!(),
                })
                .bind(job.get())
                .execute(&mut *tx)
                .await?;
            }
            PriorEnqueue | Repository | Duplicate => {}
        }
        let writes = [
            claimed.write(job_id, &replacement),
            claimed.write(job_id, &replacement),
        ];
        let outcome = publish(
            &mut tx,
            &epoch,
            scope.target,
            Some(before.generation),
            &proposed,
            &writes[..if case == Duplicate { 2 } else { 1 }],
        )
        .await;
        assert!(
            matches!(outcome, Err(BuildError::InvalidInput)),
            "{case:?} with dirty={dirty}: {outcome:?}"
        );
        tx.rollback().await?;
        assert_eq!(
            snapshot(&mut reader, scope.target).await?,
            before,
            "{case:?}"
        );
        assert_eq!(scope.reason(&mut reader).await?.as_ref(), Some(&original));
        if matches!(case, SourceId | Flavor) {
            assert_eq!(claimed.reason(&mut reader).await?, None, "{case:?}");
        }
        assert_eq!(
            job_exists(&mut reader, job).await?,
            job == reused_job,
            "{case:?}"
        );
    }
    drop((writer, reader, leader));
    test.close().await;
    Ok(())
}

#[tokio::test]
async fn reason_publication_is_atomic_and_fenced_and_survives_recheck_and_purge() -> TestResult {
    let test = TestDb::start().await;
    let pool = test.db().pool();
    let catalog = Catalog::seed(pool).await?;
    let (leader, epoch) = elect(&test, &catalog.target, "primary").await;
    let name = "tool:debug".parse()?;
    let scope = Scope {
        target: &catalog.target,
        package_id: catalog.source_id,
        name: &name,
    };
    let old_source: SrcMd5 = INITIAL_SRC.parse()?;
    let new_source = NEXT_SRC.parse()?;
    let old_reason = reason("first build", 10);
    let new_reason = replacement(old_source.clone());
    let old_update = update("first snapshot", &[&name]);
    let dirty_update = PrpaStateUpdate {
        dirty: true,
        ..update("second snapshot", &[&name])
    };
    let mut writer = pool.acquire().await?;
    let mut reader = pool.acquire().await?;
    let mut tx = writer.begin().await?;
    let old_job = scope.enqueue(&mut tx, &epoch, &old_source).await?;
    assert!(
        publish(
            &mut tx,
            &epoch,
            scope.target,
            None,
            &old_update,
            &[scope.write(old_job, &old_reason)],
        )
        .await?
    );
    assert_eq!(scope.reason(&mut reader).await?, None);
    assert!(PgPrpaState.load(&mut reader, scope.target).await?.is_none());
    assert!(!job_exists(&mut reader, old_job).await?);
    tx.commit().await?;
    let old_snapshot = snapshot(&mut reader, scope.target).await?;
    assert_eq!(old_snapshot.content, old_update);
    assert_eq!(scope.reason(&mut reader).await?.as_ref(), Some(&old_reason));
    assert!(job_exists(&mut reader, old_job).await?);

    let input = DecisionInput {
        rev: Rev::new(2),
        version: "1".repeat(64).parse()?,
    };
    let observations = [SchedulerReason::MissingProvider {
        capability: "libmissing.so".into(),
        constraint: None,
    }];
    let evidence = BTreeMap::from([(
        name.clone(),
        DecisionEvidence {
            input: &input,
            reasons: &observations,
            job: None,
        },
    )]);
    for with_reason in [false, true] {
        let mut tx = writer.begin().await?;
        let writes = if with_reason {
            cancel(&mut tx, &epoch, old_job).await?;
            let new_job = scope.enqueue(&mut tx, &epoch, &new_source).await?;
            Some(scope.write(new_job, &new_reason))
        } else {
            None
        };
        assert!(matches!(
            store_decisions_with_reasons(
                &mut tx,
                &epoch,
                scope.target,
                Some(old_snapshot.generation),
                &dirty_update,
                &evidence,
                writes.as_slice(),
            )
            .await,
            Err(BuildError::InvalidInput)
        ));
        tx.rollback().await?;
        assert_eq!(snapshot(&mut reader, scope.target).await?, old_snapshot);
        assert_eq!(scope.reason(&mut reader).await?.as_ref(), Some(&old_reason));
        if let Some(entry) = writes {
            assert!(!job_exists(&mut reader, entry.job_id).await?);
        }
    }

    let mut committed_job = None;
    for commit in [false, true] {
        let mut tx = writer.begin().await?;
        cancel(&mut tx, &epoch, old_job).await?;
        // Enqueues inside a savepoint belong to the same publishing transaction.
        let mut savepoint = tx.begin().await?;
        let new_job = scope.enqueue(&mut savepoint, &epoch, &new_source).await?;
        savepoint.commit().await?;
        assert!(
            publish(
                &mut tx,
                &epoch,
                scope.target,
                Some(old_snapshot.generation),
                &dirty_update,
                &[scope.write(new_job, &new_reason)],
            )
            .await?
        );
        assert_eq!(scope.reason(&mut tx).await?.as_ref(), Some(&new_reason));
        assert_eq!(scope.reason(&mut reader).await?.as_ref(), Some(&old_reason));
        assert_eq!(snapshot(&mut reader, scope.target).await?, old_snapshot);
        assert!(!job_exists(&mut reader, new_job).await?);
        if commit {
            tx.commit().await?;
            committed_job = Some(new_job);
        } else {
            tx.rollback().await?;
            assert_eq!(scope.reason(&mut reader).await?.as_ref(), Some(&old_reason));
            assert_eq!(snapshot(&mut reader, scope.target).await?, old_snapshot);
            assert!(!job_exists(&mut reader, new_job).await?);
        }
    }
    let new_job = committed_job.expect("committed replacement");
    let new_snapshot = snapshot(&mut reader, scope.target).await?;
    assert_eq!(new_snapshot.content, dirty_update);
    assert_eq!(scope.reason(&mut reader).await?.as_ref(), Some(&new_reason));
    assert!(job_exists(&mut reader, new_job).await?);

    let mut tx = writer.begin().await?;
    cancel(&mut tx, &epoch, new_job).await?;
    let losing_job = scope.enqueue(&mut tx, &epoch, &old_source).await?;
    assert!(matches!(
        publish(
            &mut tx,
            &epoch,
            scope.target,
            Some(old_snapshot.generation),
            &dirty_update,
            &[scope.write(losing_job, &old_reason)],
        )
        .await,
        Err(BuildError::Conflict)
    ));
    tx.rollback().await?;
    assert!(!job_exists(&mut reader, losing_job).await?);
    assert_eq!(snapshot(&mut reader, scope.target).await?, new_snapshot);
    assert_eq!(scope.reason(&mut reader).await?.as_ref(), Some(&new_reason));

    drop(leader);
    let (successor, successor_epoch) = elect(&test, scope.target, "successor").await;
    let mut tx = writer.begin().await?;
    cancel(&mut tx, &successor_epoch, new_job).await?;
    let losing_job = scope
        .enqueue(&mut tx, &successor_epoch, &old_source)
        .await?;
    assert!(matches!(
        publish(
            &mut tx,
            &epoch,
            scope.target,
            Some(new_snapshot.generation),
            &dirty_update,
            &[scope.write(losing_job, &old_reason)],
        )
        .await,
        Err(BuildError::Fenced)
    ));
    tx.rollback().await?;
    assert!(!job_exists(&mut reader, losing_job).await?);
    assert_eq!(snapshot(&mut reader, scope.target).await?, new_snapshot);
    assert_eq!(scope.reason(&mut reader).await?.as_ref(), Some(&new_reason));

    let mut tx = writer.begin().await?;
    assert!(
        !store_decisions(
            &mut tx,
            &successor_epoch,
            scope.target,
            Some(new_snapshot.generation),
            &dirty_update,
            &BTreeMap::new(),
        )
        .await?
    );
    tx.commit().await?;
    assert_eq!(scope.reason(&mut reader).await?.as_ref(), Some(&new_reason));
    let no_op = snapshot(&mut reader, scope.target).await?;
    assert_eq!(no_op.checked_at, new_snapshot.checked_at);
    let mut tx = writer.begin().await?;
    assert!(
        publish(
            &mut tx,
            &successor_epoch,
            scope.target,
            Some(no_op.generation),
            &update("empty recheck", &[]),
            &[],
        )
        .await?
    );
    tx.commit().await?;
    assert!(!snapshot(&mut reader, scope.target).await?.content.dirty);
    assert_eq!(scope.reason(&mut reader).await?.as_ref(), Some(&new_reason));

    let mut tx = writer.begin().await?;
    cancel(&mut tx, &successor_epoch, new_job).await?;
    let cutoff = sqlx::query_scalar("SELECT clock_timestamp() + interval '1 day'")
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(PgBuildJobs.purge_terminal(&mut tx, cutoff).await?, 2);
    tx.commit().await?;
    assert!(!job_exists(&mut reader, new_job).await?);
    assert_eq!(scope.reason(&mut reader).await?, Some(new_reason));
    drop((reader, writer, successor));
    test.close().await;
    Ok(())
}

#[tokio::test]
async fn missing_reason_is_distinct_from_decode_and_database_errors() -> TestResult {
    let test = TestDb::start().await;
    let pool = test.db().pool();
    let catalog = Catalog::seed(pool).await?;
    let (leader, epoch) = elect(&test, &catalog.target, "primary").await;
    let name = "tool:debug".parse()?;
    let scope = Scope {
        target: &catalog.target,
        package_id: catalog.source_id,
        name: &name,
    };
    let mut conn = pool.acquire().await?;
    assert_eq!(scope.reason(&mut conn).await?, None);
    let mut tx = conn.begin().await?;
    let job = scope
        .enqueue(&mut tx, &epoch, &INITIAL_SRC.parse()?)
        .await?;
    assert!(
        publish(
            &mut tx,
            &epoch,
            scope.target,
            None,
            &update("first snapshot", &[&name]),
            &[scope.write(job, &reason("first build", 1))],
        )
        .await?
    );
    tx.commit().await?;

    let mut tx = conn.begin().await?;
    sqlx::query("UPDATE package_build_reasons SET packagechange = '[{\"change\": 1}]'::jsonb")
        .execute(&mut *tx)
        .await?;
    assert!(matches!(
        scope.reason(&mut tx).await,
        Err(BuildError::Database(sqlx::Error::ColumnDecode { .. }))
    ));
    tx.rollback().await?;

    let mut tx = conn.begin().await?;
    sqlx::query("ALTER TABLE package_build_reasons RENAME TO unavailable_build_reasons")
        .execute(&mut *tx)
        .await?;
    let error = scope
        .reason(&mut tx)
        .await
        .expect_err("missing relation is not a missing reason");
    assert!(matches!(
        error,
        BuildError::Database(sqlx::Error::Database(error)) if error.code().as_deref() == Some("42P01")
    ));
    tx.rollback().await?;
    assert_eq!(
        scope.reason(&mut conn).await?,
        Some(reason("first build", 1))
    );
    drop((conn, leader));
    test.close().await;
    Ok(())
}
