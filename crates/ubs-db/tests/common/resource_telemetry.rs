use ubs_db::build::jobs::{
    BuildJobRepository, CommitStatus, MatchCursor, PgBuildJobQueue, PgBuildJobs,
};
use ubs_db::build::{BuildError, profiles, telemetry};
use ubs_model::types::{
    BuildOutcome, ExecutionClass, ExecutionProviderPolicy, GrantRecord, JobId, ResourceGrant,
    ResourceProfile, ResourceTelemetry, ResourceVector,
};

use super::paused_runtime::run_with_paused_queue_cleanup;
use super::{DEADLINE, Fixture, LEASE, selector};

fn grant() -> GrantRecord {
    let actual = ResourceGrant {
        charged: ResourceVector {
            cpu_millis: 2_000,
            memory_bytes: 2 << 30,
            disk_bytes: 4 << 30,
        },
        jobs: 2,
        cpu_limit_millis: 3_000,
    };
    GrantRecord {
        attempt: -1,
        pool: "dispatch".into(),

        actual,
        recipe_type: "spec".into(),
        execution_class: ExecutionClass::Kvm,
    }
}

#[tokio::test]
async fn observations_commit_with_result_once_and_preserve_unknowns() {
    let fixture = Fixture::start().await;
    let id = fixture.schedule("usage:flavor", false).await;
    let pool = fixture.test.db().pool();
    let package = "usage:flavor".parse().expect("package flavor");
    let expected = grant();
    let lease = fixture
        .queue
        .claim_priced(
            &selector("session"),
            LEASE,
            "worker",
            &mut MatchCursor::default(),
            |page| {
                assert_eq!(
                    page[0].policy.execution_provider,
                    ExecutionProviderPolicy::Auto
                );
                assert_eq!(page[0].package_name, package);
                Some((id, expected.clone()))
            },
        )
        .await
        .expect("claim priced job")
        .expect("eligible job")
        .item
        .lease;
    let observations = ResourceTelemetry {
        main_cpu_ms: Some(0),
        disk_peak: Some(u64::MAX),
        memory_peak: Some(2048),
        execution_class: Some(ExecutionClass::Container), // Cannot replace the dispatch record.
        ..ResourceTelemetry::default()
    };

    let mut tx = fixture.begin().await;
    assert_eq!(
        PgBuildJobs
            .commit_result_with_telemetry(
                &mut tx,
                lease,
                &BuildOutcome::Failed,
                &[],
                Some(observations.clone()),
                None,
            )
            .await
            .expect("accept result in caller transaction"),
        CommitStatus::Accepted,
    );
    let in_tx = telemetry::package_history(&mut tx, &fixture.target, &package, 5)
        .await
        .expect("read own telemetry write");
    assert_eq!(in_tx[0].job, lease.job);
    tx.rollback().await.expect("roll back result and telemetry");

    let mut conn = pool.acquire().await.expect("history reader");
    assert!(
        telemetry::package_history(&mut conn, &fixture.target, &package, 5)
            .await
            .expect("read after rollback")
            .is_empty()
    );
    let state: String = sqlx::query_scalar("SELECT state FROM build_jobs WHERE id = $1")
        .bind(id.get())
        .fetch_one(&mut *conn)
        .await
        .expect("read original job state");
    assert_eq!(state, "dispatched");

    for (observations, status) in [
        (observations, CommitStatus::Accepted),
        (ResourceTelemetry::default(), CommitStatus::AlreadyCommitted),
    ] {
        let mut tx = fixture.begin().await;
        assert_eq!(
            PgBuildJobs
                .commit_result_with_telemetry(
                    &mut tx,
                    lease,
                    &BuildOutcome::Failed,
                    &[],
                    Some(observations),
                    None,
                )
                .await
                .expect("submit same build result"),
            status,
        );
        tx.commit().await.expect("commit attempt result");
    }

    let [row]: [_; 1] = telemetry::package_history(&mut conn, &fixture.target, &package, 5)
        .await
        .expect("load telemetry history")
        .try_into()
        .expect("one observation, not one per retry");
    assert_eq!(row.outcome, BuildOutcome::Failed);
    assert_eq!(row.grant, Some(expected.actual));
    assert_eq!(row.resolution_reason, None);
    assert_eq!(row.observations.execution_class, Some(ExecutionClass::Kvm));
    assert_eq!(row.observations.recipe_type.as_deref(), Some("spec"));
    assert_eq!(row.observations.main_cpu_ms, Some(0));
    assert_eq!(row.observations.main_wall_ms, None);
    assert_eq!(row.observations.disk_peak, None);
    assert_eq!(row.observations.memory_peak, Some(2048));
    assert_eq!(
        profiles::load_batch(
            &mut conn,
            &fixture.target.arch,
            &[(fixture.target.repository_id, &package)]
        )
        .await
        .unwrap(),
        [None],
        "a failure must not teach the profile"
    );
    drop(conn);
    fixture.close().await;
}

#[tokio::test]
async fn successful_observations_raise_independent_peaks_without_relearning_replays_or_resets() {
    let fixture = Fixture::start().await;
    let package = "peaks:flavor".parse().unwrap();
    let keys = [(fixture.target.repository_id, &package)];
    let observations = |memory_peak, disk_peak| ResourceTelemetry {
        memory_peak,
        disk_peak,
        ..ResourceTelemetry::default()
    };
    let mut first = None;
    for (index, memory, disk, expected) in [
        (
            0,
            Some(400),
            None,
            ResourceProfile {
                memory_peak: Some(400),
                disk_peak: None,
            },
        ),
        (
            1,
            Some(300),
            Some(600),
            ResourceProfile {
                memory_peak: Some(400),
                disk_peak: Some(600),
            },
        ),
        (
            2,
            Some(500),
            Some(100),
            ResourceProfile {
                memory_peak: Some(500),
                disk_peak: Some(600),
            },
        ),
    ] {
        fixture.schedule("peaks:flavor", false).await;
        let lease = fixture.claim_one().await.item.lease;
        let mut tx = fixture.begin().await;
        let usage = observations(memory, disk);
        assert_eq!(
            PgBuildJobs
                .commit_result_with_telemetry(
                    &mut tx,
                    lease,
                    &BuildOutcome::Succeeded,
                    &[],
                    Some(usage.clone()),
                    None
                )
                .await
                .unwrap(),
            CommitStatus::Accepted,
        );
        assert_eq!(
            profiles::load_batch(&mut tx, &fixture.target.arch, &keys)
                .await
                .unwrap(),
            [Some(expected)]
        );
        if index == 0 {
            tx.rollback().await.unwrap();
            tx = fixture.begin().await;
            assert_eq!(
                profiles::load_batch(&mut tx, &fixture.target.arch, &keys)
                    .await
                    .unwrap(),
                [None]
            );
            assert_eq!(
                PgBuildJobs
                    .commit_result_with_telemetry(
                        &mut tx,
                        lease,
                        &BuildOutcome::Succeeded,
                        &[],
                        Some(usage),
                        None
                    )
                    .await
                    .unwrap(),
                CommitStatus::Accepted
            );
            first = Some(lease);
        }
        tx.commit().await.unwrap();
    }
    let mut tx = fixture.begin().await;
    profiles::reset(&mut tx, &fixture.target, &package)
        .await
        .unwrap();
    assert_eq!(
        PgBuildJobs
            .commit_result_with_telemetry(
                &mut tx,
                first.unwrap(),
                &BuildOutcome::Succeeded,
                &[],
                Some(observations(Some(10_000), Some(10_000))),
                None
            )
            .await
            .unwrap(),
        CommitStatus::AlreadyCommitted
    );
    assert_eq!(
        profiles::load_batch(&mut tx, &fixture.target.arch, &keys)
            .await
            .unwrap(),
        [None]
    );
    assert_eq!(
        telemetry::package_history(&mut tx, &fixture.target, &package, 10)
            .await
            .unwrap()
            .len(),
        3
    );
    tx.commit().await.unwrap();
    fixture.close().await;
}

#[tokio::test]
async fn overlapping_peak_writes_merge_the_independent_maxima() -> Result<(), BuildError> {
    let fixture = Fixture::start().await;
    let pool = fixture.test.db().pool();
    let package = "peak-race".parse().expect("test package name");
    let arch = &fixture.target.arch;
    let repository = fixture.target.repository_id;
    fixture.schedule("peak-race", false).await;
    let lease = fixture.claim_one().await.item.lease;

    let mut prior = fixture.begin().await;
    let prior_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *prior)
        .await?;
    sqlx::query(
        "INSERT INTO package_resource_profiles (repository_id, arch, package_name, memory_peak)
         VALUES ($1, $2, $3, 800)",
    )
    .bind(repository)
    .bind(arch.as_str())
    .bind("peak-race")
    .execute(&mut *prior)
    .await?;

    let mut result = fixture.begin().await;
    let result_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *result)
        .await?;
    tokio::time::timeout(DEADLINE, async {
        tokio::try_join!(
            async {
                assert_eq!(
                    PgBuildJobs
                        .commit_result_with_telemetry(
                            &mut result,
                            lease,
                            &BuildOutcome::Succeeded,
                            &[],
                            Some(ResourceTelemetry {
                                memory_peak: Some(400),
                                disk_peak: Some(600),
                                ..ResourceTelemetry::default()
                            }),
                            None,
                        )
                        .await?,
                    CommitStatus::Accepted
                );
                result.commit().await?;
                Ok::<_, BuildError>(())
            },
            async {
                while !sqlx::query_scalar::<_, bool>("SELECT $1 = ANY(pg_blocking_pids($2))")
                    .bind(prior_pid)
                    .bind(result_pid)
                    .fetch_one(pool)
                    .await?
                {
                    tokio::task::yield_now().await;
                }
                prior.commit().await?;
                Ok::<_, BuildError>(())
            },
        )
    })
    .await
    .expect("peak writes complete without a deadlock")?;

    let mut conn = pool.acquire().await?;
    assert_eq!(
        profiles::load_batch(&mut conn, arch, &[(repository, &package)]).await?,
        [Some(ResourceProfile {
            memory_peak: Some(800),
            disk_peak: Some(600),
        })]
    );
    drop(conn);
    fixture.close().await;
    Ok(())
}

#[tokio::test]
async fn repository_delete_can_wait_on_a_result_commit_without_leaking_telemetry() {
    let fixture = Fixture::start().await;
    let id = fixture.schedule("removed", false).await;
    let lease = fixture.claim_one().await.item.lease;

    // Establish the two sides of the potentially inverted lock order before
    // running the repository delete and telemetry insert concurrently.
    let mut result = fixture.begin().await;
    sqlx::query("SELECT id FROM build_jobs WHERE id = $1 FOR UPDATE")
        .bind(id.get())
        .execute(&mut *result)
        .await
        .expect("lock job");
    let mut delete = fixture.begin().await;
    sqlx::query("SELECT id FROM repositories WHERE id = $1 FOR UPDATE")
        .bind(fixture.target.repository_id)
        .execute(&mut *delete)
        .await
        .expect("lock repository");
    tokio::time::timeout(DEADLINE, async {
        tokio::join!(
            async {
                assert_eq!(
                    PgBuildJobs
                        .commit_result_with_telemetry(
                            &mut result,
                            lease,
                            &BuildOutcome::Succeeded,
                            &[],
                            Some(ResourceTelemetry {
                                memory_peak: Some(128),
                                ..ResourceTelemetry::default()
                            }),
                            None,
                        )
                        .await
                        .expect("commit without locking the repository"),
                    CommitStatus::Accepted,
                );
                result.commit().await.expect("publish attempt");
            },
            async {
                let deleted = sqlx::query("DELETE FROM repositories WHERE id = $1")
                    .bind(fixture.target.repository_id)
                    .execute(&mut *delete)
                    .await
                    .expect("delete waits for job before removing telemetry");
                assert_eq!(deleted.rows_affected(), 1);
                delete.commit().await.expect("publish deletion");
            }
        )
    })
    .await
    .expect("repository removal and result commit must not deadlock");
    let rows: (i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM build_resource_telemetry), (SELECT count(*) FROM package_resource_profiles)")
        .fetch_one(fixture.test.db().pool())
        .await
        .expect("count telemetry after delete");
    assert_eq!(rows, (0, 0));
    fixture.close().await;
}

#[tokio::test]
async fn rejected_out_of_page_price_releases_row_before_next_claim() {
    let fixture = Fixture::start().await;
    let id = fixture.schedule("out-of-page", false).await;
    let (paused_runtime, rejected) =
        run_with_paused_queue_cleanup(&fixture.test, move |db| async move {
            PgBuildJobQueue::new(&db)
                .claim_priced(
                    &selector("rejected"),
                    LEASE,
                    "worker",
                    &mut MatchCursor::default(),
                    |page| {
                        assert!(
                            page.iter().any(|candidate| candidate.id == id),
                            "the rejected price must run with job {id:?} in its locked page"
                        );
                        Some((JobId::new(id.get() + 1), grant()))
                    },
                )
                .await
        })
        .await;
    assert!(
        matches!(rejected, Err(BuildError::InvalidInput)),
        "pricing an out-of-page job must return InvalidInput, got {rejected:?}"
    );
    let claimed = fixture
        .queue
        .claim_priced(
            &selector("alternate"),
            LEASE,
            "worker",
            &mut MatchCursor::default(),
            |page| page.first().map(|candidate| (candidate.id, grant())),
        )
        .await
        .expect("claim priced work from an independent database connection")
        .expect("the next claim must not skip the job after its price was rejected");
    assert_eq!(
        claimed.item.lease.job.id, id,
        "claim the same scheduled job"
    );

    drop(paused_runtime);
    fixture.close().await;
}

#[tokio::test]
async fn claims_fence_grants_by_attempt() {
    let fixture = Fixture::start().await;
    let id = fixture.schedule("grant-attempt", false).await;
    let pool = fixture.test.db().pool();
    let mut cursor = MatchCursor::default();
    let first = fixture
        .queue
        .claim_priced(&selector("session"), LEASE, "worker", &mut cursor, |page| {
            assert_eq!(page[0].id, id);
            Some((id, grant()))
        })
        .await
        .expect("claim with grant")
        .expect("one job")
        .item
        .lease;
    let mut tx = fixture.begin().await;
    let record = PgBuildJobs
        .resource_grant(&mut tx, first.job)
        .await
        .expect("read attempt grant")
        .expect("grant stored with claim");
    assert_eq!(record.attempt, 1);
    PgBuildJobs.release(&mut tx, first).await.expect("requeue");
    let old_lease: i64 = sqlx::query_scalar(
        "UPDATE build_jobs SET state = 'dispatched', attempt = attempt + 1,
             lease_id = nextval('build_job_lease_seq'), lease_expires_at = now() + interval '1 minute',
             session_id = 'legacy', worker_id = 'worker'
         WHERE id = $1 RETURNING lease_id",
    )
    .bind(id.get())
    .fetch_one(&mut *tx)
    .await
    .expect("old dispatcher updates no sizing fields");
    let legacy = ubs_db::build::jobs::JobLease::from_wire(
        id.get().try_into().expect("positive job ID"),
        2,
        old_lease.try_into().expect("positive lease ID"),
    )
    .expect("legacy lease");
    assert!(
        PgBuildJobs
            .resource_grant(&mut tx, legacy.job)
            .await
            .expect("load grant after legacy assignment")
            .is_none()
    );
    PgBuildJobs.release(&mut tx, legacy).await.expect("requeue");
    tx.commit().await.expect("publish releases");

    let third = fixture.claim_one().await.item.lease;
    assert_eq!(third.job.attempt.get(), 3);
    let cleared: bool =
        sqlx::query_scalar("SELECT resource_grant IS NULL FROM build_jobs WHERE id = $1")
            .bind(id.get())
            .fetch_one(pool)
            .await
            .expect("read grant after unpriced assignment");
    assert!(cleared);
    fixture.close().await;
}
