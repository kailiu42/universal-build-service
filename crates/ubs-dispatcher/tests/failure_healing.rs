#![cfg(feature = "testing")]

mod common;

use std::time::Duration;

use common::{DEADLINE, Fixture, Replica, assigned, failed_result, reply, resume};
use tokio::time::{sleep, timeout};
use tonic::Code;
use ubs_db::build::jobs::{BuildJobState, CancelMode, JobLease, PgBuildJobs};
use ubs_db::build::telemetry::{TelemetryRow, package_history};
use ubs_db::testing::expire_build_job_lease;
use ubs_dispatcher::testing::{
    FakeWorker, WORKER_BEARER, free_resources, hello, lane_hooks, offer, rpc_request, set_provider,
};
use ubs_model::types::{
    BuildOutcome, DiskClass, ExecutionProvider, ExecutionProviderPolicy, FailureClass, JobId,
    PackageFormat, ResourcePolicy,
};
use ubs_proto::worker::v1::{
    AssignJob, CommitResultStatus, ExecutionClass, JobFinished, JobOutcome, JobStarted, Ready,
    ResourceTelemetry, ResourceVector, session_request::Message, session_response,
};

const GIB: u64 = 1 << 30;

fn variable_memory_worker(id: &str) -> ubs_proto::worker::v1::Hello {
    let mut profile = hello(id, 1);
    set_provider(
        &mut profile,
        ExecutionProvider::Podman,
        ExecutionClass::Container,
    );
    profile.sandbox = "podman".into();
    let mut disk = offer("x86_64", PackageFormat::Rpm, false);
    disk.disk_classes = vec![DiskClass::Fixed { bytes: 20 * GIB }];
    profile.offers = vec![ubs_proto::execution::encode_offer(&disk)];
    profile
}

async fn connect(replica: &Replica, id: &str) -> FakeWorker {
    replica
        .connect(WORKER_BEARER, variable_memory_worker(id))
        .await
        .0
}

async fn ready(worker: &FakeWorker, free: ResourceVector) -> anyhow::Result<()> {
    worker
        .send(Message::Ready(Ready {
            free_slots: 1,
            free: Some(free),
        }))
        .await?;
    Ok(())
}

async fn next(fixture: &Fixture, worker: &mut FakeWorker, id: JobId) -> anyhow::Result<AssignJob> {
    ready(worker, free_resources(1)).await?;
    let assignment = assigned(worker).await;
    assert_eq!(assignment.job_id, id.get().cast_unsigned());
    worker
        .send(Message::JobStarted(JobStarted {
            job_id: assignment.job_id,
            attempt: assignment.attempt,
            slot: 0,
        }))
        .await?;
    timeout(DEADLINE, async {
        while fixture.location(id).await.state != BuildJobState::Building {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    Ok(assignment)
}

async fn submit(
    replica: &Replica,
    assignment: &AssignJob,
    outcome: JobOutcome,
    sample: Option<ResourceTelemetry>,
) -> Result<i32, tonic::Status> {
    let mut request = failed_result(assignment);
    request.outcome = outcome.into();
    request.telemetry = sample;
    let request = rpc_request(request, WORKER_BEARER, Some(&assignment.capability_token))
        .expect("valid test capability");
    timeout(DEADLINE, replica.rpc().commit_result(request))
        .await
        .expect("commit RPC responded in time")
        .map(|response| response.into_inner().status)
}

async fn finished(worker: &FakeWorker, job: &AssignJob, outcome: JobOutcome) -> anyhow::Result<()> {
    worker
        .send(Message::JobFinished(JobFinished {
            job_id: job.job_id,
            attempt: job.attempt,
            outcome: outcome.into(),
            committed: true,
        }))
        .await?;
    Ok(())
}

fn usage(assignment: &AssignJob) -> ResourceVector {
    assignment
        .grant
        .as_ref()
        .expect("assignment grant")
        .charged
        .expect("assignment charge")
}

async fn history(fixture: &Fixture, package: &str) -> anyhow::Result<Vec<TelemetryRow>> {
    let mut conn = fixture.db().pool().acquire().await?;
    Ok(package_history(&mut conn, &fixture.jobs.target, &package.parse()?, 16).await?)
}

fn oom() -> ResourceTelemetry {
    ResourceTelemetry {
        oom_kills: Some(1),
        ..ResourceTelemetry::default()
    }
}

#[tokio::test]
async fn concurrent_oom_commits_requeue_once_and_wait_for_the_doubled_quota() -> anyhow::Result<()>
{
    let fixture = Fixture::start().await;
    let (left, right) = tokio::join!(fixture.replica(None), fixture.replica(None));
    let mut worker = connect(&left, "healing").await;
    let id = fixture.enqueue("oom-strong").await;
    let first = next(&fixture, &mut worker, id).await?;
    assert_eq!(usage(&first).memory_bytes, 8 * GIB);

    let (a, b) = tokio::join!(
        submit(&left, &first, JobOutcome::Failed, Some(oom())),
        submit(&right, &first, JobOutcome::Failed, Some(oom())),
    );
    let mut statuses = [a?, b?];
    statuses.sort_unstable();
    let mut once = [
        CommitResultStatus::Accepted as i32,
        CommitResultStatus::AlreadyCommitted as i32,
    ];
    once.sort_unstable();
    assert_eq!(statuses, once);
    assert_eq!(fixture.location(id).await.state, BuildJobState::Scheduled);
    finished(&worker, &first, JobOutcome::Failed).await?;
    drop(worker);

    let mut worker = connect(&right, "retry").await;
    let hooks = lane_hooks(&right.gateway);
    let (_, batches) = hooks.batch_counts();
    ready(
        &worker,
        ResourceVector {
            memory_bytes: 15 * GIB,
            ..free_resources(1)
        },
    )
    .await?;
    timeout(DEADLINE, hooks.wait_for_batches(batches + 1)).await?;
    assert_eq!(fixture.location(id).await.job.attempt.get(), first.attempt);

    let second = next(&fixture, &mut worker, id).await?;
    assert_eq!(second.attempt, first.attempt + 1);
    assert_ne!(first.lease_id, second.lease_id);
    assert_eq!(usage(&second).memory_bytes, 2 * usage(&first).memory_bytes);
    assert_eq!(usage(&second).disk_bytes, usage(&first).disk_bytes);
    let lease = JobLease::from_wire(second.job_id, second.attempt, second.lease_id)?;
    let mut conn = fixture.db().pool().acquire().await?;
    let context = PgBuildJobs
        .retry_context(&mut conn, lease.job)
        .await?
        .expect("active retry context");
    assert!(context.badhosts.is_empty());
    assert_eq!(context.state.resource_retries, 1);
    drop(conn);
    assert_eq!(
        submit(&left, &first, JobOutcome::Failed, None)
            .await
            .expect_err("old attempt was fenced")
            .code(),
        Code::FailedPrecondition
    );
    assert_eq!(
        submit(
            &right,
            &second,
            JobOutcome::Succeeded,
            Some(ResourceTelemetry::default())
        )
        .await?,
        CommitResultStatus::Accepted as i32
    );
    finished(&worker, &second, JobOutcome::Succeeded).await?;
    let observations = history(&fixture, "oom-strong").await?;
    assert_eq!(observations.len(), 2);
    assert_eq!(observations[0].outcome, BuildOutcome::Succeeded);
    assert_eq!(
        observations[1].observations.failure_class,
        Some(FailureClass::MemoryStrong)
    );

    drop((worker, left, right));
    fixture.close().await;
    Ok(())
}

#[tokio::test]
async fn only_confirmed_oom_requeues_a_failed_result() -> anyhow::Result<()> {
    let fixture = Fixture::start().await;
    let replica = fixture.replica(None).await;
    let mut worker = connect(&replica, "non-oom").await;
    for (name, sample, class) in [
        ("unknown", None, None),
        (
            "zero-kills",
            Some(ResourceTelemetry {
                oom_kills: Some(0),
                ..Default::default()
            }),
            Some(FailureClass::Other),
        ),
        (
            "high-memory",
            Some(ResourceTelemetry {
                working_set_peak_bytes: Some(8 * GIB),
                ..Default::default()
            }),
            Some(FailureClass::Other),
        ),
        (
            "disk-eviction",
            Some(ResourceTelemetry {
                disk_evictions: Some(1),
                ..Default::default()
            }),
            Some(FailureClass::DiskStrong),
        ),
    ] {
        let id = fixture.enqueue(name).await;
        let assignment = next(&fixture, &mut worker, id).await?;
        assert_eq!(
            submit(&replica, &assignment, JobOutcome::Failed, sample).await?,
            CommitResultStatus::Accepted as i32
        );
        assert_eq!(
            fixture.location(id).await.state,
            BuildJobState::Finished,
            "{name}"
        );
        finished(&worker, &assignment, JobOutcome::Failed).await?;
        let rows = history(&fixture, name).await?;
        if let Some(class) = class {
            let [row] = rows.as_slice() else {
                panic!("expected one telemetry row for {name}");
            };
            assert_eq!(row.observations.failure_class, Some(class), "{name}");
        } else {
            assert!(rows.is_empty(), "no observation was supplied for {name}");
        }
    }
    drop((worker, replica));
    fixture.close().await;
    Ok(())
}

#[tokio::test]
async fn oom_retry_stops_at_three_requeues_or_the_total_attempt_limit() -> anyhow::Result<()> {
    let fixture = Fixture::start().await;
    let replica = fixture.replica(None).await;
    let mut worker = connect(&replica, "repeated-oom").await;
    for (name, max_attempts, expected_attempts) in [("resource-limit", 5, 4), ("total-limit", 2, 2)]
    {
        let id = fixture.enqueue(name).await;
        sqlx::query("UPDATE build_jobs SET max_attempts = $1 WHERE id = $2")
            .bind(max_attempts)
            .bind(id.get())
            .execute(fixture.db().pool())
            .await?;
        for attempt in 1..=expected_attempts {
            let assignment = next(&fixture, &mut worker, id).await?;
            assert_eq!(assignment.attempt, attempt);
            assert_eq!(usage(&assignment).memory_bytes, (8 * GIB) << (attempt - 1));
            assert_eq!(
                submit(&replica, &assignment, JobOutcome::Failed, Some(oom())).await?,
                CommitResultStatus::Accepted as i32
            );
            let expected = if attempt == expected_attempts {
                BuildJobState::Finished
            } else {
                BuildJobState::Scheduled
            };
            assert_eq!(
                fixture.location(id).await.state,
                expected,
                "{name} attempt {attempt}"
            );
            finished(&worker, &assignment, JobOutcome::Failed).await?;
        }
    }
    drop((worker, replica));
    fixture.close().await;
    Ok(())
}

#[tokio::test]
async fn oom_retry_does_not_schedule_a_quota_above_policy_cap() -> anyhow::Result<()> {
    let fixture = Fixture::start().await;
    fixture
        .jobs
        .set_policy(&ResourcePolicy {
            cap_memory: Some(24 * GIB),
            execution_provider: Some(ExecutionProviderPolicy::Auto),
            ..ResourcePolicy::default()
        })
        .await?;
    let replica = fixture.replica(None).await;
    let mut worker = connect(&replica, "capped").await;
    let id = fixture.enqueue("capped-oom").await;
    for (memory, expected) in [(8, BuildJobState::Scheduled), (16, BuildJobState::Finished)] {
        let assignment = next(&fixture, &mut worker, id).await?;
        assert_eq!(usage(&assignment).memory_bytes, memory * GIB);
        assert_eq!(
            submit(&replica, &assignment, JobOutcome::Failed, Some(oom())).await?,
            CommitResultStatus::Accepted as i32
        );
        assert_eq!(fixture.location(id).await.state, expected);
        finished(&worker, &assignment, JobOutcome::Failed).await?;
    }
    drop((worker, replica));
    fixture.close().await;
    Ok(())
}

#[tokio::test]
async fn cancelled_superseded_and_expired_leases_cannot_requeue_a_failure() -> anyhow::Result<()> {
    let fixture = Fixture::start().await;
    let replica = fixture.replica(None).await;
    let mut worker = connect(&replica, "healing").await;
    let cancelled = fixture.enqueue("cancelled").await;
    let assignment = next(&fixture, &mut worker, cancelled).await?;
    fixture.cancel(&assignment, CancelMode::Kill).await;
    assert_eq!(
        submit(&replica, &assignment, JobOutcome::Failed, Some(oom())).await?,
        CommitResultStatus::Accepted as i32
    );
    assert_eq!(
        fixture.location(cancelled).await.state,
        BuildJobState::Finished
    );
    // The old session has a pending Cancel control message.
    drop(worker);
    let mut worker = connect(&replica, "healing").await;
    let expired = fixture.enqueue("expired").await;
    let assignment = next(&fixture, &mut worker, expired).await?;
    let mut takeover = variable_memory_worker("healing");
    takeover.resume.push(resume(&assignment));
    let (mut successor, _) = replica.connect(WORKER_BEARER, takeover).await;
    let session_response::Message::LeaseRenewed(renewal) = reply(&mut successor).await else {
        panic!("new session must take over the attempt");
    };
    assert_ne!(renewal.lease_id, assignment.lease_id);
    assert_eq!(
        submit(&replica, &assignment, JobOutcome::Failed, Some(oom()))
            .await
            .expect_err("superseded lease was fenced")
            .code(),
        Code::FailedPrecondition
    );
    let assignment = AssignJob {
        lease_id: renewal.lease_id,
        capability_token: renewal.capability_token,
        ..assignment
    };
    assert!(expire_build_job_lease(fixture.db().pool(), expired).await?);
    assert_eq!(
        submit(&replica, &assignment, JobOutcome::Failed, Some(oom()))
            .await
            .expect_err("expired lease was fenced")
            .code(),
        Code::FailedPrecondition
    );
    assert_eq!(
        fixture.location(expired).await.state,
        BuildJobState::Building
    );
    assert!(history(&fixture, "expired").await?.is_empty());
    drop((worker, successor, replica));
    fixture.close().await;
    Ok(())
}
